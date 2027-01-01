use gpui::{ReadGlobal as _, ScrollHandle, prelude::*};
use project::{DisableAiSettings, trusted_worktrees::TrustedWorktrees};
use settings::{
    AgentHubMemoryMode, AgentHubSettingsContent, Settings as _, SettingsLocation, SettingsStore,
    UiLanguage, update_settings_file_with_completion,
};
use ui::{SwitchField, ToggleState, prelude::*};
use util::{ResultExt as _, rel_path::RelPath};

use workspace::notifications::DetachAndPromptErr as _;

use crate::{SettingsWindow, components::SettingsInputField};

#[cfg(all(target_os = "linux", target_arch = "x86_64", target_env = "gnu"))]
mod package;

const VERSION: &str = "1.7.1";
const SOURCE: &str = "https://github.com/aprazdnikov/agent-hub-rs";

#[cfg(all(target_os = "linux", target_arch = "x86_64", target_env = "gnu"))]
fn request_package(key: [u8; 32], window: &mut Window, cx: &mut App) {
    let label = |text| UiLanguage::label(cx, text);
    let cancel = gpui::PromptButton::cancel(label("Cancel"));
    let details = format!(
        "{SOURCE}/releases/download/v{VERSION}/\nLinux x86_64 · agent-hub-x86_64-unknown-linux-gnu.deb"
    );
    let title = label("Install the verified package using dpkg with administrator privileges?");
    let open = gpui::PromptButton::new(label("Install package"));
    let failed = label(
        "Download or verification failed. Nothing was opened. Choose a trusted executable manually.",
    );
    let missing_installer = label(
        "pkexec is missing. Install Agent Hub manually and choose a trusted executable below.",
    );
    let unavailable = label(
        "Installation was cancelled or the requested Agent Hub version could not be confirmed. Check the installed version and package status.",
    );
    let error = label("Agent Hub installation");
    let consent = window.prompt(
        gpui::PromptLevel::Info,
        label("Download and verify the Agent Hub package?"),
        Some(&details),
        &[
            cancel.clone(),
            gpui::PromptButton::new(label("Download package")),
        ],
        cx,
    );
    window
        .spawn(cx, async move |cx| {
            if consent.await != Ok(1) {
                return Ok(());
            }
            let verified = cx
                .background_spawn(package::download(key))
                .await
                .map_err(|_| anyhow::anyhow!(failed))?;
            let verified_details = format!("{details}\nSHA-256 {}", verified.digest);
            if cx
                .prompt(
                    gpui::PromptLevel::Warning,
                    title,
                    Some(&verified_details),
                    &[cancel, open],
                )
                .await
                != Ok(1)
            {
                return Ok(());
            }
            cx.background_spawn(verified.open()).await.map_err(|error| {
                if error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound)
                {
                    anyhow::anyhow!(missing_installer)
                } else {
                    anyhow::anyhow!(unavailable)
                }
            })
        })
        .detach_and_prompt_err(error, window, cx, |error, _, _| Some(error.to_string()));
}

fn installation(_blocked: bool, cx: &App) -> impl IntoElement {
    let label = |text| UiLanguage::label(cx, text);
    let section = v_flex()
        .w_full()
        .gap_1()
        .child(Label::new(label("Install or update Agent Hub")))
        .child(Label::new(format!(
            "Agent Hub {VERSION} · {} · {}",
            std::env::consts::OS,
            std::env::consts::ARCH
        )))
        .child(Label::new(label("Package source")))
        .child(Label::new(SOURCE))
        .child(Label::new(label(
            "Finish active tasks before updating. Reconnect from the Agent Hub panel afterwards.",
        )));
    #[cfg(all(target_os = "linux", target_arch = "x86_64", target_env = "gnu"))]
    if let Some(key) = package::release_key() {
        return section
            .child(
                Button::new("hub-download", label("Download package"))
                    .tab_index(0isize)
                    .disabled(_blocked)
                    .on_click(move |_, window, cx| request_package(key, window, cx)),
            )
            .into_any_element();
    }
    section.child(Label::new(label("No trusted package verification is available for this build. Install manually and choose a trusted executable below.")).color(Color::Warning)).into_any_element()
}

fn save(
    window: &Window,
    cx: &App,
    write: impl FnOnce(&mut AgentHubSettingsContent) + Send + 'static,
) {
    let saved =
        update_settings_file_with_completion(<dyn fs::Fs>::global(cx), cx, move |settings, _| {
            write(settings.agent_hub.get_or_insert_default());
        });
    cx.spawn(async move |_| saved.await?).detach_and_prompt_err(
        UiLanguage::label(cx, "Could not save Agent Hub settings"),
        window,
        cx,
        |error, _, _| Some(error.to_string()),
    );
}

