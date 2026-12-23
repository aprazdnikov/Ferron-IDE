use crate::context::{ContextDraft, Fragment, INVALID, LIMIT, TOO_LONG, safe_text};
pub(super) use agent_hub::client::agent_hub::wire::context::text_hash as digest;
use agent_hub::client::agent_hub::wire::{
    Counter, ProjectId,
    context::{Origin, Source},
};
#[cfg(test)]
use serde_json::Value;
const CHANGED: &str = "Context changed. Review again";
const UNSUPPORTED: &str = "Context unsupported · Draft kept locally";
const PROMPT: &str = "Исправь обработку нуля. Сохрани сигнатуру функции.";

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Scope {
    pub root: &'static str,
    pub project: &'static str,
    pub rules: u64,
    pub buffer_version: u64,
    pub trusted: bool,
    pub writable: bool,
    pub context: bool,
}

#[derive(Clone)]
struct Candidate<'a> {
    path: &'a str,
    resolved: &'a str,
    private: bool,
    ignored: bool,
    bytes: &'a [u8],
}

impl Candidate<'_> {
    fn permitted(&self, scope: &Scope) -> bool {
        scope.trusted
            && scope.writable
            && !self.private
            && !self.ignored
            && std::str::from_utf8(self.bytes).is_ok_and(safe_text)
            && crate::context::safe_path(self.path)
            && std::path::Path::new(scope.root).join(self.path)
                == std::path::Path::new(self.resolved)
    }
}

enum EditorInput {
    Line(usize),
    Symbol(std::ops::Range<usize>),
    CodeAction(std::ops::Range<usize>),
    File,
}

impl Candidate<'_> {
    fn fragment(
        &self,
        scope: &Scope,
        index: usize,
        input: EditorInput,
        unsaved: bool,
    ) -> Result<Fragment, &'static str> {
        if !self.permitted(scope) {
            return Err(INVALID);
        }
        let document = std::str::from_utf8(self.bytes).map_err(|_| INVALID)?;
        let range = match input {
            EditorInput::File => None,
            EditorInput::Line(cursor) => {
                let left = document.get(..cursor).ok_or(INVALID)?;
                let right = document.get(cursor..).ok_or(INVALID)?;
                let start = left.rfind('\n').map_or(0, |offset| offset + 1);
                Some(start..cursor + right.find('\n').unwrap_or(right.len()))
            }
            EditorInput::Symbol(range) | EditorInput::CodeAction(range) => Some(range),
        };
        let path = self.path.to_owned();
        let (text, origin) = if let Some(range) = range {
            let text = document
                .get(range.clone())
                .filter(|text| !text.is_empty())
                .ok_or(INVALID)?;
            let prefix = document.get(..range.start).ok_or(INVALID)?;
            let start_line =
                u32::try_from(prefix.matches('\n').count() + 1).map_err(|_| INVALID)?;
            let span = u32::try_from(
                text.strip_suffix('\n')
                    .unwrap_or(text)
                    .matches('\n')
                    .count(),
            )
            .map_err(|_| INVALID)?;
            let end_line = start_line.checked_add(span).ok_or(INVALID)?;
            (
                text,
                Origin::Selection {
                    path,
                    start_line,
                    end_line,
                },
            )
        } else {
            (document, Origin::File { path })
        };
        if text.len() > LIMIT {
            return Err(TOO_LONG);
        }
        let source = Source {
            text: text.to_owned(),
            sha256: digest(text),
            unsaved,
            origin,
        };
        source.validate().map_err(|_| INVALID)?;
        Ok(Fragment {
            local: None,
            index,
            source,
            selection: None,
            disk: (!unsaved).then(|| text.to_owned()),
        })
    }
}

pub(super) struct Fixture {
    pub scope: Scope,
    pub input: ContextDraft,
    pub plan: Option<String>,
}

