use super::*;
use settings::UiLanguage;
use zed_actions::OpenRecent;

impl WelcomePage {
    pub(super) fn refresh_projects(&mut self, cx: &mut Context<Self>) {
        let owner = self.workspace.clone();
        let db = WorkspaceDb::global(cx);
        self.recent_query = Some(cx.spawn(async move |this, cx| {
            // The workspace can still be borrowed by the action opening this page.
            let Ok(fs) = owner.read_with(cx, |workspace, _| workspace.app_state().fs.clone())
            else {
                return;
            };
            let projects = db
                .recent_project_workspaces(fs.as_ref())
                .await
                .log_err()
                .unwrap_or_default();
            this.update(cx, |page, cx| {
                page.recent_workspaces = Some(projects);
                cx.notify();
            })
            .log_err();
        }));
    }

    pub(super) fn render_start(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let language = UiLanguage::current(cx);
        let colors = cx.theme().colors();
        let compact = window.viewport_size().width < px(850.);
        let focus = &self.focus_handle;

        let sidebar = v_flex()
            .when(!compact, |column| column.w(rems(19.)).flex_shrink_0())
            .p_5()
            .gap_4()
            .bg(colors.panel_background)
            .child(
                h_flex()
                    .gap_3()
                    .child(gpui::img("images/ferron.png").size(rems(3.)))
                    .child(Headline::new(
                        release_channel::ReleaseChannel::try_global(cx)
                            .unwrap_or(release_channel::ReleaseChannel::Stable)
                            .display_name(),
                    )),
            )
            .child(CONTENT.1.render(0, focus))
            .child(SectionButton::new(
                "Initial setup",
                IconName::Settings,
                &OpenOnboarding,
                3,
                focus.clone(),
            ))
            .child(SectionButton::new(
                "New File",
                IconName::Plus,
                &NewFile,
                4,
                focus.clone(),
            ))
            .child(SectionButton::new(
                "Open Command Palette",
                IconName::ListCollapse,
                &command_palette::Toggle,
                5,
                focus.clone(),
            ));

        let actions: [(&str, IconName, &dyn Action); 3] = [
            ("New project", IconName::Plus, &crate::ferron::NewProject),
            ("Open Project", IconName::FolderOpen, &Open::DEFAULT),
            ("Clone Repository", IconName::CloudDownload, &GitClone),
        ];
        let projects = self.recent_workspaces.as_deref().unwrap_or_default();
        let content = v_flex()
            .flex_1()
            .min_w_0()
            .p_5()
            .gap_4()
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .children(actions.into_iter().enumerate().map(
                        |(index, (title, icon, action))| {
                            let focus = focus.clone();
                            let action = action.boxed_clone();
                            Button::new(title, language.translate(title).to_owned())
                                .start_icon(Icon::new(icon).size(IconSize::Small))
                                .tab_index(6 + index as isize)
                                .style(if index == 0 {
                                    ButtonStyle::Tinted(ui::TintColor::Accent)
                                } else {
                                    ButtonStyle::Outlined
                                })
                                .on_click(move |_, window, cx| {
                                    focus.dispatch_action(&*action, window, cx)
                                })
                        },
                    )),
            )
            .child(SectionHeader::new("Recent Projects"))
            .when(
                self.recent_workspaces.is_some() && projects.is_empty(),
                |column| {
                    column.child(
                        Label::new(language.translate("Your recent projects will appear here"))
                            .color(Color::Muted),
                    )
                },
            )
            .children(projects.iter().take(8).enumerate().map(|(index, project)| {
                let focus = focus.clone();
                let paths = &project.identity_paths;
                let path = paths
                    .paths()
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ");
                let icon = match project.location {
                    SerializedWorkspaceLocation::Local => IconName::Folder,
                    _ => IconName::Server,
                };
                ButtonLike::new(("start-project", index))
                    .full_width()
                    .tab_index(9 + index as isize)
                    .child(
                        h_flex()
                            .gap_2()
                            .w_full()
                            .min_w_0()
                            .child(Icon::new(icon).color(Color::Muted))
                            .child(Label::new(project_name(paths)).truncate())
                            .child(
                                Label::new(path)
                                    .size(LabelSize::Small)
                                    .color(Color::Muted)
                                    .truncate(),
                            ),
                    )
                    .on_click(move |_, window, cx| {
                        focus.dispatch_action(&OpenRecentProject { index }, window, cx)
                    })
            }))
            .child(SectionButton::new(
                "Open Recent…",
                IconName::ListCollapse,
                &OpenRecent::default(),
                17,
                focus.clone(),
            ));

        v_flex()
            .id("ferron-start")
            .key_context("Welcome")
            .track_focus(focus)
            .on_action(cx.listener(Self::select_previous))
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::open_recent_project))
            .size_full()
            .overflow_y_scroll()
            .bg(colors.editor_background)
            .items_center()
            .p_4()
            .child(
                div()
                    .flex_shrink_0()
                    .h(window.viewport_size().height * 0.08),
            )
            .child(
                h_flex()
                    .items_stretch()
                    .when(compact, |row| row.flex_col())
                    .w_full()
                    .max_w(rems(65.))
                    .rounded_lg()
                    .overflow_hidden()
                    .border_1()
                    .border_color(colors.border)
                    .flex_shrink_0()
                    .child(sidebar)
                    .child(content),
            )
    }
}