fn choose_binary(window: &Window, cx: &mut App) {
    let paths = cx.prompt_for_paths(gpui::PathPromptOptions {
        files: true,
        directories: false,
        multiple: false,
        prompt: Some(UiLanguage::label(cx, "Choose executable…").into()),
    });
    let invalid_path = UiLanguage::label(cx, "The executable path must be valid UTF-8.");
    window
        .spawn(cx, async move |cx| {
            if let Some(path) = paths.await??.and_then(|mut paths| paths.pop()) {
                let path = path
                    .into_os_string()
                    .into_string()
                    .map_err(|_| anyhow::anyhow!(invalid_path))?;
                cx.update(|window, cx| save(window, cx, move |hub| hub.binary = Some(path)))?;
            }
            anyhow::Ok(())
        })
        .detach_and_prompt_err(
            UiLanguage::label(cx, "Could not select the Agent Hub executable"),
            window,
            cx,
            |error, _, _| Some(error.to_string()),
        );
}

fn ai_restriction(user_allows: bool, disabled: bool) -> Option<&'static str> {
    if !user_allows {
        Some("AI is disabled. Set disable_ai to false in user settings to allow AI features.")
    } else if disabled {
        Some("Project settings block Agent Hub in folders where AI is disabled.")
    } else {
        None
    }
}

#[test]
fn distinguishes_user_and_project_restrictions() {
    assert!(ai_restriction(false, true).is_some_and(|text| text.contains("user settings")));
    assert!(ai_restriction(true, true).is_some_and(|text| text.contains("Project settings")));
    assert_eq!(ai_restriction(true, false), None);
}

pub(super) fn restriction(settings_window: &SettingsWindow, cx: &App) -> Option<&'static str> {
    let user_allows = cx
        .global::<SettingsStore>()
        .raw_user_settings()
        .is_some_and(|user| {
            user.content.project.disable_ai == Some(settings::SaturatingBool(false))
        });
    if let Some(reason) = ai_restriction(user_allows, DisableAiSettings::get_global(cx).disable_ai)
    {
        return Some(reason);
    }
    let project = settings_window.active_project(cx)?;
    let project = project.read(cx);
    if !project.is_local() {
        if !cfg!(target_os = "linux") {
            return Some("Agent Hub requires a local project on this platform.");
        }
        return Some(
            "For SSH, open the Agent Hub panel and select the gear to connect. Local diagnostics, MCP and ACP are unavailable over SSH.",
        );
    }
    if TrustedWorktrees::has_restricted_worktrees(&project.worktree_store(), cx) {
        return Some("Agent Hub cannot access untrusted project folders.");
    }
    if project.visible_worktrees(cx).any(|tree| {
        DisableAiSettings::get(
            Some(SettingsLocation {
                worktree_id: tree.read(cx).id(),
                path: RelPath::empty(),
            }),
            cx,
        )
        .disable_ai
    }) {
        return Some("Project settings block Agent Hub in folders where AI is disabled.");
    }
    None
}

