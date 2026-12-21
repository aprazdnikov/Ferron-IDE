use crate::context::{ContextDraft, Fragment, INVALID, LIMIT, TOO_LONG, safe_text};
pub(super) use agent_hub::client::agent_hub::wire::context::text_hash as digest;
use agent_hub::client::agent_hub::wire::{Counter, ProjectId, context::Source};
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
            && safe_text(self.path)
            && !self.path.contains(['\\', ':'])
            && self.path.split('/').all(|part| {
                !part.is_empty()
                    && !part.starts_with('.')
                    && !matches!(
                        part.to_ascii_lowercase().as_str(),
                        "id_rsa" | "id_ed25519" | "credentials" | "node_modules" | "target"
                    )
            })
            && ![".pem", ".key", ".p12", ".pfx", ".env", ".der"]
                .iter()
                .any(|suffix| self.path.to_ascii_lowercase().ends_with(suffix))
            && std::path::Path::new(scope.root).join(self.path)
                == std::path::Path::new(self.resolved)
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
