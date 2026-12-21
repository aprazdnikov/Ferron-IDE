use crate::{Binding, Failure, HubConnection, Selection, State, WindowSession, protocol::*};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

macro_rules! fixture {
    ($file:literal) => {
        include_str!(concat!(
            "../../../ferron/tests/fixtures/agent-hub/v1/",
            $file
        ))
    };
}

#[test]
fn bounded_frames_and_version() -> Result<(), Failure> {
    let mut welcome = reply(fixture!("hello.jsonl"), "1")?;
    welcome["extra"] = json!(true);
    let client = Client::hello(&welcome)?;
    assert!(!client.supports("tasks.create"));
    assert!(!client.supports("future"));
    for version in ["2.0", "1.1", "broken"] {
        welcome["version"] = json!(version);
        assert!(matches!(
            Client::hello(&welcome),
            Err(Failure::Incompatible)
        ));
    }
    assert_eq!(frame(b"{}"), Err(Failure::IncompleteFrame));
    assert_eq!(frame(&vec![0; MAX_FRAME + 2]), Err(Failure::TooLarge));
    assert_eq!(frame(b"[]\n"), Err(Failure::InvalidFrame));
    Ok(())
}

const ACCESS: &str = fixture!("access.jsonl");
const TASKS: &str = fixture!("tasks.jsonl");
const PROJECTS: &str = fixture!("projects.jsonl");
const EVENTS: &str = fixture!("events.jsonl");
const ROOT: &str = "/a/demo";

fn now() -> Result<DateTime<Utc>, Failure> {
    "2026-12-18T11:59:00Z"
        .parse()
        .map_err(|_| Failure::InvalidFrame)
}

fn messages(data: &str) -> impl Iterator<Item = Result<Value, Failure>> + '_ {
    data.split_inclusive('\n')
        .map(|line| frame(line.as_bytes()))
}

fn request(data: &str, id: &str) -> Result<Value, Failure> {
    for entry in messages(data) {
        let message = entry?;
        if message["id"] == id && message.get("method").is_some() {
            return Ok(message);
        }
    }
    Err(Failure::InvalidFrame)
}

fn reply(data: &str, id: &str) -> Result<Value, Failure> {
    for entry in messages(data) {
        let message = entry?;
        if message["id"] == id && message.get("method").is_none() {
            return response(&message, id);
        }
    }
    Err(Failure::InvalidFrame)
}

fn event(sequence: &str) -> Result<Value, Failure> {
    for entry in messages(EVENTS) {
        let message = entry?;
        if message["params"]["cursor"]["seq"] == sequence {
            return Ok(message);
        }
    }
    Err(Failure::InvalidFrame)
}

fn connected(writable: bool) -> Result<Client, Failure> {
    let mut welcome = reply(fixture!("hello.jsonl"), "1")?;
    let mut grant = reply(ACCESS, "9")?;
    let mut requested = request(ACCESS, "8")?["params"].clone();
    if writable {
        welcome["capabilities"] = json!(["tasks.read", "tasks.write", "interactions", "review"]);
        grant["actions"] = welcome["capabilities"].clone();
        requested["actions"] = grant["actions"].clone();
    }
    let mut client = Client::hello(&welcome)?;
    assert_eq!(
        client.access(
            ROOT,
            "access.request",
            &requested,
            &reply(ACCESS, "8")?,
            now()?
        ),
        Err(Failure::NotReady)
    );
    client.access(
        ROOT,
        "access.status",
        &request(ACCESS, "9")?["params"],
        &grant,
        now()?,
    )?;
    client.resolve(&reply(PROJECTS, "13")?)?;
    client.subscribe(&reply(EVENTS, "2")?)?;
    Ok(client)
}

