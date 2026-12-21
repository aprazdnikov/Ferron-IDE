use super::{Connection, Phase, Session, Snapshot, Step, Worker, wire::*};
use std::sync::Arc;

#[derive(Clone)]
pub enum Command {
    Get(GetTask),
    Copies(Worktrees),
    Create(Create),
    Edit(Edit),
    Preview(Preview),
    Start(Start),
    Retry(Retry),
    Resume(Resume),
    Lookup(OperationGet),
}

pub enum Response {
    Details(GetTaskReply),
    Copies(WorktreesReply),
    Plan(Plan),
    Receipt(Receipt),
}

impl Command {
    pub fn operation(&self) -> Option<OperationId> {
        match self {
            Self::Get(_) | Self::Copies(_) | Self::Preview(_) | Self::Lookup(_) => None,
            Self::Create(value) => Some(value.operation_id.clone()),
            Self::Edit(value) => Some(value.operation_id.clone()),
            Self::Start(value) => Some(value.operation_id.clone()),
            Self::Retry(value) => Some(value.operation_id.clone()),
            Self::Resume(value) => Some(value.operation_id.clone()),
        }
    }

    fn execute(self, connection: &mut Connection) -> Result<Response, hub_client::Error> {
        let client = &mut connection.client;
        match self {
            Self::Get(value) => return client.call(value).map(Response::Details),
            Self::Copies(value) => return client.call(value).map(Response::Copies),
            Self::Preview(value) => return client.call(value).map(Response::Plan),
            Self::Create(value) => client.call(value),
            Self::Edit(value) => client.call(value),
            Self::Start(value) => client.call(value),
            Self::Retry(value) => client.call(value),
            Self::Resume(value) => client.call(value),
            Self::Lookup(value) => client.call(value),
        }
        .map(Response::Receipt)
    }
}

type Reply = Result<Response, Kind>;
struct Request {
    snapshot: Option<Arc<Snapshot>>,
    command: Command,
    reply: async_channel::Sender<Reply>,
}

#[derive(Default)]
pub(super) struct Queue {
    pub(super) write: bool,
    pending: Option<Request>,
}
impl Queue {
    pub(super) fn cancel(&mut self) {
        self.pending = None;
    }
}

impl Session {
    pub fn submit(
        &self,
        snapshot: Arc<Snapshot>,
        command: Command,
    ) -> impl Future<Output = Reply> + use<> {
        let disconnected = if matches!(
            command,
            Command::Preview(_) | Command::Get(_) | Command::Copies(_)
        ) {
            Kind::Unavailable
        } else {
            Kind::OutcomeUnknown
        };
        let (reply, receiver) = async_channel::bounded(1);
        let queued = if snapshot.writable
            && self.is_current(&snapshot)
            && let Ok(mut shared) = self.shared.lock()
            && shared.tasks.pending.is_none()
            && shared
                .state
                .snapshot
                .as_ref()
                .is_some_and(|active| Arc::ptr_eq(active, &snapshot))
        {
            shared.tasks.pending = Some(Request {
                snapshot: Some(snapshot),
                command,
                reply,
            });
            true
        } else {
            false
        };
        async move {
            if !queued {
                return Err(Kind::StaleRevision);
            }
            receiver.recv().await.unwrap_or(Err(disconnected))
        }
    }
}

impl Worker {
    pub(super) fn process_task(
        &self,
        connection: &mut Connection,
        project: &Resolved,
    ) -> Step<bool> {
        let Some(Request {
            snapshot,
            command,
            reply,
        }) = self.current()?.tasks.pending.take()
        else {
            return Ok(false);
        };
        if reply.is_closed() {
            return Ok(false);
        }
        if let Some(snapshot) = snapshot
            && !self
                .current()?
                .state
                .snapshot
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, &snapshot))
        {
            if reply.try_send(Err(Kind::StaleRevision)).is_err() {
                return Ok(false);
            }
            return Ok(true);
        }
        self.check()?;
        let operation = command.operation();
        let result = match command.execute(connection) {
            Ok(response) => Ok(response),
            Err(hub_client::Error::Remote(error)) => Err(error.data.kind),
            Err(hub_client::Error::Protocol(
                kind @ (Kind::WrongProject | Kind::AccessDenied | Kind::Expired),
            )) => Err(kind),
            Err(_) => {
                // The write may have committed. Only query its receipt after a new bind and subscription.
                if let Some(operation_id) = operation {
                    self.current()?.tasks.pending = Some(Request {
                        snapshot: None,
                        command: Command::Lookup(OperationGet {
                            project_id: project.project_id.clone(),
                            operation_id,
                        }),
                        reply,
                    });
                }
                return Err(Phase::Stale);
            }
        };
        let denied = matches!(
            result,
            Err(Kind::WrongProject | Kind::AccessDenied | Kind::Expired)
        );
        let refresh = connection.client.view().is_none()
            || matches!(
                result,
                Err(Kind::Busy
                    | Kind::StaleResult
                    | Kind::StaleRevision
                    | Kind::StaleRules
                    | Kind::StaleRun)
            );
        self.check()?;
        if let Err(async_channel::TrySendError::Full(_)) = reply.try_send(result) {
            return Err(Phase::Failed);
        }
        if denied {
            return Err(Phase::Revoked);
        }
        if refresh {
            return Err(Phase::Stale);
        }
        Ok(true)
    }
}
