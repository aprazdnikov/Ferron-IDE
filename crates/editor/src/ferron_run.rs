use super::*;

type ShowMenu = fn(
    Entity<Workspace>,
    Entity<Buffer>,
    u32,
    &CodeActionContents,
    &task::TaskContext,
    &mut Window,
    &mut App,
) -> Task<Option<CodeActionsItem>>;

#[derive(Clone, Copy)]
pub struct RunMenu(pub ShowMenu);
impl gpui::Global for RunMenu {}

impl Editor {
    pub fn run_from_code(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some((_, _, tasks)) = self.find_enclosing_node_task(cx) else {
            return false;
        };
        let row = tasks
            .offset
            .to_display_point(&self.snapshot(window, cx))
            .row();
        self.toggle_code_actions(
            &ToggleCodeActions {
                deployed_from: Some(CodeActionSource::RunMenu(row)),
                quick_launch: false,
            },
            window,
            cx,
        );
        true
    }

    pub(super) fn show_run_menu(
        &mut self,
        menu: RunMenu,
        workspace: Entity<Workspace>,
        buffer: Entity<Buffer>,
        row: BufferRow,
        actions: CodeActionContents,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        let choice = (menu.0)(
            workspace,
            buffer.clone(),
            row,
            &actions,
            &actions.context,
            window,
            cx,
        );
        cx.spawn_in(window, async move |editor, cx| {
            if let Some(action) = choice.await {
                let launch = editor.update_in(cx, |editor, window, cx| {
                    let key = (buffer.read(cx).remote_id(), row);
                    editor.execute_code_action(
                        action,
                        buffer,
                        actions.context,
                        Some(key),
                        window,
                        cx,
                    )
                })?;
                if let Some(launch) = launch {
                    launch.await?;
                }
            }
            Ok(())
        })
    }
}
