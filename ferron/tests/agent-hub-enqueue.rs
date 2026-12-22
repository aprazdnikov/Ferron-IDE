use hub_client::{Client, Error};
use hub_protocol::{
    AccessState, Bind, Kind, OperationGet, Resolve,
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
    let mut client = Client::new(io::BufReader::new(io::stdin()), io::stdout());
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
    let operation_id = serde_json::from_value(params["operation"].clone())?;
    if params["recover"] == true {
        let receipt = client.call(OperationGet {
            project_id: resolved.project_id,
            operation_id,
        })?;
        println!("{}", json!({"receipt":receipt}));
        return Ok(());
    }
    let query = EnqueuePreview::new(serde_json::from_value(params["preview"].clone())?);
    if query.preview.project_id != resolved.project_id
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
    let command = query.confirm(&plan, operation_id)?;
    match client.call(command) {
        Err(Error::Io(error)) if error.kind() == io::ErrorKind::UnexpectedEof => {
            println!("{}", json!({"lost":true}));
            Ok(())
        }
        Err(error) => Err(error),
        Ok(_) => Err(Kind::StaleResult.into()),
    }
}
