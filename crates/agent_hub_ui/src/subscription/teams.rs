use super::Subscription;
use agent_hub::client::{
    repositories::Repository,
    teams::{Scope, Session, State, allows},
};
use gpui::Entity;
use settings::UiLanguage;
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use ui::prelude::*;
use util::ResultExt;

pub(super) struct Tab {
    pub(super) session_id: uuid::Uuid,
    source: Entity<Subscription>,
    valid: Arc<AtomicBool>,
    session: Option<Session>,
    state: Option<State>,
    task: Option<String>,
    busy: bool,
    error: Option<&'static str>,
    copies: Vec<(String, Repository)>,
}

impl Drop for Tab {
    fn drop(&mut self) {
        self.valid.store(false, Ordering::Release);
    }
}
#[derive(Clone)]
enum Action {
    Access(Scope),
    Select(String),
    Refresh,
    Office,
    Open(String, bool),
}
impl Tab {
    pub(super) fn new(
        source: Entity<Subscription>,
        session_id: uuid::Uuid,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&source, |this, _, cx| {
            if !this.current(cx) {
                this.valid.store(false, Ordering::Release);
                this.session = None;
                this.state = None;
                this.copies.clear();
            }
            cx.notify();
        })
        .detach();
        Self {
            source,
            session_id,
            valid: Arc::new(AtomicBool::new(true)),
            session: None,
            state: None,
            task: None,
            busy: false,
            error: None,
            copies: Vec::new(),
        }
    }
    fn current(&self, cx: &App) -> bool {
        let source = self.source.read(cx);
        self.valid.load(Ordering::Acquire)
            && source.current(cx).is_ok_and(|snapshot| {
                snapshot.session_id == self.session_id
                    && source.working_selection(cx).is_some_and(|selection| {
                        selection.canonical_root == Path::new(&snapshot.project.canonical_root)
                    })
            })
    }
    fn act(&mut self, action: Action, cx: &mut Context<Self>) {
        if self.busy || !self.current(cx) {
            return;
        }
        let source = self.source.read(cx);
        let Some(selection) = source.working_selection(cx) else {
            return;
        };
        let root = selection.canonical_root.clone();
        let valid = self.valid.clone();
        self.error = None;
        if let Action::Open(id, in_copy) = &action {
            let Some((_, binding)) = self.copies.iter().find(|(key, _)| key == id) else {
                return;
            };
            let Ok(path) = binding.folder(&root, id, *in_copy) else {
                self.error = Some("Copy unavailable or replaced");
                cx.notify();
                return;
            };
            if let Some(owner) = source.owner.upgrade() {
                workspace::open_paths(
                    &[path],
                    owner.read(cx).app_state().clone(),
                    workspace::OpenOptions {
                        open_mode: workspace::OpenMode::NewWindow,
                        ..Default::default()
                    },
                    cx,
                )
                .detach_and_log_err(cx);
            }
            return;
        }
        let endpoint = source.endpoint(&selection, cx);
        if let Action::Select(id) = &action {
            self.task = Some(id.clone());
        }
        if matches!(action, Action::Access(_)) {
            self.task = None;
        }
        let task = self.task.clone();
        let prior = self.session.take();
        self.busy = true;
        self.state = None;
        self.copies.clear();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let mut session = match action {
                        Action::Access(scope) => Session::open(endpoint?, &root, valid, scope)?,
                        _ => prior.ok_or_else(|| anyhow::anyhow!("No session"))?,
                    };
                    if matches!(action, Action::Office) {
                        session.open_office()?;
                    }
                    let state = session.read(task.as_deref())?;
                    let mut copies = Vec::new();
                    for repo in state
                        .attached
                        .iter()
                        .chain(state.catalog.iter())
                        .flat_map(|catalog| &catalog.repositories)
                    {
                        let id = &repo.repository_id;
                        if copies.iter().any(|(existing, _)| existing == id) {
                            continue;
                        }
                        if let Ok(binding) = Repository::capture(
                            &root,
                            id,
                            Path::new(&repo.root),
                            repo.worktree.as_deref().map(Path::new),
                        ) {
                            copies.push((id.clone(), binding));
                        }
                    }
                    anyhow::Ok((session, state, copies))
                })
                .await;
            this.update(cx, |this, cx| {
                this.busy = false;
                if !this.current(cx) {
                    return;
                }
                match result {
                    Ok((session, state, copies)) => {
                        this.session = Some(session);
                        this.state = Some(state);
                        this.copies = copies;
                    }
                    Err(_) => {
                        this.error =
                            Some("Could not refresh data. Check access, project and Hub version.")
                    }
                }
                cx.notify();
            })
            .log_err();
        })
        .detach();
    }
}

