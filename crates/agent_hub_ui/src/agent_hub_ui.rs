#[cfg(all(target_os = "linux", feature = "git-context-test"))]
mod review;
#[cfg(target_os = "linux")]
mod context;
mod memory;
#[cfg(target_os = "linux")]
mod subscription;
#[cfg(all(target_os = "linux", any(test, feature = "test-client")))]
mod task;
#[cfg(target_os = "linux")]
mod task_route;
#[cfg(target_os = "linux")]
pub use subscription::hub_panel::register;
#[cfg(target_os = "linux")]
pub use subscription::settings_panel;
#[cfg(target_os = "linux")]
actions!(agent_hub, [ConnectProject, TogglePanel]);
use gpui::{App, actions};
use workspace::Workspace;
actions!(agent_hub, [OpenMemory]);

pub fn init(cx: &mut App) {
    #[cfg(all(target_os = "linux", feature = "git-context-test"))]
    review::init(cx);
    cx.bind_keys([gpui::KeyBinding::new(
        "escape",
        menu::Cancel,
        Some("AgentHubMemory"),
    )]);
    cx.observe_new(|workspace: &mut Workspace, _, cx| {
        #[cfg(target_os = "linux")]
        {
            let id = cx.entity_id();
            cx.on_release(move |_, cx| subscription::release(id, cx))
                .detach();
        }
        #[cfg(target_os = "linux")]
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
