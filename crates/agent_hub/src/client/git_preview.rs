use super::connection::{Connection, Endpoint};
use crate::memory::Directory;
use anyhow::{Context, Result, bail, ensure};
use hub_client::Error;
use hub_protocol::{
    AccessRequest, AccessState, AccessStatus, Kind, OperationId, Resolve, Resolved,
    git::{Lookup, Mode, Outcome, Plan, Prepare, Preview, State, Status},
};
use std::{
    path::Path,
    time::{Duration, Instant},
};

fn failure(error: Error) -> anyhow::Error {
    match error {
        Error::Remote(remote) => {
            anyhow::anyhow!("Hub {:?} {:?}", remote.data.kind, remote.data.reason)
        }
        Error::Protocol(kind) => anyhow::anyhow!("IPC {kind:?}"),
        Error::Io(error) => error.into(),
    }
}

pub struct Stand {
    endpoint: Endpoint,
    directory: Directory,
    profile: Directory,
    connection: Connection,
    project: Resolved,
    binding: String,
}

pub struct Review {
    query: Preview,
    plan: Plan,
    issued: Instant,
}

impl Review {
    pub fn plan(&self) -> &Plan {
        &self.plan
    }
    pub fn can_prepare(&self) -> bool {
        self.plan.mode == Mode::Isolated
            && self.plan.allowed_actions == ["git.prepare"]
            && self.issued.elapsed() < Duration::from_secs(300)
    }
}

impl Stand {
    pub fn request(home: &Path, operation_id: OperationId, pending: impl FnOnce()) -> Result<Self> {
        ensure!(
            home.is_absolute() && home.canonicalize()? == home,
            "Invalid profile"
        );
        let profile = Directory::capture(home)?;
        let endpoint = Endpoint::isolated("git-stand", home)?;
        let root = home.join("repo");
        let directory = Directory::capture(&root)?;
        let root = root.to_str().context("Non-UTF8 fixture")?.to_owned();
        let mut connection = endpoint.connect_git_test()?;
        let client = &mut connection.client;
        let actions = vec![
            "tasks.read".into(),
            "tasks.write".into(),
            "git.prepare".into(),
        ];
        let request = client
            .call(AccessRequest {
                root: root.clone(),
                operation_id,
                actions: actions.clone(),
            })
            .map_err(failure)?;
        pending();
        let deadline = Instant::now() + Duration::from_secs(30);
        let grant = loop {
            ensure!(Instant::now() < deadline, "Access timeout");
            std::thread::sleep(Duration::from_millis(100));
            let grant = client
                .call(AccessStatus {
                    request_id: request.request_id.clone(),
                })
                .map_err(failure)?;
            match grant.state {
                AccessState::Pending => continue,
                AccessState::Granted if grant.actions == actions => break grant,
                _ => bail!("Git access denied"),
            }
        };
        ensure!(directory.matches(Path::new(&root)), "Root replaced");
        let project = client
            .call(Resolve { root: root.clone() })
            .map_err(failure)?;
        ensure!(
            project.confirmed
                && project.canonical_root == root
                && project.actual_root == root
                && grant.project_id.as_ref() == Some(&project.project_id),
            "Wrong project"
        );
        client
            .subscribe(project.project_id.clone())
            .map_err(failure)?;
        Ok(Self {
            endpoint,
            profile,
            directory,
            connection,
            project,
            binding: grant.binding_id.context("Missing Git binding")?,
        })
    }

    fn check(&self) -> Result<()> {
        self.endpoint.validate()?;
        ensure!(
            self.directory.matches(Path::new(&self.project.actual_root)),
            "Root replaced"
        );
        Ok(())
    }