#[test]
fn access_lifecycle() -> Result<(), Failure> {
    let mut client = Client::hello(&reply(fixture!("hello.jsonl"), "1")?)?;
    let project = reply(PROJECTS, "13")?;
    assert_eq!(
        client.access(
            ROOT,
            "access.request",
            &request(ACCESS, "3")?["params"],
            &reply(ACCESS, "3")?,
            now()?
        ),
        Err(Failure::Denied)
    );
    for (pending, decision) in [("4", "5"), ("6", "7")] {
        assert_eq!(
            client.access(
                ROOT,
                "access.request",
                &request(ACCESS, pending)?["params"],
                &reply(ACCESS, pending)?,
                now()?
            ),
            Err(Failure::NotReady)
        );
        assert_eq!(client.resolve(&project), Err(Failure::Denied));
        assert_eq!(
            client.access(
                ROOT,
                "access.status",
                &request(ACCESS, decision)?["params"],
                &reply(ACCESS, decision)?,
                now()?
            ),
            Err(Failure::Denied)
        );
        assert_eq!(client.resolve(&project), Err(Failure::Denied));
    }
    assert_eq!(
        client.access(
            ROOT,
            "access.request",
            &request(ACCESS, "8")?["params"],
            &reply(ACCESS, "8")?,
            now()?
        ),
        Err(Failure::NotReady)
    );
    assert_eq!(
        client.access(
            ROOT,
            "access.status",
            &request(ACCESS, "9")?["params"],
            &reply(ACCESS, "9")?,
            now()? + chrono::Duration::minutes(1)
        ),
        Err(Failure::Denied)
    );
    client.access(
        ROOT,
        "access.bind",
        &request(ACCESS, "10")?["params"],
        &reply(ACCESS, "10")?,
        now()?,
    )?;
    client.resolve(&project)?;
    client.subscribe(&reply(EVENTS, "2")?)?;
    assert_eq!(
        client.access(
            ROOT,
            "access.revoke",
            &request(ACCESS, "11")?["params"],
            &reply(ACCESS, "11")?,
            now()?
        ),
        Err(Failure::Denied)
    );
    assert!(client.snapshot().is_none());
    assert_eq!(client.resolve(&project), Err(Failure::Denied));
    assert_eq!(
        reply(ACCESS, "12"),
        Err(Failure::Protocol(ErrorKind::AccessDenied))
    );
    Ok(())
}

#[test]
fn same_name_different_projects() -> Result<(), Failure> {
    let mut first = connected(false)?;
    let other = reply(PROJECTS, "14")?;
    let mut second = Client::hello(&reply(fixture!("hello.jsonl"), "1")?)?;
    let mut grant = reply(ACCESS, "10")?;
    grant["project_id"] = other["project_id"].clone();
    grant["binding_id"] = json!("other-handle");
    second.access(
        "/b/demo",
        "access.bind",
        &json!({"root":"/b/demo","binding_id":"other-handle"}),
        &grant,
        now()?,
    )?;
    second.resolve(&other)?;
    assert_eq!(
        second.subscribe(&reply(EVENTS, "2")?),
        Err(Failure::Protocol(ErrorKind::WrongProject))
    );
    assert_eq!(
        reply(PROJECTS, "15"),
        Err(Failure::Protocol(ErrorKind::WrongProject))
    );
    let mut foreign = event("2")?;
    foreign["params"]["project_id"] = json!("p2");
    assert_eq!(
        first.changed(&foreign),
        Err(Failure::Protocol(ErrorKind::WrongProject))
    );
    assert!(first.snapshot().is_none());
    assert_eq!(first.subscribe(&reply(EVENTS, "2")?), Err(Failure::Denied));
    assert_eq!(first.resolve(&other), Err(Failure::Denied));
    Ok(())
}

#[test]
fn gaps_epochs_and_duplicates() -> Result<(), Failure> {
    let mut client = connected(true)?;
    let next = event("2")?;
    assert!(client.changed(&next)?);
    assert!(!client.changed(&next)?);
    assert_eq!(client.changed(&event("4")?), Err(Failure::Disconnected));
    assert!(client.snapshot().is_none());
    assert_eq!(client.changed(&next), Err(Failure::NotReady));
    client.subscribe(&reply(EVENTS, "2")?)?;
    let mut reboot = next.clone();
    reboot["params"]["cursor"]["epoch"] = json!("new-boot");
    assert_eq!(client.changed(&reboot), Err(Failure::Disconnected));
    assert!(client.snapshot().is_none());
    let mut overflow = reply(EVENTS, "2")?;
    overflow["cursor"]["seq"] = json!("18446744073709551616");
    assert_eq!(client.subscribe(&overflow), Err(Failure::InvalidFrame));
    Ok(())
}

