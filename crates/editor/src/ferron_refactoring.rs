use super::*;
use project::LspAction;
use settings::UiLanguage;
use ui::Popover;

impl Editor {
    pub(super) fn refactor_this(
        &mut self,
        _: &RefactorThis,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.refactoring_menu(CodeActionSource::Refactoring, window, cx);
    }

    pub(super) fn extract_method(
        &mut self,
        _: &ExtractMethod,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.refactoring_menu(CodeActionSource::MethodExtraction, window, cx);
    }

    pub(super) fn extract_variable(
        &mut self,
        _: &ExtractVariable,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.refactoring_menu(CodeActionSource::VariableExtraction, window, cx);
    }

    pub(super) fn extract_constant(
        &mut self,
        _: &ExtractConstant,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.refactoring_menu(CodeActionSource::ConstantExtraction, window, cx);
    }

    fn refactoring_menu(
        &mut self,
        source: CodeActionSource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.read_only(cx) {
            self.toggle_code_actions(
                &ToggleCodeActions {
                    deployed_from: Some(source),
                    quick_launch: false,
                },
                window,
                cx,
            );
        }
    }

    pub(super) fn no_refactorings(&self, cx: &mut Context<Self>) {
        if let Some(workspace) = self.workspace() {
            workspace.update(cx, |workspace, cx| {
                workspace.show_toast(
                    Toast::new(
                        NotificationId::unique::<RefactorThis>(),
                        UiLanguage::label(cx, "No matching refactorings for this selection"),
                    ),
                    cx,
                )
            });
        }
    }
}

impl CodeActionSource {
    pub(super) fn is_refactoring(&self) -> bool {
        matches!(
            self,
            Self::Refactoring
                | Self::MethodExtraction
                | Self::VariableExtraction
                | Self::ConstantExtraction
        )
    }

    pub(super) fn accepts_refactoring(&self, action: &LspAction) -> bool {
        let LspAction::Action(action) = action else {
            return false;
        };
        if action.disabled.is_some() {
            return false;
        }
        let Some(kind) = &action.kind else {
            return false;
        };
        let kind = kind.as_str();
        if matches!(self, Self::Refactoring) {
            return kind == "refactor" || kind.starts_with("refactor.");
        }
        let title = action.title.to_lowercase();
        let words = match self {
            Self::MethodExtraction => ["method", "function", "метод", "функц"],
            Self::ConstantExtraction => ["constant", "const", "констант", "постоянн"],
            Self::VariableExtraction => ["variable", "local binding", "переменн", "binding"],
            _ => return false,
        };
        match kind {
            "refactor.extract" | "refactor" => {
                (kind == "refactor.extract"
                    || title.contains("extract")
                    || title.contains("introduce")
                    || title.contains("извлеч"))
                    && words.iter().any(|word| match *word {
                        "const" | "constant" => title
                            .split(|c: char| !c.is_alphanumeric())
                            .any(|token| token == *word),
                        _ => title.contains(word),
                    })
            }
            _ => kind
                .strip_prefix("refactor.extract.")
                .is_some_and(|suffix| {
                    words.contains(&suffix.split('.').next().unwrap_or_default())
                }),
        }
    }
}

