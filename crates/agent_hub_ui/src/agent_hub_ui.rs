#[cfg(any(
    target_os = "linux",
    all(
        target_os = "macos",
        any(target_arch = "aarch64", target_arch = "x86_64")
    ),
    all(target_os = "windows", target_arch = "x86_64")
))]
mod context;
#[cfg(any(
    target_os = "linux",
    all(
        target_os = "macos",
        any(target_arch = "aarch64", target_arch = "x86_64")
    ),
    all(target_os = "windows", target_arch = "x86_64")
))]
mod git_context;
mod memory;
#[cfg(any(
    target_os = "linux",
    all(
        target_os = "macos",
        any(target_arch = "aarch64", target_arch = "x86_64")
    ),
    all(target_os = "windows", target_arch = "x86_64")
))]
mod review;
#[cfg(any(
    target_os = "linux",
    all(
        target_os = "macos",
        any(target_arch = "aarch64", target_arch = "x86_64")
    ),
    all(target_os = "windows", target_arch = "x86_64")
))]
mod subscription;
#[cfg(all(
    any(
        target_os = "linux",
        all(
            target_os = "macos",
            any(target_arch = "aarch64", target_arch = "x86_64")
        ),
        all(target_os = "windows", target_arch = "x86_64")
    ),
    any(test, feature = "test-client")
))]
mod task;
#[cfg(any(
    target_os = "linux",
    all(
        target_os = "macos",
        any(target_arch = "aarch64", target_arch = "x86_64")
    ),
    all(target_os = "windows", target_arch = "x86_64")
))]
mod task_route;
#[cfg(any(
    target_os = "linux",
    all(
        target_os = "macos",
        any(target_arch = "aarch64", target_arch = "x86_64")
    ),
    all(target_os = "windows", target_arch = "x86_64")
))]
pub use subscription::hub_panel::register;
#[cfg(any(
    target_os = "linux",
    all(
        target_os = "macos",
        any(target_arch = "aarch64", target_arch = "x86_64")
    ),
    all(target_os = "windows", target_arch = "x86_64")
))]
pub use subscription::settings_panel;
#[cfg(any(
    target_os = "linux",
    all(
        target_os = "macos",
        any(target_arch = "aarch64", target_arch = "x86_64")
    ),
    all(target_os = "windows", target_arch = "x86_64")
))]
actions!(agent_hub, [ConnectProject, TogglePanel]);
use gpui::{App, actions};
use workspace::Workspace;
actions!(agent_hub, [OpenMemory]);

pub fn init(cx: &mut App) {
    #[cfg(any(
        target_os = "linux",
        all(
            target_os = "macos",
            any(target_arch = "aarch64", target_arch = "x86_64")
        ),
        all(target_os = "windows", target_arch = "x86_64")
    ))]
    review::init(cx);
    cx.bind_keys([gpui::KeyBinding::new(
        "escape",
        menu::Cancel,
        Some("AgentHubMemory"),
    )]);
    cx.observe_new(|workspace: &mut Workspace, _, cx| {
        #[cfg(any(
            target_os = "linux",
            all(
                target_os = "macos",
                any(target_arch = "aarch64", target_arch = "x86_64")
            ),
            all(target_os = "windows", target_arch = "x86_64")
        ))]
        {
            let id = cx.entity_id();
            cx.on_release(move |_, cx| subscription::release(id, cx))
                .detach();
        }
        #[cfg(any(
            target_os = "linux",
            all(
                target_os = "macos",
                any(target_arch = "aarch64", target_arch = "x86_64")
            ),
            all(target_os = "windows", target_arch = "x86_64")
        ))]
        workspace.register_action(move |workspace, _: &ConnectProject, window, cx| {
            let session = subscription::panel(cx.entity(), workspace, cx);
            workspace.toggle_modal(window, cx, move |_, cx| {
                subscription::Dialog::new(session, cx)
            });
        });
        workspace.register_action(|workspace, _: &OpenMemory, window, cx| {
            let owner = cx.weak_entity();
            let project = workspace.project().clone();
            let editor = workspace.active_item_as::<editor::Editor>(cx);
            let path = workspace
                .active_item(cx)
                .and_then(|item| item.project_path(cx));
            workspace.toggle_modal(window, cx, move |window, cx| {
                memory::Memory::new(owner, project, editor, path, window, cx)
            });
        });
    })
    .detach();
}