#[test]
fn actions_require_known_status_and_capability() -> Result<(), Failure> {
    let mut client = connected(true)?;
    let mut snapshot = event("5")?["params"].clone();
    let mut read_only = connected(false)?;
    read_only.subscribe(&snapshot)?;
    assert!(!read_only.can_act("t", "tasks.rework"));
    snapshot["future"] = json!("ignored");
    client.subscribe(&snapshot)?;
    assert!(client.can_act("t", "tasks.rework"));
    assert!(!client.can_act("t", "tasks.start"));
    snapshot["tasks"][0]["status"] = json!("future");
    client.subscribe(&snapshot)?;
    assert!(!client.can_act("t", "tasks.rework"));
    Ok(())
}

#[test]
fn attempts_queue_and_truncated_diff() -> Result<(), Failure> {
    let mut client = connected(true)?;
    for (id, token) in [("18", "live1"), ("26", "live2")] {
        let active =
            Active::deserialize(&reply(TASKS, id)?["active"]).map_err(|_| Failure::InvalidFrame)?;
        assert_eq!(active.run, None);
        assert_eq!(active.run_token, token);
    }
    for sequence in ["2", "3", "4", "5", "6"] {
        assert!(client.changed(&event(sequence)?)?);
    }
    let snapshot = client.snapshot().ok_or(Failure::NotReady)?;
    assert_eq!(
        snapshot.tasks.first().map(|task| task.revision.as_str()),
        Some("6")
    );
    let [first, second] = snapshot.results.as_slice() else {
        return Err(Failure::InvalidFrame);
    };
    assert_eq!((first.run.get(), first.state.as_str()), (1, "completed"));
    assert_eq!(
        (second.run.get(), second.state.as_str(), second.rework_of),
        (2, "failed", Some(first.run))
    );
    assert_eq!(
        snapshot.queue.first().map(|item| item.state.as_str()),
        Some("paused")
    );
    assert!(!client.can_act("t", "queue.resume"));
    let saved = Saved::deserialize(reply(TASKS, "25")?).map_err(|_| Failure::InvalidFrame)?;
    assert_eq!(saved.attempt.run, first.run);
    assert!(!saved.diff.is_empty());
    assert!(saved.complete_diff().is_none());
    Ok(())
}

#[test]
fn decisions_require_live_request_and_original_deadline() -> Result<(), Failure> {
    let mut client = connected(true)?;
    for (sequence, id, method) in [
        ("2", "19", "questions.respond"),
        ("3", "22", "approvals.respond"),
    ] {
        client.changed(&event(sequence)?)?;
        let mut params = request(TASKS, id)?["params"].clone();
        assert!(client.can_respond(method, &params, now()?));
        assert!(!client.can_respond(method, &params, now()? + chrono::Duration::minutes(1)));
        params["run_token"] = json!("live2");
        assert!(!client.can_respond(method, &params, now()?));
    }
    for id in ["20", "23"] {
        assert_eq!(
            reply(TASKS, id),
            Err(Failure::Protocol(ErrorKind::AlreadyResolved))
        );
    }
    for id in ["21", "24"] {
        assert_eq!(reply(TASKS, id), Err(Failure::Protocol(ErrorKind::Expired)));
    }
    Ok(())
}

#[test]
fn stable_errors() -> Result<(), Failure> {
    use ErrorKind::*;
    let expected = [
        IncompatibleVersion,
        Unsupported,
        AccessDenied,
        WrongProject,
        StaleRevision,
        StaleRules,
        StaleRun,
        AlreadyResolved,
        Expired,
        OperationConflict,
        OutcomeUnknown,
        LimitExceeded,
        Busy,
        Unavailable,
        StaleResult,
    ];
    let errors = fixture!("errors.jsonl");
    assert_eq!(messages(errors).count(), expected.len());
    for (id, kind) in (27..).zip(expected) {
        assert_eq!(reply(errors, &id.to_string()), Err(Failure::Protocol(kind)));
    }
    let mut future = messages(errors).next().ok_or(Failure::InvalidFrame)??;
    future["error"]["data"]["kind"] = json!("future");
    assert_eq!(response(&future, "27"), Err(Failure::Protocol(Unknown)));
    Ok(())
}

#[derive(Default)]
struct Replay {
    clients: RefCell<std::collections::BTreeMap<u64, Client>>,
    calls: Cell<usize>,
    deny: bool,
}

