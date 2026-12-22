use hub_client::{Client, Error};
use hub_protocol::{
    AccessState, Bind, Kind, OperationGet, Queue, Resolve,
    context::{ConfirmMethod, ConfirmPreview, EnqueuePreview},
};
use serde_json::{Value, json};
use std::io;
use std::os::unix::fs::MetadataExt;

fn input() -> Result<Value, Error> {
    let mut line = String::new();
    io::stdin()
        .read_line(&mut line)
        .map_err(|_| Kind::Unavailable)?;
    Ok(serde_json::from_str(&line)?)
}

fn main() -> Result<(), Error> {
    let params = input()?;
    let bind: Bind = serde_json::from_value(params["bind"].clone())?;
    let root = bind.root.clone();
    let directory = std::fs::File::open(&root).map_err(|_| Kind::WrongProject)?;
    let identity = directory.metadata().map_err(|_| Kind::WrongProject)?;
    if params["device"] != identity.dev() || params["inode"] != identity.ino() {
        return Err(Kind::WrongProject.into());
    }
    let check = || -> Result<(), Error> {
        let current = std::fs::metadata(&root).map_err(|_| Kind::WrongProject)?;
        if (identity.dev(), identity.ino()) != (current.dev(), current.ino()) {
            return Err(Kind::WrongProject.into());
        }
        Ok(())
    };
    // Offline replay interleaves IPC frames with the independent consent line.
    let mut client = Client::new(io::BufReader::with_capacity(1, io::stdin()), io::stdout());
    let hello = client.hello_confirm()?;
    if hello.version != "1.3"
        || ![
            "context",
            "context.confirm",
            "context.snapshot",
            "context.enqueue",
            "tasks.write",
            "tasks.read",
        ]
        .iter()
        .all(|required| hello.capabilities.iter().any(|name| name == required))
    {
        return Err(Kind::Unsupported.into());
    }
    let grant = client.call(bind)?;
    if grant.state != AccessState::Granted
        || !["tasks.read", "tasks.write"]
            .iter()
            .all(|right| grant.actions.iter().any(|name| name == right))
    {
        return Err(Kind::AccessDenied.into());
    }
    let resolved = client.call(Resolve { root: root.clone() })?;
    if !resolved.confirmed
        || resolved.actual_root != root
        || Some(&resolved.project_id) != grant.project_id.as_ref()
        || params["repository"] != resolved.repository_id
    {
        return Err(Kind::WrongProject.into());
    }
    client.subscribe(resolved.project_id.clone())?;
    check()?;
    let operation_id: hub_protocol::OperationId =
        serde_json::from_value(params["operation"].clone())?;
    let task: String = serde_json::from_value(params["task"].clone())?;
    let revision: hub_protocol::Counter = serde_json::from_value(params["revision"].clone())?;
    let receipt = if params["recover"] == true {
        client.call(OperationGet {
            project_id: resolved.project_id.clone(),
            operation_id: operation_id.clone(),
        })?
    } else {
        let query = EnqueuePreview::new(serde_json::from_value(params["preview"].clone())?);
        if query.preview.task_id != task
            || query.preview.expected_revision.0 != revision.0
            || query.preview.project_id != resolved.project_id
            || query.preview.target.repository_id != resolved.repository_id
            || query.preview.sources.len() != 1
        {
            return Err(Kind::WrongProject.into());
        }
        let plan = client.call(query.clone())?;
        let direct = ConfirmPreview {
            preview: query.preview.clone(),
            confirm_method: ConfirmMethod::Start,
        };
        if direct.confirm(&plan, operation_id.clone()).is_ok() {
            return Err(Kind::StaleResult.into());
        }
        println!("{}", json!({"review":plan}));
        if input()? != true {
            return Ok(());
        }
        check()?;
        let command = query.confirm(&plan, operation_id.clone())?;
        match client.call(command) {
            Err(Error::Io(error)) if error.kind() == io::ErrorKind::UnexpectedEof => {
                println!("{}", json!({"lost":true}));
                return Ok(());
            }
            Err(error) => return Err(error),
            Ok(receipt) => receipt,
        }
    };
    if receipt.project_id != resolved.project_id
        || receipt.task.task_id != task
        || receipt.operation_id != operation_id
        || receipt.active.is_some()
        || revision.0.checked_add(1) != Some(receipt.task.revision.0)
    {
        return Err(Kind::StaleResult.into());
    }
    check()?;
    let rows = client.call(Queue {
        project_id: resolved.project_id,
    })?;
    let row = rows
        .queue
        .iter()
        .find(|row| row.task_id == task)
        .ok_or(Kind::StaleResult)?;
    println!("{}", json!({"receipt":receipt,"row":row}));
    Ok(())
}