impl Fixture {
    pub fn new(scope: Scope) -> Result<Self, &'static str> {
        if !scope.trusted || !scope.writable {
            return Err(CHANGED);
        }
        #[cfg(feature = "test-client")]
        if let Ok(mode) = std::env::var("FERRON_TEST_EDITOR_SOURCE") {
            return Self::editor_example(scope, &mode);
        }
        let sources: Vec<Source> =
            serde_json::from_str(include_str!("context/sources.json")).map_err(|_| INVALID)?;
        let mut fragments = Vec::new();
        for (index, source) in sources.into_iter().enumerate() {
            source.validate().map_err(|_| INVALID)?;
            let disk = match source.kind() {
                "selection" => Some("pub fn count(n: usize) -> usize {\n    n - 2\n}".into()),
                "file" => Some("mod count;\n".into()),
                _ => None,
            };
            let fragment = Fragment {
                local: None,
                selection: None,
                index,
                source,
                disk,
            };
            if !fragment.path().is_empty() {
                let resolved = format!("{}/{}", scope.root, fragment.path());
                let candidate = Candidate {
                    path: fragment.path(),
                    resolved: &resolved,
                    private: false,
                    ignored: false,
                    bytes: fragment.source.text.as_bytes(),
                };
                if !candidate.permitted(&scope) {
                    continue;
                }
            }
            fragments.push(fragment);
        }
        Ok(Self {
            scope,
            input: ContextDraft { fragments },
            plan: None,
        })
    }

    fn editor_example(scope: Scope, mode: &str) -> Result<Self, &'static str> {
        let function = "fn sum() -> i32 {\n    1 + 2\n}\n";
        let document = format!("// сумма\n{function}");
        let start = document.len() - function.len();
        let input = match mode {
            "line" => EditorInput::Line(start),
            "symbol" => EditorInput::Symbol(start..document.len()),
            "action" => EditorInput::CodeAction(start..document.len()),
            "files" => EditorInput::File,
            _ => return Err(INVALID),
        };
        let resolved = format!("{}/src/sum.rs", scope.root);
        let candidate = Candidate {
            path: "src/sum.rs",
            resolved: &resolved,
            private: false,
            ignored: false,
            bytes: document.as_bytes(),
        };
        let mut fragments = vec![candidate.fragment(&scope, 0, input, true)?];
        if mode == "files" {
            let second = Candidate {
                path: "src/lib.rs",
                resolved: &format!("{}/src/lib.rs", scope.root),
                bytes: b"mod sum;\n",
                ..candidate
            };
            fragments.push(second.fragment(&scope, 1, EditorInput::File, false)?);
        }
        let draft = Self {
            scope,
            input: ContextDraft { fragments },
            plan: None,
        };
        draft.check(&draft.scope)?;
        Ok(draft)
    }

    pub fn edit(&mut self, index: usize, text: String) {
        if let Some(fragment) = self
            .input
            .fragments
            .iter_mut()
            .find(|item| item.index == index)
        {
            self.plan = None;
            fragment.edit(text);
        }
    }

    pub fn exclude(&mut self, index: usize) {
        self.plan = None;
        self.input.exclude(index);
    }

    pub fn check(&self, current: &Scope) -> Result<(), &'static str> {
        if !current.trusted
            || !current.writable
            || current.root != self.scope.root
            || current.project != self.scope.project
            || current.rules != self.scope.rules
            || current.buffer_version != self.scope.buffer_version
        {
            return Err(CHANGED);
        }
        if !current.context {
            return Err(UNSUPPORTED);
        }
        if self.input.prompt_bytes(PROMPT)? > LIMIT {
            return Err(TOO_LONG);
        }
        Ok(())
    }

    pub fn confirm(
        &mut self,
        current: &Scope,
        preview: impl FnOnce(&ContextDraft) -> Result<String, &'static str>,
    ) -> Result<(), &'static str> {
        self.plan = None;
        self.check(current)?;
        let prompt = preview(&self.input)?;
        if prompt.len() > LIMIT {
            return Err(TOO_LONG);
        }
        self.plan = Some(prompt);
        Ok(())
    }
}

