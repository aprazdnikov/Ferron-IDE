use agent_hub::client::selection_queue::{Outcome, Session, Ticket};
use hub_client::{Client, Error};
use hub_protocol::{
    Bind, Kind, OperationId,
    context::{ConfirmMethod, ConfirmPreview, ContextPreview},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::io;

#[derive(Deserialize)]
struct Request {
    #[serde(flatten)]
    ticket: Ticket,
    bind: Bind,
    repository: String,
    recover: bool,
    preview: Option<ContextPreview>,
}

fn input() -> Result<Value, Error> {
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    Ok(serde_json::from_str(&line)?)
}

fn main() -> Result<(), Error> {
    let input_frame = input()?;
    let operation: OperationId = serde_json::from_value(input_frame["operation"].clone())?;
    let request: Request = serde_json::from_value(input_frame)?;
    // Offline replay interleaves IPC frames with the independent consent line.
    let client = Client::new(io::BufReader::with_capacity(1, io::stdin()), io::stdout());
    let session = Session::connect(client, request.ticket, request.bind, &request.repository)?;
    let outcome = match (request.recover, request.preview) {
        (true, None) => session.recover()?,
        (false, Some(preview)) => {
            let direct = ConfirmPreview {
                preview: preview.clone(),
                confirm_method: ConfirmMethod::Start,
            };
            session.review(preview, |plan| {
                if direct.confirm(plan, operation).is_ok() {
                    return Err(Kind::StaleResult.into());
                }
                println!("{}", json!({"review":plan}));
                Ok(input()? == true)
            })?
        }
        _ => return Err(Kind::StaleResult.into()),
    };
    match outcome {
        Outcome::Unknown(_) => println!("{}", json!({"lost":true})),
        Outcome::Cancelled => {}
        Outcome::Accepted(receipt, row) => {
            println!("{}", json!({"receipt":receipt,"observation":row}))
        }
    }
    Ok(())
}
