use crate::{discovery::Installation, memory::Directory};
use anyhow::{Context as _, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
use uuid::Uuid;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub struct Link {
    pub project_id: String,
    pub task_id: String,
    pub run: Option<u32>,
    pub run_token: Option<String>,
}

#[cfg(feature = "ferron")]
enum PermissionDisplay {
    Plan(Box<hub_protocol::g06::Execution>, String),
    Command(String, String),
}

#[derive(Default)]
struct State {
    #[cfg(feature = "ferron")]
    displays: std::collections::HashMap<String, PermissionDisplay>,
    permission: Option<(Value, String)>,
    stale_load: bool,
    owns_attempt: bool,
    initializing: Option<Value>,
    workspace_verified: bool,
    adapter_pid: Option<u32>,
    input_digest: Option<String>,
    opening: Option<Value>,
    session: Option<String>,
    link: Option<Link>,
    prompt: Option<(Value, Uuid)>,
}

#[derive(Clone)]
pub struct Bookmark {
    pub session: String,
    pub(super) link: Link,
    pub(super) operation: Option<Uuid>,
    directory: Directory,
    profile: Option<Directory>,
}
impl Bookmark {
    pub(super) fn mark_inactive(&mut self) {
        self.link.run_token = None;
        self.operation = None;
    }

    pub(super) fn matches(&self, task: &str, root: &std::path::Path) -> bool {
        self.link.task_id == task
            && self.directory.matches(root)
            && self.profile.as_ref().is_some_and(|profile| {
                super::connection::Endpoint::working_profile()
                    .is_some_and(|path| profile.matches(&path))
            })
    }
}
pub fn describe_execution(
    execution: &hub_protocol::g06::Execution,
    tr: impl Fn(&'static str) -> &'static str,
) -> String {
    let flag = |value| if value { tr("Yes") } else { tr("No") };
    format!(
        "{} · {} · {} · {} · {} · {} · {} · {} · {} · {} · {} · {}\n{} · {} · {} · {} · {} · {} · {} · {}\n{} · {}",
        tr("Agent"),
        execution.agent,
        tr("CLI"),
        execution.cli,
        tr("Model"),
        execution.model.as_deref().unwrap_or_else(|| tr("Unknown")),
        tr("Mode"),
        execution
            .effective
            .as_ref()
            .map(|value| value.mode.as_str())
            .or(execution.mode.as_deref())
            .unwrap_or("—"),
        tr("Effort"),
        execution.effort.as_deref().unwrap_or("—"),
        tr("Policy"),
        execution.policy,
        tr("Approval"),
        execution
            .effective
            .as_ref()
            .map_or(execution.approval.as_str(), |value| value.approval.as_str()),
        tr("Network"),
        flag(execution.network),
        tr("Checkout"),
        execution.workspace,
        tr("Source writable"),
        flag(execution.source_writable),
        tr("Checks"),
        if execution.checks.is_empty() {
            "—".to_owned()
        } else {
            execution.checks.join("\n")
        }
    )
}

pub(super) struct NativeChat {
    pub pid: u32,
    pub profile: String,
    pub cli: String,
    pub options: Option<hub_protocol::TaskOptions>,
}

impl NativeChat {
    fn accepts(&self, metadata: &Value, input: Option<&str>) -> bool {
        let plan = &metadata["execution"];
        let expected = self.options.as_ref();
        input.is_some_and(|digest| metadata["input_sha256"] == digest)
            && metadata["prompt"].as_str().is_some_and(|prompt| {
                !prompt.trim().is_empty()
                    && metadata["prompt_sha256"] == hub_protocol::context::text_hash(prompt)
            })
            && hub_protocol::effective::matches_plan(metadata)
            && plan["agent"] == "claude"
            && plan["cli"] == self.cli
            && plan["workspace"] == "workspace"
            && plan["checks"].as_array().is_some_and(Vec::is_empty)
            && plan["policy"] == "configured"
            && plan["approval"] == "provider"
            && plan["network"] == true
            && plan["source_writable"] == true
            && plan["mode"] == plan["effective"]["mode"]
            && plan["effort"] == plan["effective"]["effort"]
            && expected.is_none_or(|options| {
                options
                    .mode
                    .as_ref()
                    .is_none_or(|mode| plan["mode"] == *mode)
                    && options
                        .model
                        .as_ref()
                        .is_none_or(|model| plan["model"] == *model)
                    && options
                        .effort
                        .as_ref()
                        .is_none_or(|effort| plan["effort"] == *effort)
            })
    }
}

pub struct Chat {
    pub(super) native: Option<NativeChat>,
    #[cfg(feature = "ferron")]
    pub language: settings::UiLanguage,
    pub(super) resume: Option<Bookmark>,
    pub(super) store: Option<super::journal::Store>,
    pub(super) profile: Option<Directory>,
    pub(super) continuation: bool,
    pub installation: Installation,
    pub root: PathBuf,
    directory: Directory,
    binding: String,
    project: String,
    task: String,
    first_prompt: String,
    pub(super) opinion: bool,
    pub(super) requires_effective: bool,
    pub(super) workspace: String,
    valid: Arc<AtomicBool>,
    state: Mutex<State>,
    pub(super) grant: Mutex<Option<Box<super::collaboration::Session>>>,
}

impl Chat {
    pub fn new(
        installation: Installation,
        root: PathBuf,
        binding: String,
        project: String,
        task: String,
        first_prompt: String,
        valid: Arc<AtomicBool>,
    ) -> Result<Self> {
        ensure!(
            !binding.is_empty() && !project.is_empty() && !task.is_empty(),
            "Missing chat binding"
        );
        Ok(Self {
            native: None,
            installation,
            directory: Directory::capture(&root)?,
            root,
            binding,
            project,
            task,
            first_prompt,
            opinion: false,
            requires_effective: false,
            workspace: "workspace".into(),
            #[cfg(feature = "ferron")]
            language: settings::UiLanguage::English,
            resume: None,
            store: None,
            profile: None,
            continuation: false,
            valid,
            state: Mutex::default(),
            grant: Mutex::default(),
        })
    }

    pub fn bind_adapter(&self, pid: u32) -> Result<()> {
        if self.native.is_some() {
            let mut state = self.state()?;
            ensure!(
                pid > 0 && state.adapter_pid.is_none(),
                "Unexpected ACP adapter"
            );
            state.adapter_pid = Some(pid);
        }
        Ok(())
    }

    pub fn revoke(&self) {
        self.valid.store(false, Ordering::Release);
        drop(
            self.grant
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take(),
        );
    }

    pub fn check(&self) -> Result<()> {
        ensure!(
            self.valid.load(Ordering::Acquire) && self.directory.matches(&self.root),
            "Chat access expired"
        );
        #[cfg(not(target_os = "linux"))]
        if let Some(native) = &self.native
            && self.profile.is_some()
        {
            ensure!(
                hub_client::local::expected_profile(&hub_client::local::data_dir()?)?
                    == native.profile,
                "Hub profile changed"
            );
        }
        if let Some(profile) = &self.profile {
            ensure!(
                super::connection::Endpoint::working_profile()
                    .is_some_and(|path| profile.matches(&path)),
                "Chat profile changed"
            );
        }
        Ok(())
    }

    fn state(&self) -> Result<std::sync::MutexGuard<'_, State>> {
        self.state
            .lock()
            .map_err(|_| anyhow::anyhow!("Chat unavailable"))
    }

    pub fn bookmark(&self) -> Result<Option<Bookmark>> {
        let state = self.state()?;
        if !state.owns_attempt {
            return Ok(None);
        }
        Ok(state
            .session
            .clone()
            .zip(state.link.clone())
            .map(|(session, link)| Bookmark {
                session,
                operation: link.run_token.as_ref().and_then(|_| {
                    state
                        .prompt
                        .as_ref()
                        .map(|(_, operation)| *operation)
                        .or_else(|| {
                            self.resume
                                .as_ref()
                                .filter(|saved| saved.link == link)
                                .and_then(|saved| saved.operation)
                        })
                }),
                link,
                directory: self.directory.clone(),
                profile: self.profile.clone(),
            }))
    }
    pub fn pending(&self) -> Result<Option<Uuid>> {
        Ok(self
            .state()?
            .prompt
            .as_ref()
            .map(|(_, operation)| *operation))
    }

    pub fn current(&self) -> Result<Option<(String, Link)>> {
        self.check()?;
        let state = self.state()?;
        Ok(state.session.clone().zip(state.link.clone()))
    }

    pub fn outgoing(&self, line: &str) -> Result<String> {
        self.check()?;
        let mut frame: Value = serde_json::from_str(line)?;
        let mut state = self.state()?;
        match frame.get("method").and_then(Value::as_str) {
            Some("initialize") => {
                state.workspace_verified = false;
                state.initializing = Some(request_id(&frame)?);
                frame["params"]["clientCapabilities"] = json!({});
            }
            Some(method @ ("session/new" | "session/load")) => {
                ensure!(
                    state.opening.is_none() && state.session.is_none(),
                    "Chat already open"
                );
                let params = &frame["params"];
                ensure!(
                    params["cwd"].as_str() == self.root.to_str(),
                    "Wrong chat root"
                );
                let session = if method == "session/load" {
                    Some(session_id(params)?.to_owned())
                } else {
                    None
                };
                ensure!(
                    self.native.is_none() || state.workspace_verified,
                    "Workspace ACP unavailable"
                );
                state.opening = Some(request_id(&frame)?);
                state.session = session.clone();
                // Rebuild the allowlisted request after ACP defaults have been applied.
                frame["params"] = json!({"cwd":self.root, "mcpServers":[], "_meta":{"hub":{"binding_id":self.binding, "task_id":self.task}}});
                if let Some(native) = &self.native {
                    frame["params"]["_meta"]["hub"]["owner_pid"] = json!(native.pid);
                    frame["params"]["_meta"]["hub"]["profile"] = json!(native.profile);
                }
                if let Some(saved) = &self.resume {
                    ensure!(
                        session.as_ref() == Some(&saved.session),
                        "Wrong resumed session"
                    );
                    if let Some(run) = saved.link.run {
                        frame["params"]["_meta"]["hub"]["run"] = json!(run);
                    }
                    if let Some(token) = &saved.link.run_token {
                        frame["params"]["_meta"]["hub"]["run_token"] = json!(token);
                        if let Some(operation) = saved.operation {
                            frame["params"]["_meta"]["hub"]["operation_id"] = json!(operation);
                        }
                    }
                }
                if let Some(session) = session {
                    frame["params"]["sessionId"] = session.into();
                }
            }
            Some(method @ ("session/prompt" | "session/cancel")) => {
                let session = session_id(&frame["params"])?;
                ensure!(
                    state.session.as_deref() == Some(session) && state.opening.is_none(),
                    "Wrong chat session"
                );
                let link = state.link.as_ref().context("Unconfirmed task")?;
                if method == "session/prompt" {
                    ensure!(state.prompt.is_none(), "Prompt awaiting confirmation");
                    let blocks = frame["params"]["prompt"]
                        .as_array()
                        .context("Expected text")?;
                    let [block] = blocks.as_slice() else {
                        bail!("Expected a single text message")
                    };
                    let text = block["text"].as_str().context("Expected text")?;
                    ensure!(
                        block["type"] == "text"
                            && !text.trim().is_empty()
                            && link.run_token.is_none()
                            && (self.continuation
                                || link.run.is_some()
                                || text == self.first_prompt),
                        "Task prompt changed"
                    );
                    let operation = Uuid::new_v4();
                    state.prompt = Some((request_id(&frame)?, operation));
                    state.input_digest = Some(hub_protocol::context::text_hash(text));
                    frame["params"] = json!({"sessionId":session,"prompt":[{"type":"text","text":text}],"_meta":{"hub":{"operation_id":operation}}});
                } else {
                    ensure!(
                        link.run_token.is_some() || state.prompt.is_some(),
                        "No linked run"
                    );
                    frame["params"] = json!({"sessionId":session});
                }
            }
            None if frame.get("id").is_some()
                && (frame.get("result").is_some() || frame.get("error").is_some()) =>
            {
                let Some((id, _)) = &state.permission else {
                    return Ok(String::new());
                };
                if Some(id) != frame.get("id") {
                    return Ok(String::new());
                }
                let outcome = &frame["result"]["outcome"];
                ensure!(
                    outcome["outcome"] == "cancelled"
                        || (outcome["outcome"] == "selected"
                            && matches!(
                                outcome["optionId"].as_str(),
                                Some("allow_once" | "reject_once")
                            )),
                    "Invalid permission decision"
                );
                if self.native.is_some()
                    && outcome["outcome"] == "selected"
                    && outcome["optionId"] == "allow_once"
                    && state
                        .link
                        .as_ref()
                        .is_some_and(|link| link.run_token.is_none())
                {
                    let operation = state.prompt.as_ref().context("Missing operation")?.1;
                    let session = state.session.as_deref().context("Missing session")?;
                    let store = self.store.as_ref().context("No recovery journal")?;
                    store
                        .chat_store(session)
                        .context("Unverified session")?
                        .save_chat(
                            &self.task,
                            &operation.to_string(),
                            state.link.as_ref().and_then(|link| link.run),
                        )?;
                }
                state.permission = None;
            }
            _ => bail!("Unsupported Hub chat method"),
        }
        Ok(serde_json::to_string(&frame)?)
    }

    pub fn can_cancel(&self) -> bool {
        self.valid.load(Ordering::Acquire)
            && self.state().is_ok_and(|state| {
                state.prompt.is_some()
                    || state
                        .link
                        .as_ref()
                        .is_some_and(|link| link.run_token.is_some())
            })
    }

    fn label(&self, original: &'static str) -> &'static str {
        #[cfg(feature = "ferron")]
        {
            self.language.translate(original)
        }
        #[cfg(not(feature = "ferron"))]
        {
            original
        }
    }

    pub fn stale_load(&self) -> bool {
        self.state().is_ok_and(|state| state.stale_load)
    }

    #[cfg(feature = "ferron")]
    pub fn permission_text(
        &self,
        tool: &str,
        language: settings::UiLanguage,
    ) -> Option<(Option<String>, String)> {
        let state = self.state().ok()?;
        if !self.valid.load(Ordering::Acquire) {
            return None;
        }
        match state.displays.get(tool)? {
            PermissionDisplay::Plan(execution, prompt) => {
                let policy = describe_execution(execution, |text| language.translate(text));
                Some((
                    Some(format!(
                        "{} · {}",
                        language.translate("Agent"),
                        execution.agent
                    )),
                    format!("{policy}\n{prompt}"),
                ))
            }
            PermissionDisplay::Command(cwd, command) => Some((
                None,
                format!(
                    "{} · {cwd}\n{} · {command}",
                    language.translate("Working directory"),
                    language.translate("Command")
                ),
            )),
        }
    }

    #[cfg(feature = "ferron")]
    pub fn localized_permission_content(
        &self,
        tool: &str,
        original: &str,
        language: settings::UiLanguage,
    ) -> Option<String> {
        // A subsequent tool update may replace the permission description with provider output.
        let (_, description) = self.permission_text(tool, self.language)?;
        let suffix = original.strip_prefix(&description)?;
        let (_, mut translated) = self.permission_text(tool, language)?;
        translated.push_str(suffix);
        Some(translated)
    }

    pub fn presented(&self, line: &str) -> Result<String> {
        self.incoming(line)?;
        let mut frame: Value = serde_json::from_str(line)?;
        // Hub uses -32000 for all RPC refusals. ACP reserves it for authentication.
        if self.stale_load() {
            let message = self.label("The agent or attempt changed. Open the task and request a new ACP chat without loading history.");
            frame["error"] = json!({"code":-32602,"message":message,"data":{"kind":"stale_run"}});
        }
        if frame["method"] == "session/request_permission"
            && frame["params"]["_meta"]["hub"]["kind"] == "plan"
        {
            let metadata = &frame["params"]["_meta"]["hub"];
            ensure!(
                !self.requires_effective || hub_protocol::effective::matches_plan(metadata),
                "Invalid execution policy"
            );
            let execution: hub_protocol::g06::Execution =
                serde_json::from_value(metadata["execution"].clone())?;
            ensure!(
                (if self.opinion {
                    execution.workspace == "temporary"
                        && !execution.source_writable
                        && execution.checks.is_empty()
                } else {
                    execution.workspace == self.workspace
                        && execution.source_writable == (self.workspace != "isolated")
                }) && execution.policy == "configured"
                    && execution.approval == "provider"
                    && execution.network
                    && std::path::Path::new(&execution.cli).is_absolute(),
                "Invalid execution"
            );
            let description = format!(
                "{}\n{}",
                describe_execution(&execution, |original| self.label(original)),
                metadata["prompt"].as_str().context("Missing prompt")?
            );
            #[cfg(feature = "ferron")]
            {
                let id = frame["params"]["toolCall"]["toolCallId"]
                    .as_str()
                    .context("Missing tool ID")?;
                self.state()?.displays.insert(
                    id.to_owned(),
                    PermissionDisplay::Plan(
                        Box::new(execution),
                        metadata["prompt"]
                            .as_str()
                            .context("Missing prompt")?
                            .to_owned(),
                    ),
                );
            }
            let tool = &mut frame["params"]["toolCall"];
            tool["content"] =
                json!([{"type":"content","content":{"type":"text","text":description}}]);
            tool["title"] = json!(description);
        }
        if frame["method"] == "session/request_permission"
            && frame["params"]["_meta"]["hub"]["kind"] == "tool"
        {
            let metadata = &frame["params"]["_meta"]["hub"];
            let command = metadata["command"]
                .as_str()
                .filter(|value| !value.trim().is_empty())
                .context("Missing command")?;
            let cwd = metadata["cwd"]
                .as_str()
                .filter(|value| std::path::Path::new(value).is_absolute())
                .context("Missing working directory")?;
            let description = format!(
                "{} · {cwd}\n{} · {command}",
                self.label("Working directory"),
                self.label("Command")
            );
            #[cfg(feature = "ferron")]
            {
                let id = frame["params"]["toolCall"]["toolCallId"]
                    .as_str()
                    .context("Missing tool ID")?;
                self.state()?.displays.insert(
                    id.to_owned(),
                    PermissionDisplay::Command(cwd.to_owned(), command.to_owned()),
                );
            }
            frame["params"]["toolCall"]["content"] =
                json!([{"type":"content","content":{"type":"text","text":description}}]);
        }
        Ok(serde_json::to_string(&frame)?)
    }

    pub fn incoming(&self, line: &str) -> Result<()> {
        self.check()?;
        let frame: Value = serde_json::from_str(line)?;
        let mut state = self.state()?;
        let response = frame.get("method").is_none() && frame.get("id").is_some();
        if response && state.initializing.as_ref() == frame.get("id") {
            state.initializing = None;
            if frame.get("error").is_none() {
                ensure!(
                    (frame["result"]["_meta"]["hub"]["effective"] == true)
                        == self.requires_effective,
                    "Execution policy changed"
                );
            }
            if self.native.is_some() {
                let hub = &frame["result"]["_meta"]["hub"];
                ensure!(
                    frame.get("error").is_none()
                        && state.adapter_pid.is_some_and(|pid| hub["pid"] == pid)
                        && hub["workspace"] == true
                        && hub["history"] == true
                        && hub["effective"] == true,
                    "Workspace ACP unavailable"
                );
                state.workspace_verified = true;
            }
            if self
                .resume
                .as_ref()
                .is_some_and(|saved| saved.link.run.is_some() && saved.link.run_token.is_none())
            {
                ensure!(
                    frame["result"]["_meta"]["hub"]["history"] == true,
                    "Chat history unavailable"
                );
            }
        }
        let opening = response && state.opening.as_ref() == frame.get("id");
        let prompted = response && state.prompt.as_ref().map(|(id, _)| id) == frame.get("id");
        let payload = match frame["method"].as_str() {
            Some("session/update" | "session/request_permission") => &frame["params"],
            Some(_) => bail!("Unsupported Hub chat event"),
            None if frame.get("error").is_some() => {
                state.stale_load = opening
                    && self.resume.is_some()
                    && frame["error"]["code"] == -32000
                    && frame["error"]["data"]["kind"] == "stale_run";
                if opening || prompted {
                    self.revoke();
                }
                return Ok(());
            }
            None if opening || prompted => &frame["result"],
            None => return Ok(()),
        };
        let session = if prompted {
            state.session.clone().context("No linked session")?
        } else {
            session_id(payload)?.to_owned()
        };
        ensure!(
            state
                .session
                .as_deref()
                .map_or(opening, |known| known == session),
            "Wrong session"
        );
        if opening && let Some(native) = &self.native {
            let owner = &payload["_meta"]["hub"];
            if let Some(operation) = self.resume.as_ref().and_then(|saved| saved.operation) {
                ensure!(
                    owner["operation_id"] == operation.to_string(),
                    "ACP operation changed"
                );
            }
            ensure!(
                owner["owner_pid"] == native.pid && owner["profile"] == native.profile,
                "ACP owner changed"
            );
        }
        let link: Link = serde_json::from_value(payload["_meta"]["hub"].clone())?;
        ensure!(
            link.project_id == self.project && link.task_id == self.task,
            "Wrong task"
        );
        ensure!(
            link.run != Some(0)
                && (link.run.is_some() || link.run_token.is_none())
                && link.run_token.as_deref() != Some(""),
            "Invalid run"
        );
        if state.opening.is_some()
            && let Some(saved) = &self.resume
        {
            ensure!(
                saved.link.run == link.run
                    && (saved.link.run_token == link.run_token || link.run_token.is_none()),
                "Resume changed"
            );
        }
        let permission = frame["method"] == "session/request_permission";
        let metadata = &payload["_meta"]["hub"];
        if let Some(current) = &state.link {
            if current.run_token.is_some() {
                ensure!(
                    current == &link
                        || (!permission && current.run == link.run && link.run_token.is_none()),
                    "Run changed"
                );
            } else if current != &link {
                ensure!(
                    state.prompt.is_some()
                        && link.run == current.run.unwrap_or_default().checked_add(1)
                        && link.run.is_some(),
                    "Unexpected run"
                );
            }
        }
        if permission {
            ensure!(
                state.opening.is_none() && state.permission.is_none(),
                "Unexpected permission"
            );
            let tool = payload["toolCall"]["toolCallId"]
                .as_str()
                .filter(|id| !id.is_empty())
                .context("Missing tool ID")?;
            match metadata["kind"].as_str() {
                Some("tool") => ensure!(
                    link.run_token.is_some()
                        && metadata["request_id"] == tool
                        && metadata["deadline"]
                            .as_str()
                            .is_some_and(|deadline| !deadline.is_empty()),
                    "Wrong tool request"
                ),
                Some("plan") => ensure!(
                    state.prompt.is_some()
                        && link.run_token.is_none()
                        && metadata["prompt"]
                            .as_str()
                            .is_some_and(|text| !text.is_empty())
                        && metadata["execution"].is_object()
                        && self.native.as_ref().is_none_or(
                            |native| native.accepts(metadata, state.input_digest.as_deref())
                        )
                        && (!self.requires_effective
                            || hub_protocol::effective::matches_plan(metadata)),
                    "Missing launch plan"
                ),
                _ => bail!("Unknown permission type"),
            }
            let options = payload["options"]
                .as_array()
                .context("Missing permission options")?;
            ensure!(
                options.len() == 2
                    && ["allow_once", "reject_once"].iter().all(|kind| options
                        .iter()
                        .any(|option| option["kind"] == *kind && option["optionId"] == *kind)),
                "Unexpected permission options"
            );
            state.permission = Some((request_id(&frame)?, tool.to_owned()));
        }
        let update = &payload["update"];
        if prompted
            || (update["sessionUpdate"] == "tool_call_update"
                && update["status"] == "completed"
                && state
                    .permission
                    .as_ref()
                    .is_some_and(|(_, tool)| update["toolCallId"] == *tool))
        {
            state.permission = None;
        }
        if opening {
            state.session = Some(session);
            state.opening = None;
        }
        // session/new can report the task's previous CLI run before the first ACP turn.
        if opening {
            state.owns_attempt = self.resume.is_some() || link.run.is_none();
        } else if state.prompt.is_some()
            && state
                .link
                .as_ref()
                .is_some_and(|previous| previous.run != link.run)
        {
            state.owns_attempt = true;
        }
        if state.owns_attempt
            && let Some(store) = &self.store
            && state.link.as_ref().map(|old| old.run) != Some(link.run)
        {
            self.check()?;
            store.save_chat(
                &self.task,
                state.session.as_deref().context("No linked session")?,
                link.run,
            )?;
        }
        state.link = Some(link);
        if prompted {
            state.prompt = None;
            state.input_digest = None;
        }
        Ok(())
    }
}

fn request_id(frame: &Value) -> Result<Value> {
    frame
        .get("id")
        .filter(|id| id.is_string() || id.is_number())
        .cloned()
        .context("Missing request ID")
}

fn session_id(payload: &Value) -> Result<&str> {
    payload["sessionId"]
        .as_str()
        .filter(|id| !id.is_empty())
        .context("Missing session ID")
}

#[cfg(test)]
mod tests {
    use super::*;
    fn chat() -> Result<(tempfile::TempDir, Chat)> {
        let directory = tempfile::tempdir()?;
        let root = directory.path().canonicalize()?;
        let chat = Chat::new(
            crate::discovery::discover(
                Some(&std::env::current_exe()?),
                std::slice::from_ref(&root),
            )?,
            root,
            "private-test-binding".into(),
            "p1".into(),
            "7".into(),
            "fix".into(),
            Arc::new(AtomicBool::new(true)),
        )?;
        Ok((directory, chat))
    }

    #[test]
    fn native_permission_pins_explicit_options_input_and_full_prompt() {
        let mut native = NativeChat {
            pid: 91,
            profile: "local.profile.test".into(),
            cli: "/opt/claude".into(),
            options: Some(hub_protocol::TaskOptions {
                mode: Some("default".into()),
                model: Some("one".into()),
                effort: Some("high".into()),
            }),
        };
        let input = hub_protocol::context::text_hash("request");
        let plan = json!({"input_sha256":input,"prompt":"rules\nrequest","prompt_sha256":hub_protocol::context::text_hash("rules\nrequest"),
            "execution":{"agent":"claude","cli":native.cli,"mode":"default","model":"one","effort":"high","workspace":"workspace","network":true,"source_writable":true,"checks":[],"policy":"configured","approval":"provider","effective":{"mode":"default","approval":"default","effort":"high","network":true,"source_writable":true}}});
        assert!(native.accepts(&plan, Some(&input)));
        assert!(!native.accepts(&plan, Some("changed")));
        for (key, value) in [
            ("mode", json!("plan")),
            ("model", json!("two")),
            ("effort", json!("low")),
            ("cli", json!("/other")),
            ("checks", json!(["test"])),
            ("workspace", json!("shared")),
        ] {
            let mut changed = plan.clone();
            changed["execution"][key] = value.clone();
            if key == "mode" {
                changed["execution"]["effective"]["approval"] = value.clone();
            }
            if matches!(key, "mode" | "effort") {
                changed["execution"]["effective"][key] = value;
            }
            assert!(!native.accepts(&changed, Some(&input)), "{key}");
        }
        native.options = None;
        let mut changed = plan;
        changed["execution"]["model"] = json!("two");
        assert!(native.accepts(&changed, Some(&input)));
        changed["prompt"] = json!("different");
        assert!(!native.accepts(&changed, Some(&input)));
    }

    #[test]
    fn native_chat_binds_verified_owner_on_new_and_load() -> Result<()> {
        for method in ["session/new", "session/load"] {
            for missing in ["workspace", "history", "effective", "pid", "none"] {
                let (_directory, mut chat) = chat()?;
                chat.native = Some(NativeChat {
                    pid: 91,
                    profile: format!("local.profile.{}", "a".repeat(64)),
                    cli: "/opt/claude".into(),
                    options: None,
                });
                chat.requires_effective = true;
                chat.bind_adapter(34)?;
                let params = json!({"cwd":chat.root,"sessionId":"s","_meta":{"hub":{"owner_pid":22,"profile":"substituted"}}});
                let request = json!({"method":method,"id":2,"params":params}).to_string();
                assert!(chat.outgoing(&request).is_err());
                chat.outgoing(r#"{"method":"initialize","params":{},"id":1}"#)?;
                let response = json!({"id":1,"result":{"_meta":{"hub":{"pid":if missing=="pid" {35} else {34},"workspace":missing!="workspace","history":missing!="history","effective":missing!="effective"}}}});
                let result = chat.incoming(&response.to_string());
                if missing != "none" {
                    assert!(result.is_err());
                    assert!(chat.outgoing(&request).is_err());
                    continue;
                }
                result?;
                let sent: Value = serde_json::from_str(&chat.outgoing(&request)?)?;
                let meta = &sent["params"]["_meta"]["hub"];
                assert_eq!(meta["owner_pid"], 91);
                assert_eq!(meta["profile"], format!("local.profile.{}", "a".repeat(64)));
                chat.revoke();
                assert!(chat.incoming("{}").is_err());
            }
        }
        Ok(())
    }

    #[test]
    fn native_resume_only_loads_original_operation_from_the_verified_owner() -> Result<()> {
        for field in ["owner_pid", "profile", "operation_id", "none"] {
            let (_directory, mut chat) = chat()?;
            let profile = format!("local.profile.{}", "a".repeat(64));
            chat.native = Some(NativeChat {
                pid: 91,
                profile: profile.clone(),
                cli: "/opt/claude".into(),
                options: None,
            });
            chat.requires_effective = true;
            chat.bind_adapter(34)?;
            let operation = Uuid::new_v4();
            let mut saved = chat.restored("s".into(), Some(1), Some("one".into()));
            saved.operation = Some(operation);
            chat.resume = Some(saved);
            chat.outgoing(r#"{"method":"initialize","params":{},"id":1}"#)?;
            chat.incoming(r#"{"id":1,"result":{"_meta":{"hub":{"pid":34,"workspace":true,"history":true,"effective":true}}}}"#)?;
            let frame = chat.outgoing(
                &json!({"method":"session/load","id":2,"params":{"cwd":chat.root,"sessionId":"s"}})
                    .to_string(),
            )?;
            let sent: Value = serde_json::from_str(&frame)?;
            assert_eq!(sent["method"], "session/load");
            assert_eq!(
                sent["params"]["_meta"]["hub"]["operation_id"],
                operation.to_string()
            );
            let mut metadata = json!({"project_id":"p1","task_id":"7","run":1,"run_token":"one","owner_pid":91,"profile":profile,"operation_id":operation});
            if field != "none" {
                metadata[field] = json!(Uuid::new_v4());
            }
            let result = chat.incoming(
                &json!({"id":2,"result":{"sessionId":"s","_meta":{"hub":metadata}}}).to_string(),
            );
            assert_eq!(result.is_ok(), field == "none", "{field}");
            assert!(chat.pending()?.is_none());
        }
        Ok(())
    }

    #[test]
    fn replaced_profile_denies_resume_and_frames() -> Result<()> {
        let (_directory, mut chat) = chat()?;
        let other = tempfile::tempdir()?;
        chat.profile = Some(Directory::capture(&other.path().canonicalize()?)?);
        let saved = chat.restored("s".into(), Some(1), None);
        assert!(!saved.matches("7", &chat.root));
        assert!(chat.outgoing(r#"{"method":"initialize","id":1}"#).is_err());
        assert!(chat.incoming(r#"{"id":1,"result":{}}"#).is_err());
        Ok(())
    }

    #[test]
    fn hello_and_acp_must_agree_on_effective_policy() -> Result<()> {
        for required in [true, false] {
            for advertised in [true, false] {
                let (_directory, mut chat) = chat()?;
                chat.requires_effective = required;
                chat.outgoing(&json!({"id":1,"method":"initialize","params":{}}).to_string())?;
                let result = chat.incoming(
                    &json!({"id":1,"result":{"_meta":{"hub":{"effective":advertised}}}})
                        .to_string(),
                );
                assert_eq!(result.is_ok(), required == advertised);
            }
        }
        Ok(())
    }

    #[test]
    fn displayed_execution_preserves_provider_approval_and_rejects_conflicts() -> Result<()> {
        for (agent, mode, approval) in [
            ("pi", "high", "default"),
            ("pi", "high", "yolo"),
            ("hermes", "dont_ask", "dont_ask"),
            ("hermes", "yolo", "yolo"),
            ("claude", "acceptEdits", "acceptEdits"),
            ("qwen", "auto-edit", "auto-edit"),
            ("opencode", "build", "provider"),
            ("codex", "read-only/on-request", "on-request"),
            ("codex", "workspace-write/on-request", "on-request"),
            ("codex", "workspace-write/never", "never"),
        ] {
            let mut plan = json!({"execution":{"agent":agent,"cli":"fixture","workspace":"workspace","network":true,"checks":[],"mode":mode,"policy":"configured","approval":"provider","source_writable":true,"effective":{"network":true,"mode":mode,"approval":approval,"effort":null,"source_writable":true}}});
            assert!(hub_protocol::effective::matches_plan(&plan));
            let execution = serde_json::from_value(plan["execution"].clone())?;
            let shown = describe_execution(&execution, |label| label);
            assert!(shown.contains(&format!("Mode · {mode}")));
            assert!(shown.contains(&format!("Approval · {approval}")));
            for field in ["approval", "mode", "effort", "source_writable", "network"] {
                let mut changed = plan.clone();
                changed["execution"]["effective"][field] = json!("unknown");
                assert!(!hub_protocol::effective::matches_plan(&changed));
            }
            plan["execution"]["network"] = json!(false);
            assert!(!hub_protocol::effective::matches_plan(&plan));
        }
        Ok(())
    }

    fn open(chat: &Chat, method: &str) -> Result<()> {
        let request = json!({"method":method,"id":2,"params":{"cwd":chat.root,"sessionId":"s","mcpServers":[{"name":"foreign"}],"additionalDirectories":["/other"]}});
        let mut wrong = request.clone();
        wrong["params"]["cwd"] = json!(chat.root.join("other"));
        assert!(chat.outgoing(&wrong.to_string()).is_err());
        let sent: Value = serde_json::from_str(&chat.outgoing(&request.to_string())?)?;
        assert_eq!(sent["params"]["mcpServers"], json!([]));
        assert!(sent["params"].get("additionalDirectories").is_none());
        assert_eq!(
            sent["params"]["_meta"]["hub"]["binding_id"],
            "private-test-binding"
        );
        assert_eq!(
            sent["params"]["sessionId"].as_str(),
            (method == "session/load").then_some("s")
        );
        Ok(())
    }

    #[test]
    fn loaded_plan_contains_execution_and_can_cancel_before_a_run() -> Result<()> {
        for run in [None, Some(1)] {
            let (_directory, chat) = chat()?;
            open(&chat, "session/load")?;
            let metadata =
                json!({"hub":{"project_id":"p1","task_id":"7","run":run,"run_token":null}});
            chat.incoming(
                &json!({"id":2,"result":{"sessionId":"s","_meta":metadata}}).to_string(),
            )?;
            assert!(!chat.can_cancel());
            chat.outgoing(&json!({"id":3,"method":"session/prompt","params":{"sessionId":"s","prompt":[{"type":"text","text":"fix"}]}}).to_string())?;
            let mut plan: Value = serde_json::from_str(
                include_str!("../../../../ferron/tests/fixtures/agent-hub/g06/acp.jsonl")
                    .lines()
                    .find(|line| line.contains("session/request_permission"))
                    .context("plan fixture")?,
            )?;
            plan["params"]["sessionId"] = "s".into();
            plan["params"]["_meta"]["hub"]["run"] = json!(run);
            plan["params"]["_meta"]["hub"]["prompt"] = "fix".into();
            let cli = if cfg!(windows) {
                plan["params"]["_meta"]["hub"]["execution"]["cli"] = json!("C:/usr/bin/codex.exe");
                "C:/usr/bin/codex.exe"
            } else {
                "/usr/bin/codex"
            };
            let rendered: Value = serde_json::from_str(&chat.presented(&plan.to_string())?)?;
            #[cfg(feature = "ferron")]
            {
                let tool = rendered["params"]["toolCall"]["toolCallId"]
                    .as_str()
                    .context("tool")?;
                for language in [
                    settings::UiLanguage::English,
                    settings::UiLanguage::Russian,
                    settings::UiLanguage::English,
                ] {
                    let (_, display) =
                        chat.permission_text(tool, language).context("permission")?;
                    assert!(
                        display.contains(language.translate("Approval"))
                            && display.ends_with("\nfix")
                    );
                }
                assert!(
                    chat.permission_text("another", settings::UiLanguage::English)
                        .is_none()
                );
            }
            let title = rendered["params"]["toolCall"]["title"]
                .as_str()
                .context("missing title")?;
            for expected in ["fix", cli, "provider", "Network · Yes"] {
                assert!(title.contains(expected));
            }
            assert!(chat.can_cancel());
            chat.outgoing(
                &json!({"method":"session/cancel","params":{"sessionId":"s"}}).to_string(),
            )?;
        }
        Ok(())
    }

    #[test]
    fn completed_reload_drops_operation_before_next_load() -> Result<()> {
        let (_directory, first) = chat()?;
        open(&first, "session/new")?;
        let active = json!({"hub":{"project_id":"p1","task_id":"7","run":1,"run_token":"one"}});
        first.incoming(&json!({"id":2,"result":{"sessionId":"s","_meta":{"hub":{"project_id":"p1","task_id":"7","run":null,"run_token":null}}}}).to_string())?;
        first.outgoing(&json!({"id":3,"method":"session/prompt","params":{"sessionId":"s","prompt":[{"type":"text","text":"fix"}]}}).to_string())?;
        first.incoming(&json!({"method":"session/update","params":{"sessionId":"s","_meta":active,"update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"start"}}}}).to_string())?;
        let saved = first.bookmark()?.context("active bookmark")?;
        let operation = first.pending()?.context("operation")?;
        assert_eq!(saved.operation, Some(operation));
        let (_directory, mut resumed) = chat()?;
        resumed.resume = Some(saved);
        let load = |chat: &Chat| -> Result<Value> {
            let frame =
                json!({"method":"session/load","id":2,"params":{"cwd":chat.root,"sessionId":"s"}});
            Ok(serde_json::from_str(&chat.outgoing(&frame.to_string())?)?)
        };
        let request = load(&resumed)?;
        let metadata = &request["params"]["_meta"]["hub"];
        assert_eq!(metadata["run_token"], "one");
        assert_eq!(metadata["run"], 1);
        assert_eq!(metadata["operation_id"], operation.to_string());
        resumed.incoming(&json!({"id":2,"result":{"sessionId":"s","_meta":active}}).to_string())?;
        assert_eq!(
            resumed.bookmark()?.context("active")?.operation,
            Some(operation)
        );
        let history = json!({"hub":{"project_id":"p1","task_id":"7","run":1,"run_token":null}});
        resumed.incoming(&json!({"method":"session/update","params":{"sessionId":"s","_meta":history,"update":{"sessionUpdate":"agent_thought_chunk","content":{"type":"text","text":"end_turn"}}}}).to_string())?;
        let (_directory, mut reopened) = chat()?;
        reopened.resume = resumed.bookmark()?;
        assert!(
            reopened
                .resume
                .as_ref()
                .context("history")?
                .operation
                .is_none()
        );
        let next = load(&reopened)?;
        let metadata = &next["params"]["_meta"]["hub"];
        assert!(metadata.get("run_token").is_none() && metadata.get("operation_id").is_none());
        reopened
            .incoming(&json!({"id":2,"result":{"sessionId":"s","_meta":history}}).to_string())?;
        for kind in ["user_message_chunk", "agent_message_chunk"] {
            let frame = json!({"method":"session/update","params":{"sessionId":"s","_meta":history,"update":{"sessionUpdate":kind,"content":{"type":"text","text":"fixture"}}}});
            reopened.incoming(&frame.to_string())?;
            assert!(reopened.pending()?.is_none());
        }
        reopened.outgoing(&json!({"id":3,"method":"session/prompt","params":{"sessionId":"s","prompt":[{"type":"text","text":"next"}]}}).to_string())?;
        assert_ne!(reopened.pending()?.context("new operation")?, operation);
        Ok(())
    }

    #[test]
    fn loaded_run_can_cancel_without_prompt() -> Result<()> {
        let (_directory, chat) = chat()?;
        open(&chat, "session/load")?;
        let metadata = json!({"hub":{"project_id":"p1","task_id":"7","run":1,"run_token":"one"}});
        chat.incoming(&json!({"id":2,"result":{"sessionId":"s","_meta":metadata}}).to_string())?;
        let cancel = json!({"method":"session/cancel","params":{"sessionId":"s"}});
        assert!(chat.outgoing(&cancel.to_string()).is_ok());
        assert!(chat.pending()?.is_none());
        let update = json!({"method":"session/update","params":{"sessionId":"s","_meta":metadata}})
            .to_string();
        chat.incoming(&update)?;
        for (old, new) in [("p1", "p2"), ("one", "two"), ("7", "8")] {
            assert!(chat.incoming(&update.replace(old, new)).is_err());
        }
        assert!(chat.can_cancel());
        let terminal = json!({"method":"session/update","params":{"sessionId":"s","_meta":{"hub":{"project_id":"p1","task_id":"7","run":1,"run_token":null}},"update":{"sessionUpdate":"agent_thought_chunk","content":{"type":"text","text":"end_turn"}}}});
        chat.incoming(&terminal.to_string())?;
        assert!(!chat.can_cancel());
        chat.revoke();
        assert!(chat.outgoing(&cancel.to_string()).is_err());
        Ok(())
    }

    #[test]
    fn stale_load_is_not_an_authentication_request() -> Result<()> {
        for kind in ["stale_run", "access_denied"] {
            let (_directory, mut chat) = chat()?;
            chat.resume = Some(chat.restored("s".into(), Some(1), None));
            open(&chat, "session/load")?;
            let reply = json!({"id":2,"error":{"code":-32000,"message":kind,"data":{"kind":kind}}});
            let shown: Value = serde_json::from_str(&chat.presented(&reply.to_string())?)?;
            assert_eq!(chat.stale_load(), kind == "stale_run");
            if kind == "stale_run" {
                assert_eq!(shown["error"]["code"], -32602);
                assert!(
                    shown["error"]["message"]
                        .as_str()
                        .is_some_and(|message| message.contains("ACP"))
                );
            } else {
                assert_eq!(shown, reply);
            }
            assert!(chat.check().is_err());
            assert!(chat.pending()?.is_none());
        }
        Ok(())
    }

    #[test]
    fn empty_chat_does_not_claim_a_previous_run() -> Result<()> {
        for run in [None, Some(1)] {
            let (_directory, chat) = chat()?;
            open(&chat, "session/new")?;
            let metadata =
                json!({"hub":{"project_id":"p1","task_id":"7","run":run,"run_token":null}});
            chat.incoming(
                &json!({"id":2,"result":{"sessionId":"s","_meta":metadata}}).to_string(),
            )?;
            assert_eq!(chat.bookmark()?.is_some(), run.is_none());
            assert!(chat.pending()?.is_none());
        }
        Ok(())
    }

    #[test]
    fn new_chat_requires_exact_prompt_and_one_operation() -> Result<()> {
        let (_directory, chat) = chat()?;
        open(&chat, "session/new")?;
        let metadata = json!({"hub":{"project_id":"p1","task_id":"7","run":null,"run_token":null}});
        chat.incoming(&json!({"id":2,"result":{"sessionId":"s","_meta":metadata}}).to_string())?;
        let prompt=json!({"id":3,"method":"session/prompt","params":{"sessionId":"s","prompt":[{"type":"text","text":"fix"}]}}).to_string();
        assert!(chat.outgoing(&prompt.replace("fix", "other")).is_err());
        let wire: Value = serde_json::from_str(&chat.outgoing(&prompt)?)?;
        let operation = chat.pending()?.context("operation")?;
        assert_eq!(
            wire["params"]["_meta"]["hub"]["operation_id"],
            operation.to_string()
        );
        assert!(chat.outgoing(&prompt).is_err());
        assert_eq!(chat.pending()?, Some(operation));
        Ok(())
    }

    #[test]
    fn panel_completion_retires_permission_and_history_cannot_cancel() -> Result<()> {
        let (_directory, chat) = chat()?;
        open(&chat, "session/load")?;
        let meta = json!({"hub":{"project_id":"p1","task_id":"7","run":1,"run_token":"one","kind":"tool","request_id":"r","deadline":"2026-12-26T10:00:00.123456Z"}});
        chat.incoming(&json!({"id":2,"result":{"sessionId":"s","_meta":meta}}).to_string())?;
        let permission=json!({"id":9,"method":"session/request_permission","params":{"sessionId":"s","_meta":meta,"toolCall":{"toolCallId":"r"},"options":[{"optionId":"allow_once","kind":"allow_once"},{"optionId":"reject_once","kind":"reject_once"}]}}).to_string();
        for (from, to) in [("one", "two"), ("p1", "p2"), ("7", "8")] {
            assert!(chat.incoming(&permission.replace(from, to)).is_err());
        }
        let mut request: Value = serde_json::from_str(&permission)?;
        let command = format!("echo {}\nend", "текст ".repeat(600));
        request["params"]["_meta"]["hub"]["command"] = json!(command);
        let cwd = if cfg!(windows) {
            "C:/tmp/корень проекта"
        } else {
            "/tmp/корень проекта"
        };
        request["params"]["_meta"]["hub"]["cwd"] = json!(cwd);
        let shown: Value = serde_json::from_str(&chat.presented(&request.to_string())?)?;
        assert_eq!(
            shown["params"]["toolCall"]["content"][0]["content"]["text"],
            format!("Working directory · {cwd}\nCommand · {command}")
        );
        let completed = json!({"method":"session/update","params":{"sessionId":"s","_meta":meta,"update":{"sessionUpdate":"tool_call_update","toolCallId":"r","status":"completed"}}});
        chat.incoming(&completed.to_string())?;
        #[cfg(feature = "ferron")]
        {
            let original = shown["params"]["toolCall"]["content"][0]["content"]["text"]
                .as_str()
                .context("Description")?;
            for language in [settings::UiLanguage::Russian, settings::UiLanguage::English] {
                let translated = chat
                    .localized_permission_content("r", &format!("{original}\nOUTPUT"), language)
                    .context("Completed permission")?;
                assert_eq!(
                    translated,
                    format!(
                        "{} · {cwd}\n{} · {command}\nOUTPUT",
                        language.translate("Working directory"),
                        language.translate("Command")
                    )
                );
                assert!(
                    chat.localized_permission_content("r", "provider output", language)
                        .is_none()
                );
            }
        }

        assert!(chat.outgoing(&json!({"id":9,"result":{"outcome":{"outcome":"selected","optionId":"allow_once"}}}).to_string())?.is_empty());
        let mut next: Value = serde_json::from_str(&permission)?;
        next["id"] = 10.into();
        next["params"]["toolCall"]["toolCallId"] = "r2".into();
        next["params"]["_meta"]["hub"]["request_id"] = "r2".into();
        let next = next.to_string();
        chat.incoming(&next)?;
        assert!(
            chat.outgoing(
                &json!({"id":9,"result":{"outcome":{"outcome":"cancelled"}}}).to_string()
            )?
            .is_empty()
        );
        assert!(!chat.outgoing(&json!({"id":10,"result":{"outcome":{"outcome":"selected","optionId":"reject_once"}}}).to_string())?.is_empty());
        let historic = completed.to_string().replace("\"one\"", "null");
        chat.incoming(&historic)?;
        assert!(
            chat.outgoing(
                &json!({"method":"session/cancel","params":{"sessionId":"s"}}).to_string()
            )
            .is_err()
        );
        Ok(())
    }
}

#[cfg(feature = "ferron")]
#[derive(Clone, gpui::Action)]
#[action(namespace=agent_hub,no_json,no_register)]
pub struct OpenChat {
    pub chat: Arc<Chat>,
    pub resume: Option<String>,
}
#[cfg(feature = "ferron")]
impl PartialEq for OpenChat {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.chat, &other.chat) && self.resume == other.resume
    }
}
impl Chat {
    pub fn resume_session(&self) -> Option<String> {
        self.resume.as_ref().map(|saved| saved.session.clone())
    }

    pub(super) fn restored(
        &self,
        session: String,
        run: Option<u32>,
        run_token: Option<String>,
    ) -> Bookmark {
        Bookmark {
            session,
            link: Link {
                project_id: self.project.clone(),
                task_id: self.task.clone(),
                run,
                run_token,
            },
            operation: None,
            directory: self.directory.clone(),
            profile: self.profile.clone(),
        }
    }

    pub fn task_id(&self) -> &str {
        &self.task
    }
    pub fn instructions(&self) -> &str {
        &self.first_prompt
    }
}

#[cfg(feature = "ferron")]
#[derive(Clone, PartialEq, gpui::Action)]
#[action(namespace=agent_hub,no_json,no_register)]
pub struct ShowTask(pub OpenChat);
