mod memory;
#[cfg(target_os = "linux")]
mod subscription;
#[cfg(target_os = "linux")]
actions!(agent_hub, [ConnectProject]);
use gpui::{App, actions};
use workspace::Workspace;
actions!(agent_hub, [OpenMemory]);

pub fn init(cx: &mut App) {
    cx.bind_keys([gpui::KeyBinding::new(
        "escape",
        menu::Cancel,
        Some("AgentHubMemory"),
    )]);
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        #[cfg(target_os = "linux")]
        let active = std::cell::OnceCell::new();
        #[cfg(target_os = "linux")]
        workspace.register_action(move |workspace, _: &ConnectProject, window, cx| {
            use gpui::AppContext as _;
            let owner = cx.entity();
            let project = workspace.project().clone();
            let source = workspace
                .active_item(cx)
                .and_then(|item| item.project_path(cx));
            let session = active
                .get_or_init(|| {
                    cx.new(|cx| subscription::Subscription::new(project, source, owner, cx))
                })
                .clone();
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
