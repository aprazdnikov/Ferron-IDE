//! IPC 1.2. Context is transient input, never a launch command.
use super::{Counter, Kind, Method, Plan, ProjectId, Response, TaskOptions};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

#[must_use]
pub fn text_hash(text: &str) -> String {
    use std::fmt::Write;
    Sha256::digest(text.as_bytes()).iter().fold(String::with_capacity(64), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RulesQuery {
    pub project_id: ProjectId,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Rules {
    pub project_id: ProjectId,
    pub rules_revision: Counter,
    pub enabled: bool,
    pub text: String,
    pub isolate_new_tasks: bool,
    pub git: Option<serde_json::Value>,
    pub workflow: Option<serde_json::Value>,
}
impl Response for Rules {}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub repository_id: String,
    pub mode: String,
    pub base: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ContextPreview {
    pub project_id: ProjectId,
    pub task_id: String,
    pub expected_revision: Counter,
    pub rules_revision: Counter,
    pub action: String,
    pub agent: String,
    pub options: TaskOptions,
    pub target: Target,
    pub sources: Vec<Source>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Origin {
    File {
        path: String,
    },
    Selection {
        path: String,
        start_line: u32,
        end_line: u32,
    },
    Diagnostic {
        path: String,
        start_line: u32,
        end_line: u32,
        severity: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        source: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        code: Option<String>,
    },
    Test {
        test_name: String,
        module: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        path: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        start_line: Option<u32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        end_line: Option<u32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        build_system: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        stack: Option<Vec<String>>,
    },
    Command {
        command: String,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        #[schemars(with = "Option<i32>")]
        exit_code: Option<i32>,
        redacted: bool,
        truncated: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        build_system: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        stack: Option<Vec<String>>,
    },
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Source {
    pub text: String,
    pub sha256: String,
    pub unsaved: bool,
    #[serde(flatten)]
    pub origin: Origin,
}
impl Source {
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self.origin {
            Origin::File { .. } => "file",
            Origin::Selection { .. } => "selection",
            Origin::Diagnostic { .. } => "diagnostic",
            Origin::Test { .. } => "test",
            Origin::Command { .. } => "command",
        }
    }
    pub fn validate(&self) -> Result<(), Kind> {
        if text_hash(&self.text) != self.sha256 {
            return Err(Kind::StaleResult);
        }
        let blank = |s: &String| s.trim().is_empty();
        let (path, range) = match &self.origin {
            Origin::File { path } => (path, None),
            Origin::Selection { path, start_line, end_line } => {
                (path, Some((*start_line, *end_line)))
            }
            Origin::Diagnostic { path, start_line, end_line, severity, source, code } => {
                if blank(severity)
                    || source.as_ref().is_some_and(blank)
                    || code.as_ref().is_some_and(blank)
                {
                    return Err(Kind::Unsupported);
                }
                (path, Some((*start_line, *end_line)))
            }
            Origin::Test {
                test_name, module, path, start_line, end_line, build_system, ..
            } => {
                if blank(test_name) || blank(module) || build_system.as_ref().is_some_and(blank) {
                    return Err(Kind::Unsupported);
                }
                match (path, start_line, end_line) {
                    (None, None, None) => return Ok(()),
                    (Some(p), None, None) => (p, None),
                    (Some(p), Some(a), Some(b)) => (p, Some((*a, *b))),
                    _ => return Err(Kind::Unsupported),
                }
            }
            Origin::Command { command, build_system, .. } => {
                return if blank(command) || build_system.as_ref().is_some_and(blank) {
                    Err(Kind::Unsupported)
                } else {
                    Ok(())
                };
            }
        };
        if path.contains([':', '\\'])
            || path.chars().any(char::is_control)
            || path.split('/').any(|p| matches!(p, "" | "." | ".."))
        {
            return Err(Kind::WrongProject);
        }
        if range.is_some_and(|(a, b)| a == 0 || a > b) {
            return Err(Kind::Unsupported);
        }
        Ok(())
    }
    pub fn line(&self) -> Result<String, Kind> {
        self.validate()?;
        let fields: BTreeMap<String, serde_json::Value> =
            serde_json::from_value(serde_json::to_value(self).map_err(|_| Kind::Unsupported)?)
                .map_err(|_| Kind::Unsupported)?;
        serde_json::to_string(&fields).map_err(|_| Kind::Unsupported)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct SourceInfo {
    pub index: usize,
    pub kind: String,
    pub sha256: String,
    pub disk: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Checkout {
    #[serde(flatten)]
    pub target: Target,
    pub actual_root: String,
    pub branch: Option<String>,
    pub sha: Option<String>,
    pub dirty: Option<bool>,
    pub includes: Option<Vec<String>>,
    pub excludes: Vec<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Context {
    pub prompt_bytes: usize,
    pub prompt_sha256: String,
    pub sources_bytes: usize,
    pub sources: Vec<SourceInfo>,
    pub rules: Rules,
    pub options: TaskOptions,
    pub target: Checkout,
    pub access: serde_json::Value,
    pub verification: serde_json::Value,
    pub limits: serde_json::Value,
    pub warnings: Vec<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ContextPlan {
    #[serde(flatten)]
    pub plan: Plan,
    pub context: Context,
}
impl Response for ContextPlan {}
impl Method for ContextPreview {
    type Output = ContextPlan;
    const NAME: &'static str = "tasks.preview";
    const CAPABILITY: &'static str = "context";
    fn project(&self) -> Option<&ProjectId> {
        Some(&self.project_id)
    }
    fn check(&self, r: &ContextPlan) -> Result<(), Kind> {
        let p = &r.plan;
        let ctx = &r.context;
        self.project_id.check(&p.project_id)?;
        self.project_id.check(&ctx.rules.project_id)?;
        if self.task_id != p.task_id || p.revision.is_none_or(|v| v.0 != self.expected_revision.0) {
            return Err(Kind::StaleRevision);
        }
        if self.rules_revision.0 != p.rules_revision.0
            || p.rules_revision.0 != ctx.rules.rules_revision.0
        {
            return Err(Kind::StaleRules);
        }
        if p.allowed_actions.as_ref().is_none_or(|a| !a.is_empty())
            || !ctx.warnings.iter().any(|w| w == "preview_only")
            || p.agent != self.agent
            || self.target.repository_id != ctx.target.target.repository_id
            || self.target.mode != ctx.target.target.mode
            || self.target.base != ctx.target.target.base
            || ctx.sources_bytes != self.sources.iter().map(|s| s.text.len()).sum::<usize>()
            || ctx.prompt_bytes != p.prompt.len()
            || ctx.prompt_sha256 != text_hash(&p.prompt)
            || ctx.sources.len() != self.sources.len()
            || self
                .sources
                .iter()
                .zip(&ctx.sources)
                .enumerate()
                .any(|(i, (s, m))| m.index != i || s.kind() != m.kind || s.sha256 != m.sha256)
        {
            return Err(Kind::StaleResult);
        }
        Ok(())
    }
}
