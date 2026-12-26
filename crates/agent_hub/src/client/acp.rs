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

#[derive(Default)]
struct State {
    opening: Option<Value>,
    session: Option<String>,
    link: Option<Link>,
    prompt: Option<(Value, Uuid)>,
}

pub struct Chat {
    pub installation: Installation,
    pub root: PathBuf,
    directory: Directory,
    binding: String,
    project: String,
    task: String,
    first_prompt: String,
    valid: Arc<AtomicBool>,
    state: Mutex<State>,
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
            installation,
            directory: Directory::capture(&root)?,
            root,
            binding,
            project,
            task,
            first_prompt,
            valid,
            state: Mutex::default(),
        })
    }

    pub fn revoke(&self) {
        self.valid.store(false, Ordering::Release);
    }

    pub fn check(&self) -> Result<()> {
        ensure!(
            self.valid.load(Ordering::Acquire) && self.directory.matches(&self.root),
            "Chat access expired"
        );
        Ok(())
    }

    fn state(&self) -> Result<std::sync::MutexGuard<'_, State>> {
        self.state
            .lock()
            .map_err(|_| anyhow::anyhow!("Chat unavailable"))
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
                state.opening = Some(request_id(&frame)?);
                state.session = session.clone();
                // Rebuild the allowlisted request after ACP defaults have been applied.
                frame["params"] = json!({"cwd":self.root, "mcpServers":[], "_meta":{"hub":{"binding_id":self.binding, "task_id":self.task}}});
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
                            && (link.run.is_some() || text == self.first_prompt),
                        "Task prompt changed"
                    );
                    let operation = Uuid::new_v4();
                    state.prompt = Some((request_id(&frame)?, operation));
                    frame["params"] = json!({"sessionId":session,"prompt":[{"type":"text","text":text}],"_meta":{"hub":{"operation_id":operation}}});
                } else {
                    ensure!(
                        link.run.is_some() || state.prompt.is_some(),
                        "No linked run"
                    );
                    frame["params"] = json!({"sessionId":session});
                }
            }
            None if frame.get("id").is_some()
                && (frame.get("result").is_some() || frame.get("error").is_some()) => {}
            _ => bail!("Unsupported Hub chat method"),
        }
        Ok(serde_json::to_string(&frame)?)
    }

    pub fn incoming(&self, line: &str) -> Result<()> {
        self.check()?;
        let frame: Value = serde_json::from_str(line)?;
        let mut state = self.state()?;
        let response = frame.get("method").is_none() && frame.get("id").is_some();
        let opening = response && state.opening.as_ref() == frame.get("id");
        let prompted = response && state.prompt.as_ref().map(|(id, _)| id) == frame.get("id");
        let payload = match frame["method"].as_str() {
            Some("session/update") => &frame["params"],
            Some("session/request_permission") => {
                ensure!(
                    Some(session_id(&frame["params"])?) == state.session.as_deref(),
                    "Wrong permission session"
                );
                return Ok(());
            }
            Some(_) => bail!("Unsupported Hub chat event"),
            None if frame.get("error").is_some() => {
                if opening || prompted {
                    self.revoke();
                }
                return Ok(());
            }
            None if opening || prompted => &frame["result"],
            None => return Ok(()),
        };
        let session = if prompted {
            state.session.as_deref().context("No linked session")?
        } else {
            session_id(payload)?
        };
        ensure!(
            state
                .session
                .as_deref()
                .map_or(opening, |known| known == session),
            "Wrong session"
        );
        let link: Link = serde_json::from_value(payload["_meta"]["hub"].clone())?;
        ensure!(
            link.project_id == self.project && link.task_id == self.task,
            "Wrong task"
        );
        ensure!(
            link.run != Some(0)
                && link.run.is_some() == link.run_token.is_some()
                && link.run_token.as_deref() != Some(""),
            "Invalid run"
        );
        if let Some(current) = &state.link
            && current.run.is_some()
        {
            ensure!(current == &link, "Run changed");
        }
        if opening {
            state.session = Some(session.to_owned());
            state.opening = None;
        }
        state.link = Some(link);
        if prompted {
            state.prompt = None;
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

    fn open(chat: &Chat, method: &str) -> Result<()> {
        let request = json!({"method":method,"id":2,"params":{"cwd":chat.root,"sessionId":"s","mcpServers":[{"name":"foreign"}],"additionalDirectories":["/other"]}});
        let wrong = request
            .to_string()
            .replace(chat.root.to_str().context("root")?, "/other");
        assert!(chat.outgoing(&wrong).is_err());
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
        chat.revoke();
        assert!(chat.outgoing(&cancel.to_string()).is_err());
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
}