    pub fn preview(
        &mut self,
        task_id: String,
        rules_revision: hub_protocol::Counter,
        branch: String,
    ) -> Result<Review> {
        self.check()?;
        let client = &mut self.connection.client;
        let view = client.view().context("Subscription required")?;
        let card = view
            .tasks
            .iter()
            .find(|card| card.task_id == task_id && !card.archived)
            .context("Draft unavailable")?;
        ensure!(
            !view.active.iter().any(|entry| entry.task_id == task_id)
                && !view.queue.iter().any(|entry| entry.task_id == task_id)
                && !view.results.iter().any(|entry| entry.task_id == task_id),
            "Task is not idle"
        );
        let query = Preview {
            project_id: self.project.project_id.clone(),
            task_id,
            expected_revision: card.revision,
            rules_revision,
            branch,
        };
        let issued = Instant::now();
        let plan = client.call(query.clone()).map_err(failure)?;
        ensure!(
            plan.repository_id == self.project.repository_id
                && plan.actual_root == self.project.actual_root,
            "Wrong Git repository"
        );
        Ok(Review {
            query,
            plan,
            issued,
        })
    }

    pub fn confirm(&mut self, review: Review, operation_id: OperationId) -> Result<Prepare> {
        self.check()?;
        ensure!(
            review.can_prepare() && review.plan.project_id == self.project.project_id,
            "New isolated review required"
        );
        let request = review
            .query
            .confirm(&review.plan, operation_id)
            .map_err(Error::Protocol)
            .map_err(failure)?;
        // Keep the original UUID and body even if the owner disconnects after accepting the write.
        eprintln!("{}", serde_json::to_string(&request)?);
        match self.connection.client.call(request.clone()) {
            Ok(_) | Err(Error::Protocol(_)) | Err(Error::Io(_)) => (),
            Err(Error::Remote(remote)) if remote.data.kind == Kind::OutcomeUnknown => (),
            Err(error) => return Err(failure(error)),
        }
        Ok(request)
    }

    pub fn revoke(&mut self, operation_id: OperationId) -> Result<()> {
        self.check()?;
        self.connection
            .client
            .call(hub_protocol::Revoke {
                project_id: self.project.project_id.clone(),
                operation_id,
                binding_id: self.binding.clone(),
            })
            .map_err(failure)?;
        ensure!(
            self.connection.client.view().is_none(),
            "Revoked view retained"
        );
        Ok(())
    }

    pub fn verify_missing(&mut self, operation_id: OperationId) -> Result<()> {
        self.check()?;
        let client = &mut self.connection.client;
        let result = client.call(Status {
            project_id: self.project.project_id.clone(),
            operation_id,
        });
        match result {
            Err(Error::Remote(remote)) if remote.data.kind == Kind::OutcomeUnknown => {
                ensure!(client.view().is_none(), "Invalidated view retained");
                eprintln!(
                    "outcome_unknown {:?}. New subscription required",
                    remote.data.reason
                );
                Ok(())
            }
            Err(error) => Err(failure(error)),
            Ok(_) => bail!("Unexpected status for missing operation"),
        }
    }

    pub fn reauthorize(
        &mut self,
        home: &Path,
        request: &Prepare,
        access: OperationId,
        pending: impl FnOnce(),
    ) -> Result<Prepare> {
        ensure!(
            self.profile.matches(home) && self.directory.matches(&home.join("repo")),
            "Profile or root replaced"
        );
        ensure!(
            request.project_id == self.project.project_id && access != request.operation_id,
            "Wrong recovery scope"
        );
        let replacement = Self::request(home, access, pending)?;
        ensure!(
            self.profile.matches(home)
                && self
                    .directory
                    .matches(Path::new(&replacement.project.actual_root)),
            "Root changed during grant"
        );
        let mut lookup = request.clone();
        lookup.project_id = replacement.project.project_id.clone();
        *self = replacement;
        Ok(lookup)
    }

