use super::Subscription;
use agent_hub::client::automation::*;
use anyhow::{Context as _, Result};
use editor::Editor;
use gpui::Entity;
use gpui::Focusable as _;
use settings::UiLanguage;
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use ui::prelude::*;
use util::ResultExt;
const CHANGED: &str =
    "The review changed. Copy local edits before checking again. Nothing was sent.";

pub(super) struct Tab {
    pub session_id: uuid::Uuid,
    source: Entity<Subscription>,
    valid: Arc<AtomicBool>,
    receipts: Receipts,
    session: Option<Session>,
    jobs: Vec<Job>,
    detail: Option<Job>,
    editors: BTreeMap<usize, Entity<Editor>>,
    proposal: Option<Proposal>,
    draft: Option<Draft>,
    copy_editor: Option<Entity<Editor>>,
    busy: bool,
    message: Option<&'static str>,
    scopes: Vec<Scope>,
    saved: Vec<uuid::Uuid>,
    checked: Option<(uuid::Uuid, bool)>,
    parent: gpui::WeakEntity<super::hub_panel::HubPanel>,
}
#[derive(Clone, Copy)]
enum Action {
    Discover,
    Grant(Scope),
    Refresh,
    View(usize),
    Confirm,
    Recover,
    Publication(uuid::Uuid, bool),
    Select(usize),
    Review,
    Stop,
    Draft,
    Back,
    Import,
    Discard,
}
impl Tab {
    pub(super) fn new(
        source: Entity<Subscription>,
        session_id: uuid::Uuid,
        receipts: Receipts,
        parent: gpui::WeakEntity<super::hub_panel::HubPanel>,
        cx: &mut Context<Self>,
    ) -> Self {
        let valid = Arc::new(AtomicBool::new(true));
        cx.on_release(|this, _| this.valid.store(false, Ordering::Release))
            .detach();
        cx.observe(&source, |this, _, cx| {
            if !this.current(cx) {
                this.valid.store(false, Ordering::Release);
                this.clear();
                cx.notify()
            }
        })
        .detach();
        Self {
            session_id,
            source,
            valid,
            receipts,
            parent,
            session: None,
            jobs: vec![],
            detail: None,
            editors: BTreeMap::new(),
            proposal: None,
            draft: None,
            copy_editor: None,
            busy: false,
            message: None,
            scopes: vec![],
            saved: vec![],
            checked: None,
        }
    }
    fn clear(&mut self) {
        self.saved.clear();
        self.checked = None;
        self.session = None;
        self.jobs.clear();
        self.detail = None;
        self.editors.clear();
        self.proposal = None;
        self.copy_editor = None;
        self.draft = None;
    }
    fn current(&self, cx: &App) -> bool {
        let source = self.source.read(cx);
        self.valid.load(Ordering::Acquire)
            && source.current(cx).is_ok_and(|s| {
                s.session_id == self.session_id
                    && source.working_selection(cx).is_some_and(|selection| {
                        selection.canonical_root == std::path::Path::new(&s.project.canonical_root)
                    })
            })
    }
    fn act(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || !self.current(cx) {
            return;
        }
        self.message = None;
        cx.notify();
        match action {
            Action::Select(index) => {
                if self.editors.remove(&index).is_none()
                    && let Some(f) = self.detail.as_ref().and_then(|job| job.findings.get(index))
                {
                    let editor = crate::memory::field("Review comment", 3, window, cx);
                    editor.update(cx, |editor, cx| editor.set_text(f.body.clone(), window, cx));
                    self.editors.insert(index, editor);
                }
                return;
            }
            Action::Back => {
                self.proposal = None;
                return;
            }
            Action::Discard => {
                self.copy_editor = None;
                self.draft = None;
                return;
            }
            Action::Import => {
                if self.source.read(cx).project.read(cx).is_remote()
                    && self
                        .source
                        .read(cx)
                        .current(cx)
                        .is_ok_and(|snapshot| !snapshot.writable)
                {
                    if let Some(draft) = &self.draft
                        && self.copy_editor.is_none()
                    {
                        let editor = crate::memory::field("Task instructions", 8, window, cx);
                        editor.update(cx, |editor, cx| {
                            editor.set_text(draft.prompt.clone(), window, cx)
                        });
                        window.focus(&editor.focus_handle(cx), cx);
                        self.copy_editor = Some(editor);
                    }
                    return;
                }
                if let Some(draft) = &self.draft
                    && self
                        .parent
                        .update(cx, |panel, cx| {
                            panel.import_ci(self.session_id, draft, window, cx)
                        })
                        .unwrap_or(false)
                {
                    self.copy_editor = None;
                    self.draft = None
                } else {
                    self.message = Some("Finish your task draft and grant task access first")
                }
                return;
            }
            Action::Review | Action::Stop | Action::Draft => {
                let (Some(session), Some(job)) = (&self.session, &self.detail) else {
                    return;
                };
                let choice = match action {
                    Action::Stop => Choice::Stop,
                    Action::Draft => Choice::Draft,
                    _ => Choice::Publish(
                        self.editors
                            .iter()
                            .filter_map(|(&index, editor)| {
                                Some(Edit {
                                    index,
                                    position: job.findings.get(index)?.position.clone(),
                                    body: editor.read(cx).text(cx),
                                })
                            })
                            .collect(),
                    ),
                };
                match Proposal::new(session.scope(), job, choice) {
                    Ok(plan) => self.proposal = Some(plan),
                    Err(_) => self.message = Some("Check selection and comment text"),
                }
                return;
            }
            _ => {}
        }
        let source = self.source.read(cx);
        let Some(selection) = source.working_selection(cx) else {
            return;
        };
        let root = selection.canonical_root.clone();
        let endpoint = source.endpoint(&selection, cx);
        let valid = self.valid.clone();
        let receipts = self.receipts.clone();
        let mut session = self.session.take();
        let proposal = self.proposal.take();
        let selected = match action {
            Action::View(index) => self.jobs.get(index).cloned(),
            Action::Refresh | Action::Recover | Action::Confirm => self.detail.clone(),
            _ => None,
        };
        let previous = self.detail.take();
        let editors = std::mem::take(&mut self.editors);
        let refreshing = matches!(action, Action::Refresh | Action::View(_));
        self.clear();
        self.busy = true;
        cx.spawn(async move |this, cx| {
            let result: Result<_> = cx
                .background_spawn(async move {
                    let mut scopes = None;
                    let mut saved = Vec::new();
                    let mut checked = None;
                    if matches!(action, Action::Discover) {
                        scopes = Some(Scope::discover(&endpoint?)?);
                        session = None;
                    } else if let Action::Grant(scope) = action {
                        session = Some(Session::open(endpoint?, root, scope, valid, receipts)?);
                    }
                    let mut jobs = vec![];
                    let mut detail = None;
                    let mut receipt = None;
                    if let Some(client) = session.as_mut() {
                        receipt = match action {
                            Action::Confirm => {
                                client.confirm(proposal.context("Missing approval")?)?
                            }
                            Action::Recover => {
                                Some(client.recover(selected.as_ref().context("Missing job")?)?)
                            }
                            _ => None,
                        };
                        if let Action::Publication(id, finish) = action {
                            use agent_hub::client::journal::Outcome;
                            let result = client.check_publication(id, finish);
                            if !finish {
                                checked = Some((id, matches!(&result, Ok(Some(_))), match result {
                                    Ok(Some(Outcome::Confirmed)) => "Original receipt verified. No action was repeated.",
                                    Ok(Some(Outcome::PublicationFailed)) => "At least one selected comment failed. Check published links before selecting unsent comments.",
                                    Ok(Some(Outcome::Accepted)) => "Publication accepted. Delivery is uncertain. Check GitLab manually.",
                                    _ => "Receipt not verified. Check access and the original result manually. Do not retry the action.",
                                }));
                            } else {
                                result?;
                            }
                        }
                        jobs = client.list()?;
                        saved = client.saved_publications()?;
                        if matches!(action, Action::Confirm) && receipt.is_none() {
                            detail = selected;
                        } else if let Some(id) = receipt
                            .as_ref()
                            .map(|r| &r.job_id)
                            .or_else(|| selected.as_ref().map(|j| &j.job_id))
                        {
                            let item = jobs
                                .iter()
                                .find(|job| &job.job_id == id)
                                .context("Missing job")?;
                            detail = Some(client.get(if matches!(action, Action::View(_)) {
                                selected.as_ref().context("Missing job")?
                            } else {
                                item
                            })?);
                        }
                    }
                    Result::Ok((session, scopes, jobs, detail, receipt, saved, checked))
                })
                .await;
            this.update(cx, |this, cx| {
                this.busy = false;
                if this.current(cx) {
                    match result {
                        Ok((session, scopes, jobs, detail, receipt, saved, checked)) => {
                            this.session = session;
                            this.jobs = jobs;
                            this.saved = saved;
                            if let Some((id, verified, message)) = checked.filter(|(id,_,_)|this.saved.contains(id)) {
                                this.checked = Some((id,verified));
                                this.message = Some(message);
                            }
                            let refused = matches!(action, Action::Confirm) && receipt.is_none();
                            if let Some(mut old) = previous
                                && let Some(new) = &detail
                                && old.job_id == new.job_id
                                && (refreshing || refused)
                            {
                                if !refused && unchanged(&old, new) {
                                    this.editors = editors;
                                } else if refused || !editors.is_empty() && !old.stale {
                                    old.stale = true;
                                    old.verified = false;
                                    old.allowed_actions.clear();
                                    for editor in editors.values() {
                                        editor.update(cx, |editor, cx| {
                                            editor.set_read_only(true);
                                            cx.notify()
                                        });
                                    }
                                    this.editors = editors;
                                    this.message = Some(CHANGED);
                                    this.detail = Some(old);
                                }
                            }
                            if this.detail.is_none() {
                                this.detail = detail;
                            }
                            if let Some(scopes) = scopes {
                                this.scopes = scopes;
                                if this.scopes.is_empty() {
                                    this.message = Some("GitLab automation requires Hub 1.9")
                                }
                            }
                            if let Some(receipt) = receipt {
                                if !this.session.as_ref().zip(this.detail.as_ref()).is_some_and(
                                    |(client, job)| client.delivered(job, &receipt).is_ok(),
                                ) {
                                    this.message = Some(
                                        "Check access and refresh. Reconcile any missing receipt.",
                                    );
                                    cx.notify();
                                    return;
                                }
                                this.draft = receipt.draft;
                                this.message = Some("Request accepted. Check individual results.")
                            }
                        }
                        Err(_) => {
                            this.message =
                                Some("Check access and refresh. Reconcile any missing receipt.")
                        }
                    }
                }
                cx.notify()
            })
            .log_err()
        })
        .detach();
    }
}
fn scope_label(scope: Scope) -> &'static str {
    match scope {
        Scope::Read => "Request GitLab read access",
        Scope::Manage => "Request CI draft and stop access",
        Scope::Publish => "Request publication access",
    }
}
fn state(value: &str, cx: &App) -> String {
    let description = match value {
        "review" => "Awaiting review",
        "publishing" => "Publishing comments",
        "pending" => "Pending",
        "queued" => "Queued",
        "running" => "Running",
        "done" => "Finished",
        "skipped" => "Skipped",
        "cancelled" => "Cancelled",
        "stale" => "Out of date",
        "failed" => "Failed",
        "available" => "Available",
        "uncertain" => "Outcome unknown",
        "published" => "Published",
        "manual" => "Manual publication",
        "automatic" => "Automatic publication",
        "local" => "Local only",
        "stale_result" => "Outdated result",
        "outcome_unknown" => "Reconciliation required",
        _ => return value.to_owned(),
    };
    format!("{} ({value})", UiLanguage::label(cx, description))
}
impl Render for Tab {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let language = UiLanguage::current(cx);
        let tr = |label: &'static str| language.translate(label);
        let button = |id: String, title: &'static str, action: Action| {
            Button::new(SharedString::from(id), tr(title))
                .tab_index(0isize)
                .on_click(cx.listener(move |this, _, window, cx| this.act(action, window, cx)))
        };
        let mut body = v_flex().gap_2().w_full();
        if !self.current(cx) {
            return body.child(tr("GitLab automation requires Hub 1.9"));
        }
        if self.busy {
            return body.child(tr(if self.source.read(cx).project.read(cx).is_remote() {
                "Waiting for the remote Hub. Check the trusted SSH terminal for pending requests."
            } else {
                "Waiting for Hub or Desktop approval"
            }));
        }
        if let Some(message) = self.message {
            body = body.child(tr(message))
        }
        if let Some(draft) = &self.draft {
            let copy_only = self.source.read(cx).project.read(cx).is_remote()
                && self
                    .source
                    .read(cx)
                    .current(cx)
                    .is_ok_and(|snapshot| !snapshot.writable);
            body = body.child(draft.source.clone()).child(draft.sha.clone());
            if copy_only {
                body=body.child(tr("GitLab access is separate. To save a CI draft, first connect Tasks with tasks.write. Copy your edits before disconnecting."));
            }
            if let Some(editor) = &self.copy_editor {
                body = body.child(editor.clone());
            } else {
                body = body.child(draft.prompt.clone()).child(button(
                    "import".into(),
                    if copy_only {
                        "Edit CI draft for copying"
                    } else {
                        "Edit CI task draft"
                    },
                    Action::Import,
                ));
            }
            return body.child(button(
                "discard".into(),
                "Discard CI draft",
                Action::Discard,
            ));
        }
        if self.proposal.is_none() {
            body = body.child(button(
                "discover".into(),
                "Check Hub capabilities",
                Action::Discover,
            ));
            for scope in &self.scopes {
                body = body.child(button(
                    scope_label(*scope).into(),
                    scope_label(*scope),
                    Action::Grant(*scope),
                ));
            }
        }
        let Some(session) = &self.session else {
            return body;
        };
        let pending = self
            .detail
            .as_ref()
            .map_or(Ok(None), |job| session.outstanding(job));
        if self.proposal.is_none() {
            body = body.child(button(
                "refresh".into(),
                "Refresh GitLab results",
                Action::Refresh,
            ));
            for &id in &self.saved {
                body = body
                    .child(tr(if self.checked == Some((id, true)) {
                        "Receipt checked. Finish this record after manual review."
                    } else {
                        "Unfinished operation. It may not have been sent."
                    }))
                    .child(id.to_string())
                    .child(button(
                        format!("check-{id}"),
                        "Check receipt",
                        Action::Publication(id, false),
                    ));
                if self.checked.is_some_and(|(selected, _)| selected == id) {
                    body = body.child(button(
                        format!("finish-{id}"),
                        "Finish manual review",
                        Action::Publication(id, true),
                    ));
                }
            }
            if let Ok(Some((scope, id))) = &pending {
                body = body.child(id.to_string()).child(tr(scope_label(*scope)));
                if *scope == session.scope() {
                    body = body.child(button(
                        "recover".into(),
                        "Reconcile original request",
                        Action::Recover,
                    ));
                }
            }
            if !self.jobs.is_empty() {
                body = body.child(tr("Local list. Verify before acting."));
            }
            for (index, item) in self.jobs.iter().enumerate() {
                body = body.child(format!("{} · {}", item.url, state(&item.status, cx)));
                if item
                    .allowed_actions
                    .iter()
                    .any(|action| action == "automation.get")
                {
                    body = body.child(button(
                        format!("view-{index}"),
                        "Verify in Hub",
                        Action::View(index),
                    ));
                }
            }
        }
        let Some(job) = &self.detail else { return body };
        body = body
            .child(job.root.clone())
            .child(job.url.clone())
            .child(format!(
                "{} → {}",
                job.source_branch.as_deref().unwrap_or("—"),
                job.target_branch.as_deref().unwrap_or("—")
            ))
            .when_some(job.base_sha.as_ref(), |body, sha| {
                body.child(format!("{} · {sha}", tr("Merge base (base SHA)")))
            })
            .when_some(job.start_sha.as_ref(), |body, sha| {
                body.child(format!(
                    "{} · {sha}",
                    tr("Target at comparison (start SHA)")
                ))
            })
            .child(format!(
                "{} · {}",
                if job.verified && !job.stale {
                    tr("Verified head SHA")
                } else {
                    tr("Recorded head SHA")
                },
                job.head_sha
            ))
            .when(job.kind == "failed_pipeline", |body| {
                body.when_some(job.version.split_once(':'), |body, (_, time)| {
                    body.child(format!("{} · {time}", tr("Pipeline updated")))
                })
            })
            .child(format!(
                "{} · {} · {} · {}",
                state(&job.status, cx),
                state(&job.policy, cx),
                tr("GitLab author ID"),
                job.author.as_deref().unwrap_or("—")
            ))
            .child(job.summary.clone())
            .children(job.reason.as_deref().map(|value| state(value, cx)));
        if job.stale || !job.verified {
            body = body.child(tr("Stale or unverified. Read only."))
        }
        let writable = matches!(pending, Ok(None));
        let publish = writable && permitted(session.scope(), job, "automation.publish");
        for f in &job.findings {
            let mut text = &f.body;
            if let Some(plan) = &self.proposal {
                if let Choice::Publish(edits) = plan.choice() {
                    let Some(edit) = edits.iter().find(|edit| edit.index == f.index) else {
                        continue;
                    };
                    text = &edit.body;
                } else {
                    continue;
                }
            }
            body = body.child(format!("#{} · {}", f.index, state(&f.state, cx)));
            if let Some(position) = &f.position {
                let line = |n: Option<u32>| n.map(|n| n.to_string()).unwrap_or_else(|| "—".into());
                body = body.child(format!(
                    "{} {}:{}\n{} {}:{}",
                    tr("Old side"),
                    position.old_path,
                    line(position.old_line),
                    tr("New side"),
                    position.new_path,
                    line(position.new_line)
                ));
            } else {
                body = body.child(tr("General comment"))
            }
            body = body.child(text.clone()).children(f.url.clone());
            if job.stale
                && let Some(editor) = self.editors.get(&f.index)
            {
                body = body
                    .child(tr("Local edit for the previous version"))
                    .child(editor.clone());
            }
            if self.proposal.is_none()
                && publish
                && matches!(f.state.as_str(), "available" | "failed")
            {
                let editor = self.editors.get(&f.index);
                body = body
                    .child(button(
                        format!("select-{}", f.index),
                        if editor.is_some() {
                            "Remove from selection"
                        } else {
                            "Select and edit"
                        },
                        Action::Select(f.index),
                    ))
                    .children(editor.cloned());
            }
        }
        if let Some(plan) = &self.proposal {
            let label = match plan.choice() {
                Choice::Publish(_) => "Confirm publication",
                Choice::Draft => "Prepare CI draft only",
                Choice::Stop => "Confirm stop",
            };
            return body
                .child(button("cancel".into(), "Cancel", Action::Back))
                .child(button("confirm".into(), label, Action::Confirm));
        }
        if publish && !self.editors.is_empty() {
            body = body.child(button(
                "review".into(),
                "Review selected comments",
                Action::Review,
            ));
        }
        if writable && permitted(session.scope(), job, "automation.stop") {
            body = body.child(button("stop".into(), "Stop GitLab job", Action::Stop));
        }
        if writable && permitted(session.scope(), job, "automation.create_task") {
            if self.source.read(cx).project.read(cx).is_remote()
                && self
                    .source
                    .read(cx)
                    .current(cx)
                    .is_ok_and(|snapshot| !snapshot.writable)
            {
                body=body.child(tr("GitLab access is separate. To save a CI draft, first connect Tasks with tasks.write. Copy your edits before disconnecting."));
            }
            body = body.child(button(
                "draft".into(),
                "Preview CI draft request",
                Action::Draft,
            ));
        }
        body
    }
}
