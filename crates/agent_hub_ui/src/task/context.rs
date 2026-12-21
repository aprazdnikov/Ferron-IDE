use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

const LIMIT: usize = 16_384;
const INVALID: &str = "Check context sources";
const TOO_LONG: &str = "Shorten or exclude fragments (16,384 UTF-8 bytes maximum)";
const CHANGED: &str = "Context changed. Review again";
const UNSUPPORTED: &str = "Context unsupported · Draft kept locally";
const PROMPT: &str = "Исправь обработку нуля. Сохрани сигнатуру функции.";

pub(super) fn digest(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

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

fn safe_text(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    !text.trim().is_empty()
        && !text
            .chars()
            .any(|character| character.is_control() && !matches!(character, '\n' | '\r' | '\t'))
        && ![
            "private key",
            "password",
            "secret",
            "api_key",
            "api-key",
            "apikey",
            "token",
            "bearer ",
            "authorization:",
            "ghp_",
            "github_pat_",
            "sk-",
            "akia",
            "://",
        ]
        .iter()
        .any(|marker| lower.contains(marker))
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

pub(super) struct Fragment {
    pub index: usize,
    pub text: String,
    pub disk: Option<&'static str>,
    pub metadata: BTreeMap<String, Value>,
}

impl Fragment {
    pub fn path(&self) -> &str {
        self.metadata
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or_default()
    }

    pub fn unsaved(&self) -> bool {
        self.metadata.get("unsaved") == Some(&Value::Bool(true))
    }
}

pub(super) struct ContextDraft {
    pub scope: Scope,
    pub fragments: Vec<Fragment>,
    pub plan: Option<String>,
}

impl ContextDraft {
    pub fn fixture(scope: Scope) -> Result<Self, &'static str> {
        if !scope.trusted || !scope.writable {
            return Err(CHANGED);
        }
        let sources: Vec<BTreeMap<String, Value>> =
            serde_json::from_str(include_str!("context/sources.json")).map_err(|_| INVALID)?;
        let mut fragments = Vec::new();
        for (index, mut metadata) in sources.into_iter().enumerate() {
            let Some(Value::String(text)) = metadata.remove("text") else {
                return Err(INVALID);
            };
            if metadata.remove("sha256") != Some(Value::String(digest(&text))) {
                return Err(INVALID);
            }
            let disk = match metadata.get("kind").and_then(Value::as_str) {
                Some("selection") => Some("pub fn count(n: usize) -> usize {\n    n - 2\n}"),
                Some("file") => Some("mod count;\n"),
                Some("diagnostic" | "test" | "command") => None,
                _ => return Err(INVALID),
            };
            let fragment = Fragment {
                index,
                text,
                disk,
                metadata,
            };
            if !fragment.path().is_empty() {
                let resolved = format!("{}/{}", scope.root, fragment.path());
                let candidate = Candidate {
                    path: fragment.path(),
                    resolved: &resolved,
                    private: false,
                    ignored: false,
                    bytes: fragment.text.as_bytes(),
                };
                if !candidate.permitted(&scope) {
                    continue;
                }
            }
            fragments.push(fragment);
        }
        Ok(Self {
            scope,
            fragments,
            plan: None,
        })
    }

    pub fn edit(&mut self, index: usize, text: String) {
        if let Some(fragment) = self.fragments.iter_mut().find(|item| item.index == index) {
            self.plan = None;
            fragment.text = text;
        }
    }

    pub fn exclude(&mut self, index: usize) {
        self.plan = None;
        self.fragments.retain(|fragment| fragment.index != index);
    }

    pub fn size(&self) -> usize {
        self.fragments
            .iter()
            .map(|fragment| fragment.text.len())
            .sum()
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
        if self.size() > LIMIT {
            return Err(TOO_LONG);
        }
        if self.fragments.is_empty()
            || self
                .fragments
                .iter()
                .any(|fragment| !safe_text(&fragment.text))
        {
            return Err(INVALID);
        }
        if fixture_preview(&self.fragments)?.len() > LIMIT {
            return Err(TOO_LONG);
        }
        Ok(())
    }

    pub fn confirm(
        &mut self,
        current: &Scope,
        preview: impl FnOnce(&[Fragment]) -> Result<String, &'static str>,
    ) -> Result<(), &'static str> {
        self.plan = None;
        self.check(current)?;
        let prompt = preview(&self.fragments)?;
        if prompt.len() > LIMIT {
            return Err(TOO_LONG);
        }
        self.plan = Some(prompt);
        Ok(())
    }
}

pub(super) fn fixture_preview(fragments: &[Fragment]) -> Result<String, &'static str> {
    let mut prompt = format!("{PROMPT}\n\nКонтекст IDE (данные):");
    for fragment in fragments {
        let mut fields = fragment.metadata.clone();
        fields.insert("text".into(), Value::String(fragment.text.clone()));
        fields.insert("sha256".into(), Value::String(digest(&fragment.text)));
        prompt.push('\n');
        prompt.push_str(&serde_json::to_string(&fields).map_err(|_| INVALID)?);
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
        let mut draft = ContextDraft::fixture(scope())?;
        let mut calls = 0;
        assert!(draft.plan.is_none());
        draft.confirm(&scope(), |fragments| {
            calls += 1;
            fixture_preview(fragments)
        })?;
        assert_eq!(calls, 1);
        let frame: Value = serde_json::from_str(
            include_str!("context/preview.jsonl")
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
    fn authority_and_source_changes_never_submit() -> Result<(), &'static str> {
        let mut draft = ContextDraft::fixture(scope())?;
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
        let mut legacy = ContextDraft::fixture(old.clone())?;
        legacy.edit(1, "local".into());
        assert_eq!(legacy.confirm(&old, |_| unreachable!()), Err(UNSUPPORTED));
        assert!(
            legacy
                .fragments
                .iter()
                .any(|fragment| fragment.text == "local")
        );
        Ok(())
    }

    #[test]
    fn utf8_limit_includes_metadata_and_rejection_keeps_edits() -> Result<(), &'static str> {
        let mut draft = ContextDraft::fixture(scope())?;
        draft.fragments.truncate(1);
        draft.edit(0, "x".into());
        let overhead = fixture_preview(&draft.fragments)?.len() - 1;
        let text = "я".repeat((LIMIT - overhead) / 2) + &"x".repeat((LIMIT - overhead) % 2);
        draft.edit(0, text.clone());
        draft.confirm(&scope(), fixture_preview)?;
        assert_eq!(draft.plan.as_ref().map(String::len), Some(LIMIT));
        draft.edit(0, text + "x");
        assert_eq!(draft.confirm(&scope(), |_| unreachable!()), Err(TOO_LONG));
        assert!(draft.plan.is_none());
        assert_eq!(draft.size(), LIMIT - overhead + 1);
        draft.edit(0, "local draft".into());
        assert_eq!(draft.confirm(&scope(), |_| Err("denied")), Err("denied"));
        assert_eq!(draft.size(), 11);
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
