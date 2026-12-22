use hub_client::{Client, Error};
use hub_protocol::{
    AccessRequest, AccessStatus, Kind, ProjectId,
    context::{ConfirmPreview, text_hash},
    write,
};
use serde_json::{Value, json};

const ACCESS: &str = include_str!("../../../protocol/ferron/v1/access.jsonl");
const EVENTS: &str = include_str!("../../../protocol/ferron/v1/events.jsonl");
const CONFIRM: &str = include_str!("../../../protocol/ferron/v1/confirm.jsonl");

fn frame(file: &str, number: usize) -> Result<Value, Error> {
    let line = file.lines().nth(number - 1).ok_or(Kind::StaleResult)?;
    Ok(serde_json::from_str(line)?)
}

fn validate(input: Value, output: &mut Vec<u8>) -> Result<Value, Error> {
    let query: ConfirmPreview = serde_json::from_value(input["request"].clone())?;
    if input["live"] == true {
        use hub_protocol::Method;
        let plan = serde_json::from_value(input["plan"].clone())?;
        query.check(&plan)?;
        return command(&input, &query, &plan);
    }
    let mut access: AccessRequest = serde_json::from_value(frame(ACCESS, 11)?["params"].clone())?;
    access.actions = vec!["tasks.read".into(), "tasks.write".into()];
    let mut grant = frame(ACCESS, 14)?;
    grant["result"]["actions"] = json!(access.actions);
    let mut replies = Vec::new();
    let mut reply = frame(CONFIRM, 6)?;
    reply["result"] = input["plan"].clone();
    let busy = json!({"jsonrpc":"2.0","id":"6","error":{"code":-32000,
        "message":"Request rejected","data":{"kind":"busy"}}});
    if input["busy"] == "preview" {
        reply = busy.clone();
    }
    let mut welcome = frame(CONFIRM, 2)?;
    if !input["hello"].is_null() {
        welcome["result"] = input["hello"].clone();
    }
    for (index, mut message) in [welcome, frame(ACCESS, 12)?, grant, frame(EVENTS, 2)?, reply]
        .into_iter()
        .enumerate()
    {
        message["id"] = json!((index + 1).to_string());
        write(&mut replies, &message)?;
    }
    if input["busy"] == "start" {
        write(&mut replies, &busy)?;
    }
    let clock = "2026-12-18T11:59:00Z"
        .parse()
        .map_err(|_| Kind::StaleResult)?;
    let mut client = Client::with_clock(replies.as_slice(), output, move || clock);
    let hello = client.hello_confirm()?;
    if hello.version != "1.3"
        || !["context", "context.confirm", "context.snapshot"]
            .iter()
            .all(|required| hello.capabilities.iter().any(|name| name == required))
    {
        return match client.call(query) {
            Err(Error::Protocol(Kind::Unsupported)) => Ok(json!("unsupported")),
            _ => Err(Kind::StaleResult.into()),
        };
    }
    client.call(access)?;
    client.call(AccessStatus {
        request_id: "granted".into(),
    })?;
    client.subscribe(ProjectId("p1".into()))?;
    let plan = client.call(query.clone())?;
    if input["busy"] == "start" {
        let operation = serde_json::from_value(input["operation"].clone())?;
        client.call(query.confirm(&plan, operation)?)?;
        return Err(Kind::StaleResult.into());
    }
    command(&input, &query, &plan)
}

fn command(
    input: &Value,
    query: &ConfirmPreview,
    plan: &hub_protocol::context::ContextPlan,
) -> Result<Value, Error> {
    if input["operation"].is_null() {
        return Ok(json!(true));
    }
    let operation = serde_json::from_value(input["operation"].clone())?;
    let command = query.confirm(plan, operation)?;
    if command.prompt_sha256 != text_hash(&plan.plan.prompt) {
        return Err(Kind::StaleResult.into());
    }
    Ok(json!(command))
}

fn main() -> Result<(), Error> {
    let input = serde_json::from_reader(std::io::stdin())?;
    let mut output = Vec::new();
    let result = match validate(input, &mut output) {
        Ok(value) => value,
        Err(Error::Io(error)) if error.kind() == std::io::ErrorKind::InvalidData => {
            json!("stale_result")
        }
        Err(Error::Protocol(Kind::StaleResult)) => json!("stale_result"),
        Err(Error::Remote(error)) if error.data.kind == Kind::Busy => json!("busy"),
        Err(error) => return Err(error),
    };
    if result == "unsupported" {
        let mut lines = output
            .split(|byte| *byte == b'\n')
            .filter(|line| !line.is_empty());
        let hello: Value = serde_json::from_slice(lines.next().ok_or(Kind::StaleResult)?)?;
        if hello["method"] != "system.hello" || lines.next().is_some() {
            return Err(Kind::StaleResult.into());
        }
    }
    println!("{result}");
    Ok(())
}