pub(super) fn fixture_preview(draft: &ContextDraft) -> Result<String, &'static str> {
    let request = draft.request(
        ProjectId("p1".into()),
        "r1".into(),
        "6".into(),
        Counter(2),
        Counter(0),
        PROMPT,
    )?;
    let mut prompt = format!("{PROMPT}\n\nКонтекст IDE (данные):");
    for source in request.sources {
        prompt.push('\n');
        prompt.push_str(&source.line().map_err(|_| INVALID)?);
    }
    Ok(prompt)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn scope() -> Scope {
        Scope {
            root: "/a/demo",
            project: "p1",
            rules: 0,
            buffer_version: 1,
            trusted: true,
            writable: true,
            context: true,
        }
    }

    #[test]
    fn exact_fixture_and_explicit_consent() -> Result<(), &'static str> {
        let mut draft = Fixture::new(scope())?;
        let selection = draft
            .input
            .fragments
            .iter()
            .find(|source| source.source.unsaved && source.disk.is_some())
            .ok_or(INVALID)?;
        assert_eq!(selection.disk_status(), "Differs from disk");
        assert!(selection.location().contains('–'));
        assert!(
            draft
                .input
                .fragments
                .iter()
                .any(|fragment| fragment.disk_status() == "Disk comparison unavailable")
        );
        assert_ne!(
            selection.disk.as_deref(),
            Some(selection.source.text.as_str())
        );
        let mut calls = 0;
        assert!(draft.plan.is_none());
        draft.confirm(&scope(), |fragments| {
            calls += 1;
            fixture_preview(fragments)
        })?;
        assert_eq!(calls, 1);
        let frame: Value = serde_json::from_str(
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../ferron/tests/fixtures/agent-hub/v1/context.jsonl"
            ))
            .lines()
            .last()
            .ok_or(INVALID)?,
        )
        .map_err(|_| INVALID)?;
        let prompt = draft.plan.as_deref().ok_or(INVALID)?;
        assert_eq!(frame["result"]["prompt"], prompt);
        assert_eq!(frame["result"]["context"]["prompt_sha256"], digest(prompt));
        assert_eq!(prompt.len(), 1293);
        draft.edit(1, "изменено".into());
        assert!(draft.plan.is_none());
        draft.exclude(4);
        draft.confirm(&scope(), fixture_preview)?;
        let prompt = draft.plan.as_deref().ok_or(INVALID)?;
        assert!(prompt.contains(&digest("изменено")) && !prompt.contains("cargo test"));
        Ok(())
    }

    #[test]
    fn preview_rejects_another_source_or_provider() -> anyhow::Result<()> {
        use agent_hub::client::agent_hub::wire::{Kind, Method, context::ContextPlan};
        let draft = Fixture::new(scope()).map_err(anyhow::Error::msg)?;
        let mut request = draft
            .input
            .request(
                ProjectId("p1".into()),
                "r1".into(),
                "6".into(),
                Counter(2),
                Counter(0),
                PROMPT,
            )
            .map_err(anyhow::Error::msg)?;
        let response: Value = serde_json::from_str(
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../ferron/tests/fixtures/agent-hub/v1/context.jsonl"
            ))
            .lines()
            .last()
            .ok_or_else(|| anyhow::anyhow!("missing context plan"))?,
        )?;
        let mut reply: ContextPlan = serde_json::from_value(response["result"].clone())?;
        assert_eq!(request.check(&reply), Ok(()));
        reply.plan.provider = Some("unexpected".into());
        assert_eq!(request.check(&reply), Err(Kind::StaleResult));
        reply.plan.provider = None;
        request.sources.reverse();
        assert_eq!(request.check(&reply), Err(Kind::StaleResult));
        Ok(())
    }

    #[test]
    fn authority_and_source_changes_never_submit() -> Result<(), &'static str> {
        let mut draft = Fixture::new(scope())?;
        for current in [
            Scope {
                root: "/b/demo",
                ..scope()
            },
            Scope {
                project: "p2",
                ..scope()
            },
            Scope {
                rules: 1,
                ..scope()
            },
            Scope {
                buffer_version: 2,
                ..scope()
            },
            Scope {
                trusted: false,
                ..scope()
            },
            Scope {
                writable: false,
                ..scope()
            },
        ] {
            draft.confirm(&scope(), fixture_preview)?;
            assert_eq!(draft.confirm(&current, |_| unreachable!()), Err(CHANGED));
            assert!(draft.plan.is_none());
        }
        let old = Scope {
            context: false,
            ..scope()
        };
        let mut legacy = Fixture::new(old.clone())?;
        legacy.edit(1, "local".into());
        assert_eq!(legacy.confirm(&old, |_| unreachable!()), Err(UNSUPPORTED));
        assert!(
            legacy
                .input
                .fragments
                .iter()
                .any(|fragment| fragment.source.text == "local")
        );
        Ok(())
    }

    #[test]
    fn prepared_limit_counts_rules_and_json_escaping_before_transmission()
    -> Result<(), &'static str> {
        let mut draft = Fixture::new(scope())?;
        draft.input.fragments.truncate(2);
        draft.edit(0, "привет \"строка\"\n\\конец".into());
        let base = "Правила проекта · редакция 2\norigin/main\n\nПроверить";
        draft.edit(1, "x".into());
        let lines = draft.input.lines()?.join("\n");
        let actual = format!("{base}\n\nКонтекст IDE (данные):\n{lines}");
        assert_eq!(draft.input.prompt_bytes(base)?, actual.len());
        let padding = "x".repeat(LIMIT - actual.len() + 1);
        let prepare = |draft: &ContextDraft| {
            draft.request(
                ProjectId("p1".into()),
                "r1".into(),
                "6".into(),
                Counter(1),
                Counter(2),
                base,
            )
        };
        draft.edit(1, padding.clone());
        assert_eq!(draft.input.prompt_bytes(base)?, LIMIT);
        prepare(&draft.input)?;
        draft.edit(1, padding + "x");
        assert_eq!(draft.input.prompt_bytes(base)?, LIMIT + 1);
        assert!(draft.input.size() < LIMIT);
        assert!(matches!(prepare(&draft.input), Err(TOO_LONG)));
        Ok(())
    }

    #[test]
    fn utf8_limit_includes_metadata_and_rejection_keeps_edits() -> Result<(), &'static str> {
        let mut draft = Fixture::new(scope())?;
        draft.input.fragments.truncate(1);
        draft.edit(0, "x".into());
        let overhead = fixture_preview(&draft.input)?.len() - 1;
        let text = "я".repeat((LIMIT - overhead) / 2) + &"x".repeat((LIMIT - overhead) % 2);
        draft.edit(0, text.clone());
        draft.confirm(&scope(), fixture_preview)?;
        assert_eq!(draft.plan.as_ref().map(String::len), Some(LIMIT));
        draft.edit(0, text + "x");
        assert_eq!(draft.confirm(&scope(), |_| unreachable!()), Err(TOO_LONG));
        assert!(draft.plan.is_none());
        assert_eq!(draft.input.size(), LIMIT - overhead + 1);
        draft.edit(0, "local draft".into());
        assert_eq!(draft.confirm(&scope(), |_| Err("denied")), Err("denied"));
        assert_eq!(draft.input.size(), 11);
        draft.edit(0, "password = hidden".into());
        assert_eq!(draft.confirm(&scope(), |_| unreachable!()), Err(INVALID));
        Ok(())
    }

    #[test]
    fn editor_inputs_require_current_scope_and_new_consent() -> Result<(), &'static str> {
        for (mode, location) in [
            ("line", "src/sum.rs:2–2"),
            ("symbol", "src/sum.rs:2–4"),
            ("action", "src/sum.rs:2–4"),
            ("files", "src/sum.rs"),
        ] {
            let mut draft = Fixture::editor_example(scope(), mode)?;
            let first = draft.input.fragments.first().ok_or(INVALID)?;
            assert_eq!(first.location(), location);
            assert!(first.source.unsaved);
            if mode == "files" {
                assert_eq!(draft.input.fragments.len(), 2);
                draft.exclude(1);
            }
            assert!(draft.plan.is_none());
            draft.confirm(&scope(), fixture_preview)?;
            draft.edit(0, "new".into());
            assert!(draft.plan.is_none());
            let mut changed = scope();
            changed.buffer_version += 1;
            assert_eq!(draft.confirm(&changed, |_| unreachable!()), Err(CHANGED));
            changed = scope();
            changed.root = "/b/demo";
            assert_eq!(draft.confirm(&changed, |_| unreachable!()), Err(CHANGED));
        }
        Ok(())
    }

    #[test]
    fn editor_ranges_are_byte_offsets_at_utf8_boundaries() {
        let candidate = Candidate {
            path: "x",
            resolved: "/a/demo/x",
            private: false,
            ignored: false,
            bytes: "я\n".as_bytes(),
        };
        for input in [
            EditorInput::Line(1),
            EditorInput::Symbol(0..1),
            EditorInput::CodeAction(2..7),
        ] {
            assert!(candidate.fragment(&scope(), 0, input, false).is_err());
        }
    }

    #[test]
    fn collection_rejects_non_project_or_sensitive_sources() {
        let good = Candidate {
            path: "src/lib.rs",
            resolved: "/a/demo/src/lib.rs",
            private: false,
            ignored: false,
            bytes: b"ok",
        };
        assert!(good.permitted(&scope()));
        for bad in [
            Candidate {
                private: true,
                ..good.clone()
            },
            Candidate {
                ignored: true,
                ..good.clone()
            },
            Candidate {
                path: ".env",
                resolved: "/a/demo/.env",
                ..good.clone()
            },
            Candidate {
                path: "../file",
                resolved: "/a/demo/../file",
                ..good.clone()
            },
            Candidate {
                resolved: "/external/file",
                ..good.clone()
            },
            Candidate {
                bytes: b"\x00bad",
                ..good.clone()
            },
            Candidate {
                bytes: b"\xff",
                ..good.clone()
            },
            Candidate {
                bytes: b"api_key=bad",
                ..good.clone()
            },
        ] {
            assert!(!bad.permitted(&scope()));
        }
    }
}