pub(super) fn preview(action: &LspAction, size: Size<Pixels>, cx: &App) -> AnyElement {
    let label = |text| UiLanguage::label(cx, text);
    let mut body = v_flex()
        .p_2()
        .gap_1()
        .max_w(size.width.min(px(440.)))
        .max_h(size.height)
        .overflow_hidden()
        .occlude()
        .child(Label::new(label("Change preview")).color(Color::Accent))
        .child(Label::new(action.title().to_owned()).size(LabelSize::Small));
    let mut count = 0;
    let mut more = matches!(action,LspAction::Action(action) if action.command.is_some());
    let mut lines = Vec::new();
    let mut skipped = false;
    let mut append = |path: &str, edit: &lsp::TextEdit| {
        count += 1;
        if count <= 5 {
            let file = path.rsplit('/').next().unwrap_or(path);
            let start = edit.range.start;
            let end = edit.range.end;
            let text = edit.new_text.chars().take(180).collect::<String>();
            lines.push((
                format!(
                    "{}  {}:{} → {}:{}",
                    file,
                    start.line + 1,
                    start.character + 1,
                    end.line + 1,
                    end.character + 1
                ),
                text,
            ));
            more |= edit.new_text.chars().nth(180).is_some();
        }
    };
    if let Some(edit) = action.edit() {
        if let Some(changes) = &edit.document_changes {
            let documents: Vec<_> = match changes {
                lsp::DocumentChanges::Edits(documents) => documents.iter().collect(),
                lsp::DocumentChanges::Operations(operations) => operations
                    .iter()
                    .filter_map(|operation| match operation {
                        lsp::DocumentChangeOperation::Edit(document) => Some(document),
                        _ => {
                            skipped = true;
                            None
                        }
                    })
                    .collect(),
            };
            for document in documents {
                for edit in &document.edits {
                    match edit {
                        lsp::Edit::Plain(edit) => append(document.text_document.uri.as_str(), edit),
                        lsp::Edit::Annotated(edit) => {
                            append(document.text_document.uri.as_str(), &edit.text_edit)
                        }
                        lsp::Edit::Snippet(_) => skipped = true,
                    }
                }
            }
        } else if let Some(changes) = &edit.changes {
            for (uri, edits) in changes {
                for edit in edits {
                    append(uri.as_str(), edit);
                }
            }
        }
    }
    for (location, text) in lines {
        body = body
            .child(
                Label::new(location)
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .child(
                Label::new(if text.is_empty() {
                    "−".to_string()
                } else {
                    format!("+ {text}")
                })
                .color(Color::Success),
            );
    }
    if count == 0 || more || skipped || count > 5 {
        body = body.child(
            Label::new(if count == 0 {
                label("Preview unavailable")
            } else {
                label("Additional changes")
            })
            .color(Color::Warning),
        );
    }
    Popover::new().child(body).into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use CodeActionSource::{MethodExtraction, Refactoring, VariableExtraction};

    fn action(kind: &'static str, title: &str) -> LspAction {
        LspAction::Action(Box::new(lsp::CodeAction {
            title: title.into(),
            kind: Some(lsp::CodeActionKind::new(kind)),
            ..Default::default()
        }))
    }

    #[test]
    fn only_refactorings_are_listed() {
        for kind in ["quickfix", "source", "refactored"] {
            let item = action(kind, "Extract variable");
            assert!(!Refactoring.accepts_refactoring(&item));
            assert!(!VariableExtraction.accepts_refactoring(&item));
        }
        let item = action("refactor.inline", "Inline method");
        assert!(Refactoring.accepts_refactoring(&item));
        assert!(!MethodExtraction.accepts_refactoring(&item));
    }

    #[test]
    fn extraction_uses_specific_kind_before_title() {
        for item in [
            action("refactor.extract.constant", "Extract"),
            action("refactor.extract", "Извлечь константу"),
        ] {
            assert!(CodeActionSource::ConstantExtraction.accepts_refactoring(&item));
            assert!(!MethodExtraction.accepts_refactoring(&item));
        }
        assert!(
            !CodeActionSource::ConstantExtraction.accepts_refactoring(&action(
                "refactor.extract.variable",
                "Extract constant value"
            ))
        );
        assert!(
            !CodeActionSource::ConstantExtraction
                .accepts_refactoring(&action("refactor.extract", "Extract constructor"))
        );
        let item = action("refactor.extract.variable", "Extract method result");
        assert!(VariableExtraction.accepts_refactoring(&item));
        assert!(!MethodExtraction.accepts_refactoring(&item));
        for title in ["Extract function", "Извлечь метод"] {
            let item = action("refactor.extract", title);
            assert!(MethodExtraction.accepts_refactoring(&item));
            assert!(!VariableExtraction.accepts_refactoring(&item));
        }
    }
}
