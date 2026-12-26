use super::{
    connection::{Connection, Endpoint},
    git_preview::failure,
    review::grant,
};
use crate::memory::Directory;
use anyhow::{Context, Result, ensure};
pub use hub_protocol::{Card, g07 as wire};
use hub_protocol::{GetTask, ProjectId, Welcome};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use wire::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Teams,
    Repositories,
    Both,
}
impl Scope {
    fn actions(self) -> Vec<String> {
        let mut actions = vec!["tasks.read", "tasks.write"];
        if self != Self::Repositories {
            actions.push("interactions");
        }
        actions.push("git.prepare");
        if self != Self::Repositories {
            actions.push("teams");
        }
        if self != Self::Teams {
            actions.push("repositories");
        }
        actions.into_iter().map(String::from).collect()
    }
    pub(super) fn supported(self, welcome: &Welcome) -> bool {
        welcome.version == "1.8"
            && self
                .actions()
                .iter()
                .all(|action| welcome.capabilities.contains(action))
    }
}
pub struct Session {
    endpoint: Endpoint,
    connection: Connection,
    project_id: ProjectId,
    root: PathBuf,
    directory: Directory,
    valid: Arc<AtomicBool>,
    scope: Scope,
}
#[derive(Clone)]
pub struct State {
    pub cards: Vec<Card>,
    pub office: Option<Office>,
    pub plan: Option<Plan>,
    pub catalog: Option<Catalog>,
    pub attached: Option<Catalog>,
}
pub fn allows(actions: &[String], action: &str) -> bool {
    actions.iter().any(|name| name == action)
}
impl Session {
    pub fn open(
        endpoint: Endpoint,
        root: &Path,
        valid: Arc<AtomicBool>,
        scope: Scope,
    ) -> Result<Self> {
        let directory = Directory::capture(root)?;
        ensure!(valid.load(Ordering::Acquire), "Access revoked");
        let mut connection = endpoint.office(scope)?;
        let (project, _binding) =
            grant(&mut connection, root, &directory, &valid, scope.actions())?;
        let mut session = Self {
            endpoint,
            connection,
            project_id: project.project_id,
            root: root.to_owned(),
            directory,
            valid,
            scope,
        };
        session.refresh()?;
        Ok(session)
    }
    fn check(&self) -> Result<()> {
        self.endpoint.validate()?;
        ensure!(
            self.valid.load(Ordering::Acquire) && self.directory.matches(&self.root),
            "Project changed"
        );
        Ok(())
    }
    fn refresh(&mut self) -> Result<()> {
        self.check()?;
        self.connection
            .client
            .subscribe(self.project_id.clone())
            .map_err(failure)
    }
    pub fn read(&mut self, task: Option<&str>) -> Result<State> {
        self.refresh()?;
        let project_id = self.project_id.clone();
        let client = &mut self.connection.client;
        let mut state = State {
            cards: Vec::new(),
            office: None,
            plan: None,
            catalog: None,
            attached: None,
        };
        if self.scope != Scope::Repositories {
            state.office = Some(
                client
                    .call(Teams {
                        project_id: project_id.clone(),
                    })
                    .map_err(failure)?,
            );
        }
        if self.scope != Scope::Teams {
            state.catalog = Some(
                client
                    .call(Repositories {
                        project_id: project_id.clone(),
                        task_id: None,
                    })
                    .map_err(failure)?,
            );
        }
        if let Some(task_id) = task {
            let reply = client
                .call(GetTask {
                    project_id: project_id.clone(),
                    task_id: task_id.into(),
                })
                .map_err(failure)?;
            let view = client.view().context("Missing subscription")?;
            let mut matching = view.tasks.iter().filter(|row| row.task_id == task_id);
            let row = matching.next().context("Missing task")?;
            ensure!(
                matching.next().is_none()
                    && !reply.task.archived
                    && reply.task.task_id == task_id
                    && reply.task.revision.0 == row.revision.0,
                "Task changed"
            );
            let permitted = |name| {
                allows(&row.allowed_actions, name) && allows(&reply.task.allowed_actions, name)
            };
            let plan = state.office.is_some() && permitted("teams.plan");
            let repositories = state.catalog.is_some() && permitted("repositories.list");
            let stop = permitted("tasks.stop");
            if plan {
                let mut result = client
                    .call(PlanQuery {
                        project_id: project_id.clone(),
                        task_id: task_id.into(),
                    })
                    .map_err(failure)?;
                ensure!(result.revision.0 == reply.task.revision.0, "Plan changed");
                if !stop {
                    result.allowed_actions.retain(|name| name != "tasks.stop");
                }
                state.plan = Some(result);
            }
            if repositories {
                state.attached = Some(
                    client
                        .call(Repositories {
                            project_id: project_id.clone(),
                            task_id: Some(task_id.into()),
                        })
                        .map_err(failure)?,
                );
            }
            let view = client.view().context("Missing subscription")?;
            ensure!(view.tasks.iter().any(|card|card.task_id==task_id && card.revision.0==reply.task.revision.0),"Task changed");
            if let Some(token) = state.plan.as_ref().and_then(|plan| plan.run_token.as_ref()) {
                ensure!(
                    view.active
                        .iter()
                        .any(|run| run.task_id == task_id && run.run_token == *token),
                    "Run changed"
                );
            }
        }
        state.cards = client
            .view()
            .context("Missing subscription")?
            .tasks
            .iter()
            .filter(|card| !card.archived)
            .cloned()
            .collect();
        self.check()?;
        Ok(state)
    }
    pub fn open_office(&mut self) -> Result<()> {
        let state = self.read(None)?;
        ensure!(
            state.office.is_some_and(
                |office| office.enabled && allows(&office.allowed_actions, "desktop.open")
            ),
            "Office unavailable"
        );
        self.connection
            .client
            .call(Open {
                project_id: self.project_id.clone(),
                target: "office".into(),
            })
            .map_err(failure)?;
        Ok(())
    }
}