impl Replay {
    fn exchange(&self, data: &str, method: &str, params: &Value) -> Result<Value, Failure> {
        let mut frames = messages(data);
        while let Some(entry) = frames.next() {
            let request = entry?;
            if request["method"] == method && request["params"] == *params {
                let mut answer = frames.next().ok_or(Failure::IncompleteFrame)??;
                if answer["id"] != request["id"] {
                    return Err(Failure::InvalidFrame);
                }
                self.calls.update(|count| count + 1);
                let id = format!("ferron-{}", self.calls.get());
                answer["id"] = json!(id);
                return response(&answer, &id);
            }
        }
        Err(Failure::Protocol(ErrorKind::Unsupported))
    }
}

impl HubConnection for Replay {
    type Request = Value;
    type Reply = Value;
    type Subscription = ();

    fn probe(&self, _: &Selection) -> Result<(), Failure> {
        Ok(())
    }

    fn hello(&self, _: &Selection, generation: u64) -> Result<(), Failure> {
        let welcome = self.exchange(
            fixture!("hello.jsonl"),
            "system.hello",
            &json!({"client":"ferron","min_version":VERSION,"max_version":VERSION}),
        )?;
        self.clients
            .borrow_mut()
            .insert(generation, Client::hello(&welcome)?);
        Ok(())
    }

    fn authorize(&self, selection: &Selection, generation: u64) -> Result<(), Failure> {
        let root = selection.canonical_root.to_str().ok_or(Failure::Denied)?;
        let mut slot = self.clients.borrow_mut();
        let client = slot.get_mut(&generation).ok_or(Failure::NotReady)?;
        let mut params = request(ACCESS, if self.deny { "4" } else { "8" })?["params"].clone();
        params["root"] = json!(root);
        let pending = self.exchange(ACCESS, "access.request", &params)?;
        match client.access(root, "access.request", &params, &pending, now()?) {
            Err(Failure::NotReady) => {}
            result => return result,
        }
        let status = self.exchange(
            ACCESS,
            "access.status",
            &json!({"request_id":pending["request_id"]}),
        )?;
        client.access(
            root,
            "access.status",
            &json!({"request_id":pending["request_id"]}),
            &status,
            now()?,
        )
    }

    fn resolve(&self, selection: &Selection, generation: u64) -> Result<String, Failure> {
        let result = self.exchange(
            PROJECTS,
            "projects.resolve",
            &json!({"root":selection.canonical_root}),
        )?;
        self.clients
            .borrow_mut()
            .get_mut(&generation)
            .ok_or(Failure::NotReady)?
            .resolve(&result)?;
        result["project_id"]
            .as_str()
            .map(str::to_owned)
            .ok_or(Failure::InvalidFrame)
    }

    fn subscribe(&self, binding: &Binding) -> Result<(), Failure> {
        let result = self.exchange(
            EVENTS,
            "events.subscribe",
            &json!({"project_id":binding.project}),
        )?;
        self.clients
            .borrow_mut()
            .get_mut(&binding.generation)
            .ok_or(Failure::NotReady)?
            .subscribe(&result)
    }

    fn request(&self, binding: &Binding, request: Value) -> Result<(), Failure> {
        let mut slot = self.clients.borrow_mut();
        let client = slot.get_mut(&binding.generation).ok_or(Failure::NotReady)?;
        let method = request["method"].as_str().ok_or(Failure::InvalidFrame)?;
        if request["params"]["project_id"] != binding.project {
            return Err(Failure::Denied);
        }
        client.check_request(method, &request["params"], now()?)?;
        client.project_reply(&request, self.exchange(TASKS, method, &request["params"]))?;
        Ok(())
    }

    fn disconnect(&self, generation: u64) {
        self.clients.borrow_mut().remove(&generation);
    }
}

#[test]
fn replay_through_window() -> Result<(), Failure> {
    let denied = Rc::new(Replay {
        deny: true,
        ..Replay::default()
    });
    let mut blocked = WindowSession::new(&denied, super::selection());
    assert_eq!(blocked.connect(super::enabled), Err(Failure::Denied));
    assert_eq!(denied.calls.get(), 3);
    let hub = Rc::new(Replay::default());
    let mut window = WindowSession::new(&hub, super::selection());
    window.connect(super::enabled)?;
    assert_eq!(hub.calls.get(), 5);
    assert_eq!(
        window.request(super::enabled, request(TASKS, "16")?),
        Err(Failure::Protocol(ErrorKind::Unsupported))
    );
    assert_eq!(hub.calls.get(), 5);
    assert_eq!(window.state(), State::Ready);
    window.disconnect();
    assert!(hub.clients.borrow().is_empty());
    Ok(())
}