impl Render for Tab {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let language = UiLanguage::current(cx);
        let tr = |text: &'static str| language.translate(text);
        let mut body = v_flex()
            .gap_2()
            .w_full()
            .flex_none()
            .child(Label::new(tr("Team execution · Alpha")).color(Color::Warning));
        if !self.current(cx) {
            return body.child(Label::new(tr("Team plans and repository selection require Hub IPC 1.8. Individual tasks are still available.")));
        }
        if self.busy {
            return body.child(Label::new(tr("Waiting for Hub…")));
        }
        let mut index = 0usize;
        let mut button = |title: String, action: Action| {
            index += 1;
            Button::new(("teams", index), title)
                .on_click(cx.listener(move |this, _, _, cx| this.act(action.clone(), cx)))
        };
        if let Some(error) = self.error {
            body = body.child(Label::new(tr(error)).color(Color::Warning));
        }
        let Some(state) = &self.state else {
            return body.child(Label::new(tr("Team plans and repository selection require Hub IPC 1.8. Individual tasks are still available.")))
                .child(Label::new(tr("Access includes reading and writing tasks and preparing Git copies. Team access also includes answering requests.")).size(LabelSize::Small))
                .child(button(tr("Request team access").into(),Action::Access(Scope::Teams)))
                .child(button(tr("Request repository access").into(),Action::Access(Scope::Repositories)))
                .child(button(tr("Request both permissions").into(),Action::Access(Scope::Both)));
        };
        body = body.child(button(tr("Refresh team data").into(), Action::Refresh));
        if let Some(office) = &state.office {
            if !office.enabled {
                body = body.child(Label::new(tr("Teams are disabled in Hub Desktop.")));
            }
            if office.enabled && allows(&office.allowed_actions, "desktop.open") {
                body = body.child(button(tr("Open office").into(), Action::Office));
            }
        }
        for card in &state.cards {
            if allows(&card.allowed_actions, "teams.plan")
                || allows(&card.allowed_actions, "repositories.list")
            {
                body = body.child(
                    button(
                        format!("#{} · {}", card.task_id, card.title),
                        Action::Select(card.task_id.clone()),
                    )
                    .toggle_state(self.task.as_ref() == Some(&card.task_id)),
                );
            }
        }
        if let Some(plan) = &state.plan {
            body = body.child(Label::new(format!("{} · {}", tr("Plan steps"), plan.stage)));
            if let Some(reason) = &plan.wait_reason {
                body = body.child(Label::new(format!("{} · {reason}", tr("Waiting for"))));
            }
            for item in &plan.steps {
                let step = &item.step;
                body = body
                    .child(Label::new(format!(
                        "{} · {} · {} · {} · {}",
                        item.index,
                        step.title,
                        step.group,
                        item.backend.as_deref().unwrap_or("—"),
                        item.state
                    )))
                    .child(Label::new(format!(
                        "{} · {}",
                        step.instruction, step.expected_result
                    )));
                if !step.depends_on.is_empty() {
                    body = body.child(Label::new(format!(
                        "{} · {}",
                        tr("Depends on"),
                        step.depends_on
                            .iter()
                            .map(usize::to_string)
                            .collect::<Vec<_>>()
                            .join(", ")
                    )));
                }
                if let Some(result) = &item.result {
                    body = body.child(Label::new(result.clone()));
                }
            }
            if let Some(result) = &plan.result {
                body = body.child(Label::new(result.clone()));
            }
        }
        if let Some(catalog) = state.attached.as_ref().or(state.catalog.as_ref()) {
            body = body.child(Label::new(tr("Project repositories")));
            for repo in &catalog.repositories {
                let id = &repo.repository_id;
                body = body.child(Label::new(format!("{id} · {}", repo.root)));
                if let Some(path) = &repo.worktree {
                    body = body.child(Label::new(path.clone()));
                }
                body = body.child(Label::new(format!(
                    "{} · {}",
                    repo.branch.as_deref().unwrap_or("—"),
                    repo.base_sha.as_deref().unwrap_or("—")
                )));
                if self.copies.iter().any(|(key, _)| key == id) {
                    body = body.child(button(
                        tr("Open original repository").into(),
                        Action::Open(id.clone(), false),
                    ));
                    if repo.worktree.is_some() {
                        body = body.child(button(
                            tr("Open task copy").into(),
                            Action::Open(id.clone(), true),
                        ));
                    }
                } else {
                    body = body.child(Label::new(tr("Copy unavailable or replaced")));
                }
                for check in &repo.checks {
                    body = body.child(Label::new(format!(
                        "{} · {}",
                        if check.passed { "✓" } else { "×" },
                        check.command
                    )));
                }
                if !repo.complete {
                    body = body.child(Label::new(tr("Incomplete change list")));
                }
                for change in &repo.changes {
                    body = body.child(Label::new(format!(
                        "{} · {} · {}",
                        change.path, change.backend, change.source
                    )));
                }
            }
        }
        for team in state.office.iter().flat_map(|office| &office.teams) {
            body = body.child(Label::new(format!(
                "{} · {} · {}",
                team.group, team.name, team.specialty
            )));
            if let Some(reason) = &team.reason {
                body = body.child(Label::new(reason.clone()));
            }
            for role in &team.roles {
                body = body.child(Label::new(format!(
                    "{} · {} · {}",
                    role.role,
                    role.backend,
                    role.model.as_deref().unwrap_or("—")
                )));
            }
        }
        body
    }
}
