use super::*;
use crate::ferron_run::editor::check_buffer;
use anyhow::{Context as _, ensure};

impl Structure {
    fn check_graph(&self, cx: &App) -> anyhow::Result<()> {
        let project = self.project.read(cx);
        ensure!(
            sdk::trusted(project, cx)
                && project
                    .worktree_for_id(self.tree.read(cx).id(), cx)
                    .as_ref()
                    == Some(&self.tree)
                && self.tree.read(cx).abs_path().as_ref() == self.root,
            "Choose a trusted local folder"
        );
        Ok(())
    }

    pub(super) fn change_link(&mut self, target: Arc<RelPath>, cx: &mut Context<Self>) {
        if self.busy || self.roles != self.original {
            return;
        }
        if let Err(error) = self.check_graph(cx) {
            self.error = UiLanguage::current(cx).translate(&error.to_string()).into();
            cx.notify();
            return;
        }
        let root = self.root.clone();
        let source = self.directory.clone();
        let graph = self.nested.clone();
        let snapshot = self.tree.read(cx).snapshot();
        let preview = self.preview.clone();
        let project = self.project.clone();
        let id = self.tree.read(cx).id();
        let job = cx.background_spawn({
            let root = root.clone();
            let source = source.clone();
            let target = target.clone();
            async move {
                let files = snapshot
                    .entries(false, 0)
                    .filter(|entry| {
                        !entry.is_dir()
                            && !entry.is_external
                            && file_page(entry.path.as_unix_str()) == Some(Page::Dependencies)
                    })
                    .map(|entry| entry.path.clone());
                let (current, _) = modules::discover(&root, files);
                ensure!(current == graph, "Manifest changed. Try again.");
                modules::prepare(&root, &graph, &source, &target)
            }
        });
        self.busy = true;
        self.error.clear();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result: anyhow::Result<_> = async {
                let change = job.await?;
                let path = ProjectPath {
                    worktree_id: id,
                    path: change.path.clone(),
                };
                let fs = project.read_with(cx, |project, cx| {
                    check_buffer(project, &path, cx)?;
                    anyhow::Ok(project.fs().clone())
                })?;
                if let Some(preview) = preview {
                    ensure!(preview == change, "Manifest changed. Try again.");
                    let file = root.join(change.path.as_std_path());
                    let meta = fs
                        .metadata(&file)
                        .await?
                        .context("Manifest changed. Try again.")?;
                    ensure!(
                        meta.is_writable && !meta.is_symlink,
                        "Cannot edit linked or read-only manifests"
                    );
                    ensure!(
                        fs.load(&file).await? == change.original,
                        "Manifest changed. Try again."
                    );
                    this.read_with(cx, |this, cx| {
                        this.check_graph(cx)?;
                        check_buffer(this.project.read(cx), &path, cx)
                    })??;
                    fs.atomic_write(file, change.updated).await?;
                    Ok(None)
                } else {
                    Ok(Some(change))
                }
            }
            .await;
            this.update(cx, |this, cx| {
                this.busy = false;
                match result {
                    Ok(Some(change)) => this.preview = Some(change),
                    Ok(None) => {
                        this.preview = None;
                        if let Some(module) =
                            this.nested.iter_mut().find(|module| module.path == source)
                        {
                            let name = target.as_unix_str();
                            if !module.links.remove(name) {
                                module.links.insert(name.to_string());
                            }
                        }
                    }
                    Err(error) => {
                        this.error = UiLanguage::current(cx).translate(&error.to_string()).into()
                    }
                }
                cx.notify();
            })
            .log_err();
        })
        .detach();
    }

    pub(super) fn graph(&self, cx: &mut Context<Self>) -> AnyElement {
        let language = UiLanguage::current(cx);
        if let Some(change) = &self.preview {
            let before = change.original.lines().collect::<Vec<_>>();
            let after = change.updated.lines().collect::<Vec<_>>();
            let prefix = before
                .iter()
                .zip(&after)
                .take_while(|(a, b)| a == b)
                .count();
            let suffix = before
                .iter()
                .rev()
                .zip(after.iter().rev())
                .take_while(|(a, b)| a == b)
                .count()
                .min(before.len().min(after.len()) - prefix);
            let mut diff = v_flex()
                .id("link-diff")
                .overflow_y_scroll()
                .flex_1()
                .gap_1();
            for (lines, sign, color) in
                [(&before, "−", Color::Error), (&after, "+", Color::Success)]
            {
                for line in lines.iter().take(lines.len() - suffix).skip(prefix) {
                    diff = diff.child(Label::new(format!("{sign} {line}")).color(color));
                }
            }
            return v_flex()
                .flex_1()
                .min_h_0()
                .gap_2()
                .child(Label::new(format!(
                    "{} · {}",
                    language.translate("Preview changes"),
                    change.path.as_unix_str()
                )))
                .child(
                    Label::new(format!(
                        "{} → {}",
                        self.directory.as_unix_str(),
                        change.target.as_unix_str()
                    ))
                    .color(Color::Accent),
                )
                .child(diff)
                .child(
                    Label::new(language.translate(
                        "Review the manifest before applying. Lockfiles stay unchanged.",
                    ))
                    .size(LabelSize::Small),
                )
                .into_any_element();
        }
        let selected = self.nested.iter().find(|node| node.path == self.directory);
        let source = self.directory.as_unix_str();
        let parents = modules::ancestors(&self.nested, source);
        let mut body = v_flex().flex_1().min_h_0().gap_2();
        if let Some(node) = selected {
            let mut incoming = v_flex()
                .flex_1()
                .min_w_0()
                .gap_1()
                .child(Label::new(language.translate("Used by")).color(Color::Muted));
            let mut outgoing = v_flex()
                .flex_1()
                .min_w_0()
                .gap_1()
                .child(Label::new(language.translate("Depends on")).color(Color::Muted));
            for (index, other) in self.nested.iter().enumerate() {
                let path = other.path.clone();
                let button = |id: &'static str, cx: &mut Context<Self>| {
                    let path = path.clone();
                    Button::new((id, index), path.as_unix_str().to_string())
                        .style(ButtonStyle::Outlined)
                        .disabled(self.busy)
                        .on_click(cx.listener(move |this, _, _, cx| this.choose(path.clone(), cx)))
                };
                if other.links.contains(source) {
                    incoming = incoming.child(button("from", cx));
                }
                if node.links.contains(path.as_unix_str()) {
                    outgoing = outgoing.child(button("to", cx));
                }
            }
            if node.links.is_empty() {
                outgoing =
                    outgoing.child(Label::new(language.translate("No links")).color(Color::Muted));
            }
            if parents.is_empty() {
                incoming =
                    incoming.child(Label::new(language.translate("No links")).color(Color::Muted));
            }
            if parents.contains(source) {
                body = body
                    .child(Label::new(language.translate("Dependency cycle")).color(Color::Error));
            }
            body = body.child(
                div()
                    .id("link-diagram")
                    .bg(cx.theme().colors().panel_background)
                    .rounded_md()
                    .p_3()
                    .max_h(px(145.))
                    .overflow_y_scroll()
                    .child(
                        h_flex()
                            .gap_2()
                            .child(incoming)
                            .child(Label::new("→").color(Color::Accent))
                            .child(
                                Button::new("link-source", source.to_string())
                                    .style(ButtonStyle::Tinted(ui::TintColor::Accent))
                                    .disabled(self.busy)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.choose(RelPath::empty_arc(), cx)
                                    })),
                            )
                            .child(Label::new("→").color(Color::Accent))
                            .child(outgoing),
                    ),
            );
        } else {
            body = body.child(Label::new(language.translate(if self.nested.is_empty() {
                "No workspace modules found"
            } else {
                "Select a module"
            })));
        }
        body = body.child(
            Label::new(format!(
                "{} · {}",
                language.translate("Modules"),
                self.nested.len()
            ))
            .color(Color::Muted)
            .size(LabelSize::Small),
        );
        let mut list = v_flex()
            .id("link-targets")
            .overflow_y_scroll()
            .flex_1()
            .gap_1();
        for (index, node) in self.nested.iter().enumerate() {
            if node.path == self.directory {
                continue;
            }
            let path = node.path.clone();
            let name = path.as_unix_str();
            let mut row = h_flex().gap_2().child(
                div().flex_1().child(
                    Button::new(("link-node", index), name.to_owned())
                        .disabled(self.busy)
                        .on_click(cx.listener({
                            let path = path.clone();
                            move |this, _, _, cx| this.choose(path.clone(), cx)
                        })),
                ),
            );
            row = row.child(
                Label::new(node.labels.iter().cloned().collect::<Vec<_>>().join(", "))
                    .color(Color::Muted)
                    .size(LabelSize::Small)
                    .truncate(),
            );
            if let Some(selected) = selected {
                let linked = selected.links.contains(name);
                let cycle = parents.contains(name) && !linked;
                let compatible = selected.compatible(node);
                let title = if !compatible {
                    "Read only"
                } else if linked {
                    "Remove link"
                } else if cycle {
                    "Dependency cycle"
                } else {
                    "Add link"
                };
                row = row.child(
                    Button::new(("link-toggle", index), language.translate(title))
                        .style(ButtonStyle::Outlined)
                        .disabled(!compatible || cycle || self.busy)
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.change_link(path.clone(), cx)),
                        ),
                );
            }
            list = list.child(row);
        }
        body.child(list).into_any_element()
    }
}