#[test]
fn shared_replay_keeps_other_window_connected() -> Result<(), Failure> {
    let hub = Rc::new(Replay::default());
    let mut first = WindowSession::new(&hub, super::selection());
    let mut second = WindowSession::new(&hub, super::selection());
    first.connect(super::enabled)?;
    second.connect(super::enabled)?;
    first.disconnect();
    assert_eq!(
        second.request(super::enabled, request(TASKS, "16")?),
        Err(Failure::Protocol(ErrorKind::Unsupported))
    );
    assert_eq!(second.state(), State::Ready);
    Ok(())
}

#[test]
fn capability_matrix_matches_schema() -> Result<(), Failure> {
    let schema: Value =
        serde_json::from_str(fixture!("schemas.json")).map_err(|_| Failure::InvalidFrame)?;
    assert_eq!(schema["version"], VERSION);
    let methods = schema["methods"].as_object().ok_or(Failure::InvalidFrame)?;
    for (method, definition) in methods {
        let capability = definition["capability"]
            .as_str()
            .ok_or(Failure::InvalidFrame)?;
        let mut welcome = reply(fixture!("hello.jsonl"), "1")?;
        welcome["capabilities"] = json!([]);
        assert_eq!(
            Client::hello(&welcome)?.supports(method),
            capability.is_empty(),
            "{method}"
        );
        if capability.is_empty() {
            continue;
        }
        if let Some(alternatives) = definition["capability_any_of"].as_array() {
            for alternative in alternatives {
                welcome["capabilities"] = json!([alternative]);
                assert!(Client::hello(&welcome)?.supports(method), "{method}");
            }
        }
        welcome["capabilities"] = json!([capability]);
        assert!(Client::hello(&welcome)?.supports(method), "{method}");
        welcome["capabilities"] = json!(["future"]);
        assert!(!Client::hello(&welcome)?.supports(method), "{method}");
    }
    Ok(())
}

#[test]
fn write_requires_both_grant_and_current_revision() -> Result<(), Failure> {
    let mut welcome = reply(fixture!("hello.jsonl"), "1")?;
    welcome["capabilities"] = json!(["tasks.read", "review"]);
    let mut client = Client::hello(&welcome)?;
    client.access(
        ROOT,
        "access.bind",
        &request(ACCESS, "10")?["params"],
        &reply(ACCESS, "10")?,
        now()?,
    )?;
    client.resolve(&reply(PROJECTS, "13")?)?;
    let snapshot = event("5")?["params"].clone();
    client.subscribe(&snapshot)?;
    let mut params = request(TASKS, "26")?["params"].clone();
    assert_eq!(
        client.check_request("tasks.rework", &params, now()?),
        Err(Failure::Denied)
    );
    let mut client = connected(true)?;
    client.subscribe(&snapshot)?;
    client.check_request("tasks.rework", &params, now()?)?;
    params["expected_revision"] = json!("1");
    assert_eq!(
        client.check_request("tasks.rework", &params, now()?),
        Err(Failure::NotReady)
    );
    client.changed(&event("6")?)?;
    client.check_request("results.get", &request(TASKS, "25")?["params"], now()?)?;
    Ok(())
}

#[test]
fn stale_write_blocked() -> Result<(), Failure> {
    let mut client = connected(true)?;
    let snapshot = event("5")?["params"].clone();
    client.subscribe(&snapshot)?;
    let params = request(TASKS, "26")?["params"].clone();
    client.check_request("tasks.rework", &params, now()?)?;
    let mut gap = event("6")?;
    gap["params"]["cursor"]["seq"] = json!("7");
    assert_eq!(client.changed(&gap), Err(Failure::Disconnected));
    assert_eq!(
        client.check_request("tasks.rework", &params, now()?),
        Err(Failure::NotReady)
    );
    client.subscribe(&snapshot)?;
    client.check_request("tasks.rework", &params, now()?)
}

