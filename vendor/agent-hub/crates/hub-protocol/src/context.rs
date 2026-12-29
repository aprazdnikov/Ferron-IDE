//! IPC 1.2. Context is transient input, never a launch command.
use super::{Counter, Kind, Method, Plan, ProjectId, Response, TaskOptions};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

#[must_use]
pub fn text_hash(text: &str) -> String {
    use std::fmt::Write;
    Sha256::digest(text.as_bytes())
        .iter()
        .fold(String::with_capacity(64), |mut s, b| {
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
            Origin::Selection {
                path,
                start_line,
                end_line,
            } => (path, Some((*start_line, *end_line))),
            Origin::Diagnostic {
                path,
                start_line,
                end_line,
                severity,
                source,
                code,
            } => {
                if blank(severity)
                    || source.as_ref().is_some_and(blank)
                    || code.as_ref().is_some_and(blank)
                {
                    return Err(Kind::Unsupported);
                }
                (path, Some((*start_line, *end_line)))
            }
            Origin::Test {
                test_name,
                module,
                path,
                start_line,
                end_line,
                build_system,
                ..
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
            Origin::Command {
                command,
                build_system,
                ..
            } => {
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmation: Option<Confirmation>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ContextPlan {
    #[serde(flatten)]
    pub plan: Plan,
    pub context: Context,
}
impl Response for ContextPlan {}

#[must_use]
pub fn configured(agent: &str, options: &super::TaskOptions) -> bool {
    matches!(
        agent,
        "codex" | "claude" | "qwen" | "opencode" | "hermes" | "pi"
    ) && options.mode.is_none()
        && options.effort.is_none()
        && options.model.as_ref().is_none_or(|m| {
            !m.is_empty()
                && m.len() <= 128
                && !m.starts_with('-')
                && m.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"./_:-".contains(&b))
        })
}

#[must_use]
pub fn supports_options(agent: &str, model: Option<&str>, options: &super::TaskOptions) -> bool {
    configured(agent, options)
        && options.model.as_deref().is_none_or(|m| Some(m) == model)
        && configured(
            agent,
            &super::TaskOptions {
                model: model.map(str::to_owned),
                mode: None,
                effort: None,
            },
        )
}

impl Context {
    fn matches_policy(&self, offline: bool) -> bool {
        use serde_json::Value;
        let access = &self.access;
        let verification = &self.verification;
        if access.get("profile").and_then(Value::as_str)
            != Some(if offline { "offline" } else { "configured" })
            || access.get("network").and_then(Value::as_bool)
                != Some(
                    !(offline
                        || (self.target.target.mode == "isolated"
                            && access["source_protection"] == "os_readonly")),
                )
            || access.get("approval").and_then(Value::as_str)
                != Some(if offline { "ask" } else { "provider" })
            || verification.get("reviewer") != Some(&Value::Null)
        {
            return false;
        }
        let mode = verification.get("mode").and_then(Value::as_str);
        let Some(checks) = verification.get("checks").and_then(Value::as_array) else {
            return false;
        };
        let Some(workflow) = &self.rules.workflow else {
            return mode == Some("disabled") && checks.is_empty();
        };
        // Both inherited and custom workflows expose their exact host command.
        let Some(command) = workflow.get("command").and_then(Value::as_str) else {
            return false;
        };
        !command.trim().is_empty()
            && command.len() <= 2048
            && !command.contains('\0')
            && mode == Some("configured")
            && matches!(checks.as_slice(),[only] if only.as_str()==Some(command))
    }
}

impl ContextPreview {
    pub fn source_suffix(&self) -> Result<String, Kind> {
        if self.sources.is_empty() {
            if configured(&self.agent, &self.options) {
                return Ok(String::new());
            }
            return Err(Kind::Unsupported);
        }
        let mut suffix = String::from("\n\nКонтекст IDE (данные):\n");
        for (index, source) in self.sources.iter().enumerate() {
            if index > 0 {
                suffix.push('\n');
            }
            suffix.push_str(&source.line()?);
            if suffix.len() > 16_384 {
                return Err(Kind::LimitExceeded);
            }
        }
        Ok(suffix)
    }

    #[must_use]
    pub fn fixture_options(&self) -> bool {
        self.agent == "fixture"
            && self.options.model.as_deref().unwrap_or("scripted") == "scripted"
            && self.options.mode.as_deref().unwrap_or("offline") == "offline"
            && self.options.effort.is_none()
    }

    fn matches_profile(&self, r: &ContextPlan) -> bool {
        let p = &r.plan;
        let c = &r.context;
        let t = &c.target;
        let offline = self.fixture_options();
        let selection = if offline {
            p.model.as_deref() == Some("scripted")
                && p.policy == "offline"
                && c.options.mode.as_deref() == Some("offline")
        } else {
            configured(&self.agent, &self.options)
                && p.policy == "configured"
                && c.access
                    .get("cli")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|s| s.len() > 1 && super::review::checkout_path(s))
                && (self.options.model.is_none() || p.model == self.options.model)
                && configured(&self.agent, &c.options)
                && c.options.mode.is_none()
        };
        selection
            && self.action == "start"
            && match self.target.base.as_str() {
                "workspace" => {
                    self.target.mode == "shared"
                        && t.branch.is_none()
                        && t.sha.is_none()
                        && t.dirty.is_none()
                }
                "prepared" => {
                    matches!(self.target.mode.as_str(), "shared" | "isolated")
                        && t.branch.as_ref().is_some_and(|b| !b.is_empty())
                        && t.sha.as_deref().is_some_and(super::git::sha)
                        && t.dirty == Some(false)
                        && p.preview_id.starts_with("context:confirm:git:")
                        && if offline {
                            c.rules.git
                                == Some(serde_json::json!({"remote":"origin","base":"main"}))
                        } else {
                            c.rules.git.as_ref().is_some_and(|g| {
                                ["remote", "base"]
                                    .iter()
                                    .all(|k| g[*k].as_str().is_some_and(|v| !v.is_empty()))
                            })
                        }
                        && c.warnings.iter().any(|w| w == "unsaved_context")
                            == self.sources.iter().any(|s| s.unsaved)
                }
                _ => false,
            }
            && !self.target.repository_id.is_empty()
            && p.base == self.target.base
            && p.preview_id
                .strip_prefix("context:")
                .is_some_and(|id| !id.is_empty() && !id.contains(char::is_whitespace))
            && p.provider.is_none()
            && c.options.model == p.model
            && c.options.effort.is_none()
            && c.matches_policy(offline)
            && super::review::checkout_path(&t.actual_root)
            && t.includes.is_none()
            && t.excludes == ["unsaved_buffers"]
            && p.last_run.is_none()
    }
}
impl Method for ContextPreview {
    type Output = ContextPlan;
    const NAME: &'static str = "tasks.preview";
    const CAPABILITY: &'static str = "context";
    fn project(&self) -> Option<&ProjectId> {
        Some(&self.project_id)
    }
    fn check(&self, r: &ContextPlan) -> Result<(), Kind> {
        self.check_plan(r, None)
    }
}
impl ContextPreview {
    /// Hash a versioned tuple, never an extensible reply object. The prompt
    /// already commits to every canonical source line in request order.
    pub fn snapshot_hash(&self, r: &ContextPlan) -> Result<String, Kind> {
        self.snapshot_hash_for(r, "tasks.start")
    }

    /// The method is part of the immutable intent, even for equal prompt bytes.
    pub fn snapshot_hash_for(&self, r: &ContextPlan, method: &str) -> Result<String, Kind> {
        let ctx = &r.context;
        let sources = ctx
            .sources
            .iter()
            .map(|m| (m.index, &m.kind, &m.sha256, &m.disk))
            .collect::<Vec<_>>();
        let mut tuple = serde_json::json!([
            "hub.snapshot.v1",
            r.plan.preview_id,
            method,
            self.project_id,
            self.task_id,
            self.expected_revision,
            self.rules_revision,
            self.action,
            self.agent,
            if self.fixture_options() {
                &self.options.model
            } else {
                &r.plan.model
            },
            self.options.mode,
            self.options.effort,
            self.target.repository_id,
            self.target.mode,
            self.target.base,
            ctx.target.actual_root,
            ctx.prompt_sha256,
            sources
        ]);
        if self.target.base == "prepared" {
            tuple.as_array_mut().ok_or(Kind::Unsupported)?.extend([
                serde_json::json!(ctx.target.branch),
                serde_json::json!(ctx.target.sha),
            ]);
        }
        if !self.fixture_options() {
            let mut execution = serde_json::json!({"access":ctx.access,"verification":ctx.verification,"rules":ctx.rules,"options":ctx.options,"policy":r.plan.policy,"model":r.plan.model,"provider":r.plan.provider});
            execution.sort_all_objects();
            tuple
                .as_array_mut()
                .ok_or(Kind::Unsupported)?
                .push(execution);
        }
        Ok(text_hash(
            &serde_json::to_string(&tuple).map_err(|_| Kind::Unsupported)?,
        ))
    }

    fn check_plan(&self, r: &ContextPlan, intent: Option<ConfirmMethod>) -> Result<(), Kind> {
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
        let waiting = match (p.wait_reason.as_deref(), &p.occupied_by) {
            (None, None) => true,
            (Some("workspace_busy"), _) | (Some("slots_full"), None) => {
                intent == Some(ConfirmMethod::Enqueue)
            }
            _ => false,
        };
        if !waiting {
            return Err(Kind::StaleResult);
        }
        if let Some(method) = intent {
            let prefix = match (self.fixture_options(), self.target.base.as_str()) {
                (true, "workspace") => "context:confirm:",
                (true, "prepared") => "context:confirm:git:",
                (false, "workspace") => "context:confirm:cli:",
                (false, "prepared") => "context:confirm:git:cli:",
                _ => return Err(Kind::StaleResult),
            };
            if !p
                .preview_id
                .strip_prefix(prefix)
                .is_some_and(|id| !id.is_empty() && !id.contains(':'))
            {
                return Err(Kind::StaleResult);
            }
            let proof = ctx.confirmation.as_ref().ok_or(Kind::StaleResult)?;
            if proof.method != method
                || proof.snapshot_sha256 != self.snapshot_hash_for(r, method.name())?
                || ctx.sources.iter().any(|m| {
                    !matches!(
                        m.disk.as_str(),
                        "matches" | "differs" | "missing" | "unknown" | "not_applicable"
                    )
                })
            {
                return Err(Kind::StaleResult);
            }
        }
        if !self.matches_profile(r)
            || p.prompt.trim().is_empty()
            || p.prompt.len() > 16_384
            || !self
                .source_suffix()
                .is_ok_and(|suffix| p.prompt.ends_with(&suffix))
            || !r.valid_intent(intent)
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

fn set(schema: &mut serde_json::Value, path: &str, key: &str, value: serde_json::Value) {
    if let Some(fields) = schema
        .pointer_mut(path)
        .and_then(serde_json::Value::as_object_mut)
    {
        fields.insert(key.into(), value);
    }
}

// Flattening Origin into Source requires closing the union after evaluating
// both the common fields and the selected branch (JSON Schema 2020-12).
pub(crate) fn constrain_schema(method: &mut serde_json::Value) {
    use serde_json::Value;
    use serde_json::json;
    for def in ["ContextPreview", "ConfirmPreview", "EnqueuePreview"] {
        set(
            method,
            &format!("/request/$defs/{def}"),
            "anyOf",
            json!([{"properties":{"sources":{"minItems":1}}},{"properties":{"agent":{"enum":["codex","qwen","claude","pi","opencode","hermes"]}}}]),
        );
    }
    let hash = json!({"type":"string","pattern":"^[0-9a-f]{64}$","maxLength":64});
    set(
        method,
        "/response/$defs/ContextPlan/properties/preview_id",
        "pattern",
        json!(r"^context:\S+$"),
    );
    let queue = method.pointer("/request/$defs/EnqueuePreview").is_some();
    if queue && let Some(plan) = method.pointer_mut("/response/$defs/ContextPlan") {
        // The owner is optional even for a busy workspace (e.g. a reservation).
        set(
            plan,
            "/properties",
            "wait_reason",
            json!({"enum":[null,"workspace_busy","slots_full"]}),
        );
        set(
            plan,
            "",
            "if",
            json!({"required":["occupied_by"],"properties":{"occupied_by":{"type":"string"}}}),
        );
        set(
            plan,
            "",
            "then",
            json!({"required":["wait_reason"],"properties":{"wait_reason":{"const":"workspace_busy"}}}),
        );
    }
    if queue || method.pointer("/request/$defs/ConfirmPreview").is_some() {
        let intent = if queue {
            "queue.enqueue"
        } else {
            "tasks.start"
        };
        let def = if queue {
            "EnqueuePreview"
        } else {
            "ConfirmPreview"
        };
        set(
            method,
            &format!("/request/$defs/{def}/properties"),
            "confirm_method",
            json!({"const":intent}),
        );
        set(
            method,
            "/response/$defs/Confirmation/properties",
            "method",
            json!({"const":intent}),
        );
        set(
            method,
            "/response/$defs/ContextPlan/properties/preview_id",
            "pattern",
            json!(r"^context:confirm:\S+$"),
        );
        set(
            method,
            "/response/$defs/ContextPlan/properties",
            "allowed_actions",
            json!({"const":[intent]}),
        );
        set(
            method,
            "/response/$defs/Context/properties",
            "confirmation",
            json!({"$ref":"#/$defs/Confirmation"}),
        );
        set(
            method,
            "/response/$defs/SourceInfo/properties/disk",
            "enum",
            json!(["matches", "differs", "missing", "unknown", "not_applicable"]),
        );
        set(
            method,
            "/response/$defs/Confirmation/properties",
            "ttl_ms",
            json!({"const":300_000}),
        );
        for (def, key) in [
            ("Context", "confirmation"),
            ("ContextPlan", "allowed_actions"),
        ] {
            if let Some(fields) = method
                .pointer_mut(&format!("/response/$defs/{def}/required"))
                .and_then(Value::as_array_mut)
            {
                fields.push(json!(key));
            }
        }
    }
    set(
        method,
        "/response/$defs/Context/properties",
        "prompt_sha256",
        hash.clone(),
    );
    set(
        method,
        "/response/$defs/SourceInfo/properties",
        "sha256",
        hash.clone(),
    );
    let Some(source) = method.pointer_mut("/request/$defs/Source") else {
        return;
    };
    set(source, "", "unevaluatedProperties", json!(false));
    set(source, "/properties", "sha256", hash);
    constrain_sources(source);
}

fn constrain_sources(source: &mut serde_json::Value) {
    use serde_json::{Value, json};
    if let Some(branches) = source.get_mut("oneOf").and_then(Value::as_array_mut) {
        for branch in branches {
            match branch
                .pointer("/properties/kind/const")
                .and_then(Value::as_str)
            {
                Some("command") => {
                    if let Some(fields) = branch.get_mut("required").and_then(Value::as_array_mut) {
                        fields.push(json!("exit_code"));
                    }
                    set(branch, "/properties/exit_code", "minimum", json!(i32::MIN));
                    set(branch, "/properties/exit_code", "maximum", json!(i32::MAX));
                }
                Some("test") => set(
                    branch,
                    "",
                    "dependentRequired",
                    json!({
                        "start_line":["path","end_line"],"end_line":["path","start_line"]
                    }),
                ),
                _ => {}
            }
            let Some(props) = branch.get_mut("properties") else {
                continue;
            };
            if let Some(path) = props.get_mut("path") {
                *path = json!({"type":"string",
                    "pattern":r"^[^/:\\\x00-\x1f\x7f]+(/[^/:\\\x00-\x1f\x7f]+)*$",
                    "not":{"pattern":r"(^|/)\.{1,2}(/|$)"}});
            }
            for field in ["start_line", "end_line"] {
                if let Some(line) = props.get_mut(field) {
                    *line = json!({"type":"integer","minimum":1,"maximum":u32::MAX});
                }
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Confirmation {
    pub method: ConfirmMethod,
    pub ttl_ms: u64,
    #[schemars(regex(pattern = r"^[0-9a-f]{64}$"))]
    pub snapshot_sha256: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, Copy, PartialEq, Eq)]
pub enum ConfirmMethod {
    #[serde(rename = "tasks.start")]
    Start,
    #[serde(rename = "queue.enqueue")]
    Enqueue,
}
impl ConfirmMethod {
    fn name(self) -> &'static str {
        match self {
            Self::Start => "tasks.start",
            Self::Enqueue => "queue.enqueue",
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ConfirmPreview {
    #[serde(flatten)]
    pub preview: ContextPreview,
    pub confirm_method: ConfirmMethod,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConfirmStart {
    #[serde(flatten)]
    pub start: super::Start,
    #[schemars(regex(pattern = r"^[0-9a-f]{64}$"))]
    pub prompt_sha256: String,
    #[schemars(regex(pattern = r"^[0-9a-f]{64}$"))]
    pub snapshot_sha256: String,
}
impl ContextPlan {
    fn valid_intent(&self, intent: Option<ConfirmMethod>) -> bool {
        let Some(actions) = &self.plan.allowed_actions else {
            return false;
        };
        let only = self.context.warnings.iter().any(|w| w == "preview_only");
        let Some(method) = intent else {
            return only && actions.is_empty() && self.context.confirmation.is_none();
        };
        let rules = &self.context.rules;
        !only
            && actions == &[method.name()]
            && self
                .plan
                .preview_id
                .strip_prefix("context:confirm:")
                .is_some_and(|s| !s.is_empty())
            && self
                .context
                .confirmation
                .as_ref()
                .is_some_and(|c| c.ttl_ms == 300_000)
            && !rules.isolate_new_tasks
            && (self.plan.policy == "configured" || (!rules.enabled && rules.workflow.is_none()))
            && if self.context.target.target.base == "prepared" {
                rules.git.is_some() && rules.rules_revision.0 > 0
            } else {
                rules.git.is_none()
                    && (self.plan.policy == "configured" || rules.rules_revision.0 == 0)
            }
    }
}
impl ConfirmPreview {
    pub fn confirm(
        &self,
        plan: &ContextPlan,
        operation_id: super::OperationId,
    ) -> Result<ConfirmStart, Kind> {
        self.check(plan)?;
        let q = &self.preview;
        Ok(ConfirmStart {
            start: super::Start {
                project_id: q.project_id.clone(),
                operation_id,
                task_id: q.task_id.clone(),
                expected_revision: q.expected_revision,
                rules_revision: q.rules_revision,
                preview_id: plan.plan.preview_id.clone(),
            },
            prompt_sha256: text_hash(&plan.plan.prompt),
            snapshot_sha256: q.snapshot_hash(plan)?,
        })
    }
}
impl Method for ConfirmPreview {
    type Output = ContextPlan;
    const NAME: &'static str = "tasks.preview";
    const CAPABILITY: &'static str = "context.confirm";
    fn project(&self) -> Option<&ProjectId> {
        Some(&self.preview.project_id)
    }
    fn check(&self, r: &ContextPlan) -> Result<(), Kind> {
        if self.confirm_method != ConfirmMethod::Start {
            return Err(Kind::Unsupported);
        }
        self.preview.check_plan(r, Some(ConfirmMethod::Start))
    }
}
impl Method for ConfirmStart {
    type Output = super::Receipt;
    const NAME: &'static str = "tasks.start";
    const CAPABILITY: &'static str = "context.confirm";
    fn project(&self) -> Option<&ProjectId> {
        Some(&self.start.project_id)
    }
    fn check(&self, r: &super::Receipt) -> Result<(), Kind> {
        self.start.check(r)
    }
}

/// Explicit queue intent, negotiated independently of direct start.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct EnqueuePreview {
    #[serde(flatten)]
    pub preview: ContextPreview,
    pub confirm_method: ConfirmMethod,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConfirmEnqueue {
    #[serde(flatten)]
    pub enqueue: super::Start,
    #[schemars(regex(pattern = r"^[0-9a-f]{64}$"))]
    pub prompt_sha256: String,
    #[schemars(regex(pattern = r"^[0-9a-f]{64}$"))]
    pub snapshot_sha256: String,
}

impl EnqueuePreview {
    #[must_use]
    pub fn new(preview: ContextPreview) -> Self {
        Self {
            preview,
            confirm_method: ConfirmMethod::Enqueue,
        }
    }
    pub fn confirm(
        &self,
        plan: &ContextPlan,
        operation_id: super::OperationId,
    ) -> Result<ConfirmEnqueue, Kind> {
        self.check(plan)?;
        let q = &self.preview;
        Ok(ConfirmEnqueue {
            enqueue: super::Start {
                project_id: q.project_id.clone(),
                operation_id,
                task_id: q.task_id.clone(),
                expected_revision: q.expected_revision,
                rules_revision: q.rules_revision,
                preview_id: plan.plan.preview_id.clone(),
            },
            prompt_sha256: text_hash(&plan.plan.prompt),
            snapshot_sha256: q.snapshot_hash_for(plan, ConfirmEnqueue::NAME)?,
        })
    }
}
impl Method for EnqueuePreview {
    type Output = ContextPlan;
    const NAME: &'static str = "tasks.preview";
    const CAPABILITY: &'static str = "context.enqueue";
    fn project(&self) -> Option<&ProjectId> {
        Some(&self.preview.project_id)
    }
    fn check(&self, r: &ContextPlan) -> Result<(), Kind> {
        if self.confirm_method != ConfirmMethod::Enqueue {
            return Err(Kind::Unsupported);
        }
        self.preview.check_plan(r, Some(ConfirmMethod::Enqueue))
    }
}
impl Method for ConfirmEnqueue {
    type Output = super::Receipt;
    const NAME: &'static str = "queue.enqueue";
    const CAPABILITY: &'static str = "context.enqueue";
    fn project(&self) -> Option<&ProjectId> {
        Some(&self.enqueue.project_id)
    }
    fn check(&self, r: &super::Receipt) -> Result<(), Kind> {
        let q = &self.enqueue;
        q.project_id.check(&r.project_id)?;
        r.verify(&q.operation_id, Some(&q.task_id), None)?;
        if r.active.is_some() {
            return Err(Kind::StaleRun);
        }
        if q.expected_revision.0.checked_add(1) != Some(r.task.revision.0) {
            return Err(Kind::StaleRevision);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RuleProfile {
    pub name: String,
    pub text: String,
}
impl RuleProfile {
    pub fn binding(&self) -> Result<String, Kind> {
        Ok(format!(
            "-profile-{}",
            text_hash(
                &serde_json::to_string(&(self.name.as_str(), self.text.as_str()))
                    .map_err(|_| Kind::Unsupported)?
            )
        ))
    }

    pub fn prefix(&self) -> Result<String, Kind> {
        if self.name.trim() != self.name
            || self.name.is_empty()
            || self.name.len() > 64
            || self.name.chars().any(char::is_control)
            || self.text.trim().is_empty()
            || self.text.len() > 4096
            || self.text.contains('\0')
        {
            return Err(Kind::Unsupported);
        }
        Ok(format!(
            "Дополнение к правилам проекта «{}»\n{}\n\n",
            self.name, self.text
        ))
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ProfilePreview {
    #[serde(flatten)]
    pub preview: ContextPreview,
    pub confirm_method: ConfirmMethod,
    pub rule_profile: RuleProfile,
}
impl Method for ProfilePreview {
    type Output = ContextPlan;
    const NAME: &'static str = "tasks.preview";
    const CAPABILITY: &'static str = "context.profile";
    fn project(&self) -> Option<&ProjectId> {
        Some(&self.preview.project_id)
    }
    fn check(&self, r: &ContextPlan) -> Result<(), Kind> {
        self.preview.check_plan(r, Some(self.confirm_method))?;
        if self.preview.fixture_options()
            || !r.plan.preview_id.ends_with(&self.rule_profile.binding()?)
            || !r.plan.prompt.contains(&self.rule_profile.prefix()?)
        {
            return Err(Kind::StaleRules);
        }
        Ok(())
    }
}
impl ProfilePreview {
    pub fn confirm(
        &self,
        plan: &ContextPlan,
        id: super::OperationId,
    ) -> Result<ConfirmStart, Kind> {
        self.check(plan)?;
        ConfirmPreview {
            preview: self.preview.clone(),
            confirm_method: self.confirm_method,
        }
        .confirm(plan, id)
    }
    pub fn enqueue(
        &self,
        plan: &ContextPlan,
        id: super::OperationId,
    ) -> Result<ConfirmEnqueue, Kind> {
        self.check(plan)?;
        if self.confirm_method != ConfirmMethod::Enqueue {
            return Err(Kind::Unsupported);
        }
        EnqueuePreview::new(self.preview.clone()).confirm(plan, id)
    }
}

mod followup;
pub use followup::*;