pub(crate) fn render_agent_hub_page(
    settings_window: &SettingsWindow,
    scroll_handle: &ScrollHandle,
    _window: &mut Window,
    cx: &mut Context<SettingsWindow>,
) -> AnyElement {
    let hub = SettingsStore::global(cx)
        .merged_settings()
        .agent_hub
        .clone()
        .unwrap_or_default();
    let original = settings_window.original_window;
    let blocked = restriction(settings_window, cx);
    #[cfg(any(
        target_os = "linux",
        all(
            target_os = "macos",
            any(target_arch = "aarch64", target_arch = "x86_64")
        ),
        all(target_os = "windows", target_arch = "x86_64")
    ))]
    let diagnostics = original
        .and_then(|handle| handle.read(cx).ok())
        .map(|multi| multi.workspace().clone())
        .filter(|_| hub.enabled == Some(true) && blocked.is_none())
        .map(|owner| agent_hub_ui::settings_panel(owner, _window, cx));
    let label = |text| UiLanguage::label(cx, text);
    let mode = hub.memory_mode.unwrap_or_default();
    let controls = v_flex()
        .id("agent-hub-settings")
        .size_full()
        .pt_2p5()
        .px_8()
        .pb_16()
        .gap_4()
        .track_scroll(scroll_handle)
        .overflow_y_scroll()
        .when_some(blocked, |page, reason| {
            page.child(Label::new(label(reason)).color(Color::Warning))
        });
    let enabled = SwitchField::new(
        "hub-enabled",
        Some(label("Enable Agent Hub")),
        Some(
            label("Agent Hub runs with your user permissions. Only select a program you trust.")
                .into(),
        ),
        hub.enabled.unwrap_or_default(),
        |state, window, cx| {
            let enabled = *state == ToggleState::Selected;
            save(window, cx, move |hub| hub.enabled = Some(enabled));
        },
    )
    .tab_index(0);
    let controls = controls
        .child(enabled)
        .child(installation(blocked.is_some(), cx));
    #[cfg(any(
        target_os = "linux",
        all(
            target_os = "macos",
            any(target_arch = "aarch64", target_arch = "x86_64")
        ),
        all(target_os = "windows", target_arch = "x86_64")
    ))]
    let controls = controls.when_some(diagnostics, |page, diagnostics| {
        page.child(diagnostics).child(
            Button::new("hub-connection", label("Agent Hub: Connect Project"))
                .tab_index(0isize)
                .on_click(move |_, window, cx| {
                    let Some(original) = original else { return };
                    let Some(action) = cx.build_action("agent_hub::ConnectProject", None).log_err()
                    else {
                        return;
                    };
                    if original
                        .update(cx, |_, editor, cx| {
                            editor.activate_window();
                            editor.dispatch_action(action, cx);
                        })
                        .log_err()
                        .is_some()
                    {
                        window.remove_window();
                    }
                }),
        )
    });
    controls
        .child(Label::new(label("Agent Hub executable")))
        .child(
            Label::new(
                hub.binary
                    .clone()
                    .unwrap_or_else(|| label("Find automatically").into()),
            )
            .color(Color::Muted),
        )
        .child(
            h_flex()
                .flex_wrap()
                .gap_2()
                .child(
                    Button::new("hub-browse", label("Choose executable…"))
                        .tab_index(0isize)
                        .on_click(|_, window, cx| choose_binary(window, cx)),
                )
                .when(hub.binary.is_some(), |row| {
                    row.child(
                        Button::new("hub-reset", label("Find automatically"))
                            .tab_index(0isize)
                            .on_click(|_, window, cx| save(window, cx, |hub| hub.binary = None)),
                    )
                }),
        )
        .child(
            SwitchField::new(
                "hub-auto-start",
                Some(label("Start Agent Hub on demand")),
                None,
                hub.auto_start.unwrap_or_default(),
                |state, window, cx| {
                    let enabled = *state == ToggleState::Selected;
                    save(window, cx, move |hub| hub.auto_start = Some(enabled));
                },
            )
            .tab_index(0),
        )
        .child(
            SwitchField::new(
                "hub-notifications",
                Some(label("Show Agent Hub notifications")),
                None,
                hub.notifications.unwrap_or_default(),
                |state, window, cx| {
                    let enabled = *state == ToggleState::Selected;
                    save(window, cx, move |hub| hub.notifications = Some(enabled));
                },
            )
            .tab_index(0),
        )
        .when(!cfg!(target_os = "linux"), |body| {
            body.child(Label::new(label(
                "Only the current system profile is supported. Leave the profile field empty.",
            )))
        })
        .child(Label::new(label("Agent Hub profile")))
        .child(
            SettingsInputField::new("hub-profile")
                .with_initial_text(hub.profile.unwrap_or_default())
                .aria_label(label("Agent Hub profile"))
                .tab_index(0)
                .display_confirm_button()
                .confirm_on_focus_out()
                .on_confirm(|value, window, cx| save(window, cx, move |hub| hub.profile = value)),
        )
        .child(Label::new(label("Project memory access")))
        .child(
            h_flex().flex_wrap().gap_2().children(
                [
                    (AgentHubMemoryMode::Off, "Off"),
                    (AgentHubMemoryMode::ReadOnly, "Read only"),
                    (AgentHubMemoryMode::ReadWrite, "Read and write"),
                ]
                .into_iter()
                .map(|(choice, title)| {
                    Button::new(title, label(title))
                        .toggle_state(mode == choice)
                        .tab_index(0isize)
                        .on_click(move |_, window, cx| {
                            save(window, cx, move |hub| hub.memory_mode = Some(choice))
                        })
                }),
            ),
        )
        .child(
            h_flex().child(
                Button::new("hub-open", label("Open Agent Hub memory"))
                    .tab_index(0isize)
                    .disabled(original.is_none())
                    .on_click(move |_, window, cx| {
                        let Some(original) = original else { return };
                        let Some(action) = cx.build_action("agent_hub::OpenMemory", None).log_err()
                        else {
                            return;
                        };
                        if original
                            .update(cx, |_, editor, cx| {
                                editor.activate_window();
                                editor.dispatch_action(action, cx);
                            })
                            .log_err()
                            .is_some()
                        {
                            window.remove_window();
                        }
                    }),
            ),
        )
        .into_any_element()
}