#[test]
fn old_duplicate_keeps_latest_snapshot() -> Result<(), Failure> {
    let mut client = connected(true)?;
    client.changed(&event("2")?)?;
    client.changed(&event("3")?)?;
    assert!(!client.changed(&event("2")?)?);
    assert!(client.can_respond(
        "approvals.respond",
        &request(TASKS, "22")?["params"],
        now()?
    ));
    assert!(client.changed(&event("4")?)?);
    Ok(())
}

#[test]
fn required_welcome_fields() -> Result<(), Failure> {
    let welcome = reply(fixture!("hello.jsonl"), "1")?;
    for field in ["version", "app_version", "capabilities", "limits"] {
        let mut incomplete = welcome.clone();
        incomplete
            .as_object_mut()
            .ok_or(Failure::InvalidFrame)?
            .remove(field);
        assert!(
            matches!(Client::hello(&incomplete), Err(Failure::InvalidFrame)),
            "{field}"
        );
    }
    for limit in ["frame_bytes", "prompt_bytes", "title_bytes"] {
        for invalid in [Value::Null, json!("1"), json!(-1), json!(4294967296u64)] {
            let mut malformed = welcome.clone();
            malformed["limits"][limit] = invalid;
            assert!(matches!(
                Client::hello(&malformed),
                Err(Failure::InvalidFrame)
            ));
        }
    }
    Ok(())
}

#[test]
fn required_error_fields() -> Result<(), Failure> {
    let mut message = messages(fixture!("errors.jsonl"))
        .next()
        .ok_or(Failure::InvalidFrame)??;
    message["error"]["extra"] = json!(true);
    assert_eq!(
        response(&message, "27"),
        Err(Failure::Protocol(ErrorKind::IncompatibleVersion))
    );
    for field in ["code", "message", "data"] {
        let mut incomplete = message.clone();
        incomplete["error"]
            .as_object_mut()
            .ok_or(Failure::InvalidFrame)?
            .remove(field);
        assert_eq!(
            response(&incomplete, "27"),
            Err(Failure::InvalidFrame),
            "{field}"
        );
    }
    Ok(())
}

#[test]
fn mismatched_receipts_invalidate_snapshot() -> Result<(), Failure> {
    for (id, field, kind) in [
        ("18", "project_id", ErrorKind::WrongProject),
        ("18", "operation_id", ErrorKind::OperationConflict),
        ("18", "task", ErrorKind::StaleRevision),
        ("18", "active", ErrorKind::StaleRun),
        ("19", "run_token", ErrorKind::StaleRun),
        ("25", "attempt", ErrorKind::StaleResult),
    ] {
        let mut client = connected(true)?;
        let call = request(TASKS, id)?;
        let mut result = reply(TASKS, id)?;
        client.project_reply(&call, Ok(result.clone()))?;
        match field {
            "task" | "active" => result[field]["task_id"] = json!("foreign"),
            "run_token" => result["active"]["run_token"] = json!("different"),
            "attempt" => result["attempt"]["run"] = json!(2),
            _ => result[field] = json!("other"),
        }
        assert_eq!(
            client.project_reply(&call, Ok(result)),
            Err(Failure::Protocol(kind))
        );
        assert!(client.snapshot().is_none());
    }
    Ok(())
}

#[test]
fn remote_errors_reset_project_or_snapshot() -> Result<(), Failure> {
    for id in ["29", "30", "31", "32", "33", "35", "37", "41"] {
        let mut client = connected(true)?;
        let error = reply(fixture!("errors.jsonl"), id);
        assert!(error.is_err());
        assert_eq!(
            client.project_reply(&request(TASKS, "18")?, error.clone()),
            error
        );
        assert!(client.snapshot().is_none());
        let resync = client.subscribe(&reply(EVENTS, "2")?);
        if matches!(id, "29" | "30" | "35") {
            assert_eq!(resync, Err(Failure::Denied));
        } else {
            resync?;
        }
    }
    Ok(())
}

