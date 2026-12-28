//! IPC 1.9 context.effective. The approval policy is independent of thinking level.
use serde::{Deserialize, Serialize};
use serde_json::Value;
#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Effective {
    pub mode: String,
    pub approval: String,
    pub network: bool,
    pub source_writable: bool,
    pub effort: Option<String>,
}

impl Effective {
    #[must_use]
    pub fn valid(&self, agent: &str) -> bool {
        let mode = self.mode.as_str();
        let approval = self.approval.as_str();
        let same = approval == mode;
        let policy = match agent {
            "claude" => {
                same && matches!(mode, "default" | "acceptEdits" | "plan" | "bypassPermissions")
            }
            "qwen" => same && matches!(mode, "plan" | "default" | "auto-edit" | "auto" | "yolo"),
            "hermes" => same && matches!(mode, "default" | "accept_edits" | "dont_ask" | "yolo"),
            "opencode" => approval == "provider" && matches!(mode, "default" | "build" | "plan"),
            "pi" => {
                matches!(approval, "default" | "yolo")
                    && matches!(
                        mode,
                        "off" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max"
                    )
            }
            "codex" => mode.split_once('/').is_some_and(|(sandbox, ask)| {
                matches!(sandbox, "read-only" | "workspace-write" | "danger-full-access")
                    && matches!(ask, "untrusted" | "on-request" | "never")
                    && approval == ask
            }),
            _ => false,
        };
        policy
            && self.effort.as_deref().is_none_or(|e| match e {
                "low" | "medium" | "high" | "xhigh" | "max" => agent != "pi",
                "none" => !matches!(agent, "pi" | "claude"),
                "minimal" | "ultra" => matches!(agent, "codex" | "opencode" | "hermes"),
                _ => false,
            })
    }
}

/// Validate the raw reply before optional fields or unknown extensions are discarded.
#[must_use]
pub fn matches_plan(plan: &Value) -> bool {
    let context = &plan["context"];
    let (access, agent, writable) = if context.is_object() {
        (&context["access"], &plan["agent"], context.pointer("/target/mode").map(|m| m == "shared"))
    } else {
        let e = &plan["execution"];
        (e, &e["agent"], e["source_writable"].as_bool())
    };
    let raw = &access["effective"];
    let Ok(value) = serde_json::from_value::<Effective>(raw.clone()) else { return false };
    raw.get("effort").is_some()
        && agent.as_str().is_some_and(|a| value.valid(a))
        && access["network"] == value.network
        && writable == Some(value.source_writable)
        && access.get("mode").is_none_or(|m| {
            m == &value.mode || (m.is_null() && agent == "opencode" && value.mode == "default")
        })
        && access.get("effort").is_none_or(|e| e == &raw["effort"])
}

#[test]
fn strict_effective_policies() {
    use serde_json::json;
    for (agent, mode, approval) in [
        ("pi", "max", "default"),
        ("pi", "max", "yolo"),
        ("codex", "read-only/on-request", "on-request"),
        ("hermes", "dont_ask", "dont_ask"),
        ("hermes", "yolo", "yolo"),
        ("claude", "plan", "plan"),
        ("qwen", "auto-edit", "auto-edit"),
        ("opencode", "build", "provider"),
    ] {
        let mut plan = json!({"agent":agent,"context":{"target":{"mode":"shared"},"access":{"network":true,"effective":{"mode":mode,"approval":approval,"network":true,"source_writable":true,"effort":null}}}});
        assert!(matches_plan(&plan));
        let e = &mut plan["context"]["access"]["effective"];
        e["network"] = json!(false);
        assert!(!matches_plan(&plan));
        plan["context"]["access"]["effective"]["network"] = json!(true);
        plan["context"]["access"]["effective"]["approval"] = json!("unknown");
        assert!(!matches_plan(&plan));
    }
}