    pub fn reconcile(&mut self, request: &Prepare) -> Result<Outcome> {
        self.check()?;
        let client = &mut self.connection.client;
        let project_id = self.project.project_id.clone();
        let operation_id = request.operation_id.clone();
        ensure!(request.project_id == project_id, "Different project");
        if client.view().is_none() {
            client.subscribe(project_id.clone()).map_err(failure)?;
            eprintln!("Subscribed again before receipt lookup");
        }
        let accepted = client
            .call(Lookup {
                project_id: project_id.clone(),
                operation_id: operation_id.clone(),
            })
            .map_err(failure)?;
        let revision = request
            .expected_revision
            .0
            .checked_add(1)
            .context("Invalid revision")?;
        ensure!(
            accepted.task.task_id == request.task_id && accepted.task.revision.0 == revision,
            "Wrong historical receipt"
        );
        eprintln!("{}", serde_json::to_string(&accepted)?);
        for _ in 0..100 {
            self.check()?;
            let reply = self
                .connection
                .client
                .call(Status {
                    project_id: project_id.clone(),
                    operation_id: operation_id.clone(),
                })
                .map_err(failure)?;
            verify(request, &reply)?;
            if reply.state != State::Preparing {
                return Ok(reply);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        bail!("Preparation still pending")
    }
}

fn verify(request: &Prepare, status: &Outcome) -> Result<()> {
    let delta = if status.state == State::Preparing {
        1
    } else {
        2
    };
    ensure!(
        status.task_id == request.task_id
            && status.operation_id == request.operation_id
            && status.project_id == request.project_id
            && request.expected_revision.0.checked_add(delta) == Some(status.revision.0),
        "Wrong Git status"
    );
    if status.state == State::Ready {
        ensure!(
            status.prepared_sha.as_ref() == Some(&request.expected_sha)
                && status
                    .fetched_sha
                    .as_ref()
                    .is_none_or(|sha| sha == &request.expected_sha),
            "Unexpected Git SHA"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use hub_protocol::{Counter, ProjectId};
    use uuid::Uuid;

    #[test]
    fn ready_requires_exact_operation_revision_and_sha() -> Result<()> {
        let request = Prepare {
            project_id: ProjectId("project".into()),
            task_id: "draft".into(),
            expected_revision: Counter(2),
            rules_revision: Counter(1),
            branch: "review/head".into(),
            operation_id: OperationId(Uuid::new_v4()),
            preview_id: "review".into(),
            expected_sha: "a".repeat(40),
            confirmed: true,
        };
        let status = Outcome {
            project_id: request.project_id.clone(),
            task_id: request.task_id.clone(),
            operation_id: request.operation_id.clone(),
            revision: Counter(4),
            state: State::Ready,
            prepared_sha: Some(request.expected_sha.clone()),
            fetched_sha: None,
            reason: None,
        };
        verify(&request, &status)?;
        for changed in [
            Outcome {
                task_id: "another".into(),
                ..status.clone()
            },
            Outcome {
                project_id: ProjectId("other".into()),
                ..status.clone()
            },
            Outcome {
                operation_id: OperationId(Uuid::new_v4()),
                ..status.clone()
            },
            Outcome {
                revision: Counter(3),
                ..status.clone()
            },
            Outcome {
                fetched_sha: Some("b".repeat(40)),
                ..status.clone()
            },
            Outcome {
                prepared_sha: None,
                ..status
            },
        ] {
            assert!(verify(&request, &changed).is_err());
        }
        Ok(())
    }

    #[test]
    fn reason_is_optional_and_preserved() -> Result<()> {
        let data: hub_protocol::ErrorData = serde_json::from_str(r#"{"kind":"outcome_unknown"}"#)?;
        assert_eq!(data.reason, None);
        let remote: hub_protocol::RpcError = serde_json::from_str(
            r#"{"code":-32000,"message":"Missing","data":{"kind":"outcome_unknown","reason":"result_evicted"}}"#,
        )?;
        assert!(
            failure(Error::Remote(remote))
                .to_string()
                .contains("result_evicted")
        );
        Ok(())
    }
}