#[test]
fn grant_cannot_expand_requested_actions() -> Result<(), Failure> {
    let mut welcome = reply(fixture!("hello.jsonl"), "1")?;
    welcome["capabilities"] = json!(["tasks.read", "tasks.write"]);
    let mut client = Client::hello(&welcome)?;
    let params = request(ACCESS, "8")?["params"].clone();
    assert_eq!(
        client.access(
            ROOT,
            "access.request",
            &params,
            &reply(ACCESS, "8")?,
            now()?
        ),
        Err(Failure::NotReady)
    );
    let mut grant = reply(ACCESS, "9")?;
    grant["actions"] = welcome["capabilities"].clone();
    assert_eq!(
        client.access(
            ROOT,
            "access.status",
            &request(ACCESS, "9")?["params"],
            &grant,
            now()?
        ),
        Err(Failure::Denied)
    );
    assert_eq!(
        client.resolve(&reply(PROJECTS, "13")?),
        Err(Failure::Denied)
    );
    Ok(())
}

#[test]
fn foreign_subscription_requires_new_grant_and_resolution() -> Result<(), Failure> {
    let mut client = connected(false)?;
    let snapshot = reply(EVENTS, "2")?;
    let mut foreign = snapshot.clone();
    foreign["project_id"] = json!("p2");
    assert_eq!(
        client.subscribe(&foreign),
        Err(Failure::Protocol(ErrorKind::WrongProject))
    );
    assert!(client.snapshot().is_none());
    assert_eq!(client.subscribe(&snapshot), Err(Failure::Denied));
    assert_eq!(
        client.resolve(&reply(PROJECTS, "13")?),
        Err(Failure::Denied)
    );
    client.access(
        ROOT,
        "access.bind",
        &request(ACCESS, "10")?["params"],
        &reply(ACCESS, "10")?,
        now()?,
    )?;
    assert_eq!(client.subscribe(&snapshot), Err(Failure::Denied));
    client.resolve(&reply(PROJECTS, "13")?)?;
    client.subscribe(&snapshot)
}

#[test]
fn incomplete_plan_and_saved_block_writes() -> Result<(), Failure> {
    let mut client = connected(true)?;
    let create = request(TASKS, "16")?;
    for (id, fields) in [
        (
            "17",
            &[
                "preview_id",
                "rules_revision",
                "prompt",
                "agent",
                "policy",
                "base",
            ][..],
        ),
        (
            "25",
            &["sha", "path", "time", "mode", "diff", "truncated"][..],
        ),
    ] {
        let call = request(TASKS, id)?;
        let mut snapshot = event("5")?["params"].clone();
        if id == "17" {
            snapshot["tasks"] = json!([reply(TASKS, "16")?["task"]]);
        }
        client.subscribe(&snapshot)?;
        client.check_request(
            call["method"].as_str().ok_or(Failure::InvalidFrame)?,
            &call["params"],
            now()?,
        )?;
        let mut result = reply(TASKS, id)?;
        result["extension"] = json!(true);
        client.project_reply(&call, Ok(result.clone()))?;
        for field in fields {
            let mut partial = result.clone();
            partial
                .as_object_mut()
                .ok_or(Failure::InvalidFrame)?
                .remove(*field);
            assert_eq!(
                client.project_reply(&call, Ok(partial)),
                Err(Failure::InvalidFrame),
                "{field}"
            );
            assert_eq!(
                client.check_request("tasks.create", &create["params"], now()?),
                Err(Failure::NotReady)
            );
            client.subscribe(&snapshot)?;
            client.check_request("tasks.create", &create["params"], now()?)?;
        }
    }
    Ok(())
}

#[test]
fn base_revoke_requires_matching_grant() -> Result<(), Failure> {
    let mut welcome = reply(fixture!("hello.jsonl"), "1")?;
    welcome["capabilities"] = json!([]);
    let mut client = Client::hello(&welcome)?;
    let params = &request(ACCESS, "11")?["params"];
    let check =
        |client: &Client, params: &Value| client.check_request("access.revoke", params, now()?);
    assert_eq!(check(&client, params), Err(Failure::Denied));
    client.access(
        ROOT,
        "access.bind",
        &request(ACCESS, "10")?["params"],
        &reply(ACCESS, "10")?,
        now()?,
    )?;
    assert_eq!(check(&client, params), Ok(()));
    for field in ["project_id", "binding_id"] {
        let mut changed = params.clone();
        changed[field] = json!("other");
        assert!(check(&client, &changed).is_err());
    }
    client.revoke();
    assert_eq!(check(&client, params), Err(Failure::Denied));
    Ok(())
}
