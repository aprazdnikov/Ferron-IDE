use super::{Action, Attempt, Card, Draft, Plan, Preview, Project, Section, TestClient};
use std::collections::HashMap;
use uuid::Uuid;

pub(super) type Fault = &'static str;
pub(super) const STALE: Fault = "Task changed. Refresh the draft";
pub(super) const LONG: Fault = "Instructions exceed 16,384 UTF-8 bytes";
pub(super) const LIMIT: Fault = "Attempt limit reached (32)";
pub(super) const DENIED: Fault = "Task action unavailable";
pub(super) const EXPIRED: Fault = "Preview expired. Preview again";
pub(super) const BLOCKED: Fault = "Launch not permitted by plan";
const LOST: Fault = "Response lost. Check operation";
const UNKNOWN: Fault = "Outcome unknown. Verify manually";
const CONFLICT: Fault = "Operation conflict. Verify manually";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Options {
    pub model: String,
    pub mode: String,
    pub effort: String,
}

impl Options {
    pub(super) fn preset() -> Self {
        Self {
            model: "scripted".into(),
            mode: "offline".into(),
            effort: "high".into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Change {
    Queue(super::queues::Review),
    Create(Draft),
    Prompt(u32, u64, String),
    Settings(u32, u64, Options),
    Launch(Plan),
}

pub(super) struct Pending {
    id: Uuid,
    change: Change,
    draft: Option<Draft>,
}

#[derive(Default)]
pub(super) struct Transport {
    pub(super) queues: super::queues::Queues,
    pub(super) plan: Option<Plan>,
    receipts: HashMap<Uuid, (Change, u32)>,
    calls: Vec<(&'static str, Uuid)>,
    pub(super) lose_reply: bool,
    fail_next: bool,
    instructions: HashMap<(u32, u32), String>,
}

impl Transport {
    pub(super) fn preview(
        &self,
        card: &Card,
        request: Preview,
        sequence: u64,
        rules_revision: u64,
    ) -> Plan {
        Plan {
            preview_id: format!("preview-{sequence}"),
            rules_revision,
            allowed_actions: if card.preview_actions.contains(&request.action.method()) {
                match request.action {
                    Action::Start => &["tasks.start"],
                    Action::Resume { .. } => &["tasks.resume"],
                    Action::Retry { .. } => &["tasks.retry"],
                }
            } else {
                &[]
            },
            wait_reason: (card.wait_reason == Some("Working copy busy"))
                .then_some("workspace_busy"),
            occupied_by: None,
            options: card.options.clone(),
            prompt: match &request.action {
                Action::Start => card.prompt.clone(),
                Action::Resume { instructions } => instructions.clone(),
                Action::Retry { run, instructions } => instructions
                    .as_ref()
                    .or_else(|| self.instructions.get(&(card.id, *run)))
                    .unwrap_or(&card.prompt)
                    .clone(),
            },
            request,
        }
    }

    fn get(&mut self, operation: Uuid) -> Result<u32, Fault> {
        self.calls.push(("operations.get", operation));
        self.receipts
            .get(&operation)
            .map(|(_, id)| *id)
            .ok_or(UNKNOWN)
    }

    fn write(
        &mut self,
        cards: &mut Vec<Card>,
        operation: Uuid,
        change: Change,
    ) -> Result<u32, Fault> {
        let method = match &change {
            Change::Queue(review) => review.change.method(),
            Change::Create(_) => "tasks.create",
            Change::Settings(..) | Change::Prompt(..) => "tasks.edit",
            Change::Launch(plan) => plan.request.action.method(),
        };
        self.calls.push((method, operation));
        if let Some((previous, id)) = self.receipts.get(&operation) {
            return if *previous == change {
                Ok(*id)
            } else {
                Err(CONFLICT)
            };
        }
        let id = match &change {
            Change::Queue(review) => {
                let card =
                    Self::target(cards, review.task, review.revision, review.change.method())?;
                self.queues.apply(card, review)?;
                card.id
            }
            Change::Create(draft) => {
                draft.validate()?;
                let id = cards.iter().map(|card| card.id).max().unwrap_or_default() + 1;
                cards.push(Card {
                    id,
                    title: draft.title.clone(),
                    prompt: draft.prompt.clone(),
                    options: Options::default(),
                    revision: 1,
                    section: Section::Attention,
                    archived: false,
                    wait_reason: None,
                    attempts: vec![],
                    allowed_actions: vec!["tasks.edit", "tasks.preview"],
                    preview_actions: &["tasks.start"],
                });
                id
            }
            Change::Prompt(id, revision, _) | Change::Settings(id, revision, _) => {
                let card = Self::target(cards, *id, *revision, "tasks.edit")?;
                if !self.queues.accepts_task_changes(card.id, card.section) {
                    return Err(DENIED);
                }
                if let Change::Settings(_, _, options) = &change {
                    card.options = options.clone();
                } else if let Change::Prompt(_, _, text) = &change {
                    if !card.attempts.is_empty() {
                        return Err("Original instructions are locked");
                    }
                    card.prompt = text.clone();
                }
                card.revision += 1;
                *id
            }
            Change::Launch(plan) => {
                if self.plan.as_ref() != Some(plan) {
                    return Err(EXPIRED);
                }
                let request = &plan.request;
                let card = Self::target(
                    cards,
                    request.task_id,
                    request.expected_revision,
                    "tasks.preview",
                )?;
                if !self.queues.accepts_task_changes(card.id, card.section) {
                    return Err(DENIED);
                }
                if plan.wait_reason.is_some() || !card.preview_actions.contains(&method) {
                    return Err(BLOCKED);
                }
                if card.attempts.len() >= 32 {
                    return Err(LIMIT);
                }
                let last = card.attempts.iter().max_by_key(|attempt| attempt.run);
                let next = last.map_or(1, |attempt| attempt.run + 1);
                let step = match &request.action {
                    Action::Start => 1,
                    Action::Resume { .. } => {
                        card.attempts
                            .iter()
                            .map(|attempt| attempt.step)
                            .max()
                            .ok_or(STALE)?
                            + 1
                    }
                    Action::Retry { run, .. } => {
                        card.attempts
                            .iter()
                            .find(|attempt| attempt.run == *run)
                            .ok_or(STALE)?
                            .step
                    }
                };
                self.instructions
                    .insert((card.id, next), plan.prompt.clone());
                let failed = std::mem::take(&mut self.fail_next);
                card.attempts.push(Attempt {
                    run: next,
                    step,
                    state: if failed { "Failed" } else { "Completed" },
                });
                card.section = if failed {
                    Section::History
                } else {
                    Section::Ready
                };
                card.preview_actions = &["tasks.retry", "tasks.resume"];
                if card.attempts.len() == 32 {
                    card.allowed_actions
                        .retain(|method| *method != "tasks.preview");
                }
                card.wait_reason = None;
                self.queues.refresh(card);
                card.revision += 2;
                card.id
            }
        };
        self.plan = None;
        self.receipts.insert(operation, (change, id));
        if std::mem::take(&mut self.lose_reply) {
            return Err(LOST);
        }
        Ok(id)
    }

    fn target<'a>(
        cards: &'a mut [Card],
        id: u32,
        revision: u64,
        method: &str,
    ) -> Result<&'a mut Card, Fault> {
        let card = cards
            .iter_mut()
            .find(|card| card.id == id && !card.archived)
            .ok_or(DENIED)?;
        if card.revision != revision {
            return Err(STALE);
        }
        if !card.allowed_actions.contains(&method) {
            return Err(DENIED);
        }
        Ok(card)
    }
}

impl Project {
    fn confirmed(&mut self, operation: Uuid, id: u32) -> Result<u32, Fault> {
        let pending = self.pending.as_ref().ok_or(UNKNOWN)?;
        if pending.id != operation {
            return Err(CONFLICT);
        }
        match &pending.change {
            Change::Queue(_) => {}
            Change::Create(draft) => {
                if self.drafts.get(&None) == Some(draft) {
                    self.drafts.remove(&None);
                }
            }
            Change::Launch(_) => {
                if self.drafts.get(&Some(id)) == pending.draft.as_ref() {
                    self.drafts.remove(&Some(id));
                    self.revisions.remove(&id);
                }
            }
            Change::Prompt(_, revision, _) | Change::Settings(_, revision, _) => {
                self.revisions.insert(id, revision + 1);
            }
        }
        self.pending = None;
        Ok(id)
    }
}

impl TestClient {
    pub(super) fn revision(&self, id: u32) -> Result<u64, Fault> {
        if self
            .project()
            .is_some_and(|project| project.pending.is_some())
        {
            return Err(LOST);
        }
        let revision = self.card(id).ok_or(DENIED)?.revision;
        if self
            .project()
            .and_then(|project| project.revisions.get(&id))
            .is_some_and(|base| *base != revision)
        {
            return Err(STALE);
        }
        Ok(revision)
    }

    pub(super) fn send(&mut self, change: Change) -> Result<u32, Fault> {
        if !self.allowed(None) {
            return Err(DENIED);
        }
        self.plan = None;
        let project = self.project_mut().ok_or(DENIED)?;
        if project.pending.is_some() {
            return Err(LOST);
        }
        let operation = Uuid::new_v4();
        let draft = match &change {
            Change::Launch(plan) => project.drafts.get(&Some(plan.request.task_id)).cloned(),
            _ => None,
        };
        project.pending = Some(Pending {
            id: operation,
            change: change.clone(),
            draft,
        });
        match project.server.write(&mut project.cards, operation, change) {
            Ok(id) => project.confirmed(operation, id),
            Err(error) => {
                if !matches!(error, LOST | UNKNOWN | CONFLICT) {
                    project.pending = None;
                }
                Err(error)
            }
        }
    }

    pub(super) fn reconcile(&mut self) -> Result<u32, Fault> {
        if !self.allowed(None) {
            return Err(DENIED);
        }
        let project = self.project_mut().ok_or(DENIED)?;
        let operation = project.pending.as_ref().ok_or(UNKNOWN)?.id;
        let id = project.server.get(operation)?;
        project.confirmed(operation, id)
    }

    pub(super) fn create(&mut self) -> Result<u32, Fault> {
        self.send(Change::Create(self.draft(None).ok_or(DENIED)?.clone()))
    }

    pub(super) fn save_prompt(&mut self, id: u32) -> Result<u32, Fault> {
        if !self.can_edit(id) {
            return Err(DENIED);
        }
        let draft = self.draft(Some(id)).ok_or(DENIED)?;
        draft.validate()?;
        self.send(Change::Prompt(id, self.revision(id)?, draft.prompt.clone()))
    }

    pub(super) fn settings(&mut self, id: u32, options: Options) -> Result<u32, Fault> {
        if !self.can_edit(id) {
            return Err(DENIED);
        }
        self.send(Change::Settings(id, self.revision(id)?, options))
    }

    pub(super) fn launch(&mut self, id: u32) -> Result<u32, Fault> {
        let plan = self.checked_plan(id)?;
        if plan.wait_reason.is_some() {
            return Err(BLOCKED);
        }
        self.send(Change::Launch(plan.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::task::Access;

    fn draft(text: &str) -> Draft {
        Draft {
            title: "Example".into(),
            prompt: text.into(),
            source_run: None,
        }
    }

    #[test]
    fn pending_messages_exclude_settings_and_launch_until_removed() -> Result<(), Fault> {
        use super::super::queues::Mutation;
        let mut client = TestClient::new();
        client.save_local(None, draft("Example"));
        let id = client.create()?;
        client.save_local(Some(id), draft("Example"));
        client.preview(id)?;
        client.launch(id)?;
        let append = client.queue_review(id, Mutation::Append("Next".into()))?;
        client.confirm_queue(append)?;
        assert_eq!(
            client.card(id).ok_or(DENIED)?.allowed_actions,
            [
                "messages.list",
                "messages.enqueue",
                "messages.edit",
                "messages.remove"
            ]
        );
        assert_eq!(client.settings(id, Options::default()), Err(DENIED));
        assert!(!client.allowed(Some(id)));
        let project = client.project_mut().ok_or(DENIED)?;
        let card = project
            .cards
            .iter_mut()
            .find(|card| card.id == id)
            .ok_or(DENIED)?;
        project
            .server
            .queues
            .messages
            .get_mut(&id)
            .ok_or(DENIED)?
            .paused = true;
        project.server.queues.refresh(card);
        assert!(card.allowed_actions.contains(&"messages.resume"));
        card.allowed_actions.push("tasks.edit");
        let revision = card.revision;
        assert_eq!(
            project.server.write(
                &mut project.cards,
                Uuid::new_v4(),
                Change::Settings(id, revision, Options::default())
            ),
            Err(DENIED)
        );
        let remove = client.queue_review(id, Mutation::Remove(0))?;
        client.confirm_queue(remove)?;
        client.settings(id, Options::default())?;
        assert!(client.allowed(Some(id)));
        Ok(())
    }

    #[test]
    fn full_cycle_preserves_original_and_selected_step() -> Result<(), Fault> {
        let mut client = TestClient::new();
        client.save_local(None, draft("First"));
        let id = client.create()?;
        client.save_local(Some(id), draft("Original"));
        client.save_prompt(id)?;
        client.preview(id)?;
        client.project_mut().ok_or(DENIED)?.server.fail_next = true;
        client.launch(id)?;
        let card = client.card(id).ok_or(DENIED)?;
        assert_eq!(
            card.allowed_actions,
            [
                "tasks.edit",
                "tasks.preview",
                "queue.enqueue",
                "messages.list",
                "messages.enqueue"
            ]
        );
        client.save_local(
            Some(id),
            Draft {
                source_run: Some(1),
                ..draft("Replacement")
            },
        );
        assert_eq!(
            client.save_prompt(id),
            Err("Original instructions are locked")
        );
        client.settings(id, Options::preset())?;
        client.preview(id)?;
        assert_eq!(
            client.current_plan(id).ok_or(EXPIRED)?.options,
            Options::preset()
        );
        client.project_mut().ok_or(DENIED)?.server.fail_next = true;
        client.launch(id)?;
        client.save_local(
            Some(id),
            Draft {
                source_run: Some(1),
                ..draft("")
            },
        );
        client.preview(id)?;
        client.launch(id)?;
        client.save_local(Some(id), draft(" "));
        assert_eq!(client.preview(id), Err("Enter continuation instructions"));
        client.save_local(Some(id), draft("Continue"));
        client.preview(id)?;
        client.launch(id)?;
        let card = client.card(id).ok_or(DENIED)?;
        assert_eq!(card.prompt, "Original");
        assert_eq!(
            card.attempts
                .iter()
                .map(|attempt| attempt.step)
                .collect::<Vec<_>>(),
            [1, 1, 1, 2]
        );
        let server = &client.project().ok_or(DENIED)?.server;
        for (run, text) in [
            (1, "Original"),
            (2, "Replacement"),
            (3, "Original"),
            (4, "Continue"),
        ] {
            assert_eq!(
                server.instructions.get(&(id, run)).map(String::as_str),
                Some(text)
            );
        }
        Ok(())
    }

    #[test]
    fn lost_launch_reconciles_in_original_project_only() -> Result<(), Fault> {
        let mut client = TestClient::new();
        client.save_local(None, draft("First"));
        let id = client.create()?;
        client.save_local(Some(id), draft("First"));
        client.preview(id)?;
        client.project_mut().ok_or(DENIED)?.server.lose_reply = true;
        assert_eq!(client.launch(id), Err(LOST));
        let operation = client
            .project()
            .and_then(|project| project.pending.as_ref().map(|pending| pending.id))
            .ok_or(UNKNOWN)?;
        client.set_access(Access::Offline);
        client.save_local(Some(id), draft("Changed offline"));
        assert_eq!(client.reconcile(), Err(DENIED));
        client.select("p2");
        assert_eq!(client.reconcile(), Err(UNKNOWN));
        client.set_access(Access::Revoked);
        client.select("p1");
        client.set_access(Access::Online);
        client.project_mut().ok_or(DENIED)?.subscribed = false;
        assert_eq!(client.reconcile(), Err(DENIED));
        client.project_mut().ok_or(DENIED)?.subscribed = true;
        assert_eq!(client.settings(id, Options::default()), Err(LOST));
        assert_eq!(client.reconcile()?, id);
        assert_eq!(client.draft(Some(id)), Some(&draft("Changed offline")));
        let server = &client.project().ok_or(DENIED)?.server;
        assert_eq!(
            server.calls.get(1..),
            Some([("tasks.start", operation), ("operations.get", operation)].as_slice())
        );
        assert_eq!(client.card(id).ok_or(DENIED)?.attempts.len(), 1);
        Ok(())
    }

    #[test]
    fn unknown_and_conflict_do_not_resend() -> Result<(), Fault> {
        let mut client = TestClient::new();
        client.save_local(None, draft("First"));
        client.project_mut().ok_or(DENIED)?.server.lose_reply = true;
        assert_eq!(client.create(), Err(LOST));
        let project = client.project_mut().ok_or(DENIED)?;
        let operation = project.pending.as_ref().ok_or(UNKNOWN)?.id;
        assert_eq!(
            project.server.write(
                &mut project.cards,
                operation,
                Change::Create(draft("Other"))
            ),
            Err(CONFLICT)
        );
        project.server.receipts.clear();
        assert_eq!(client.reconcile(), Err(UNKNOWN));
        assert_eq!(client.create(), Err(LOST));
        assert_eq!(
            client
                .project()
                .ok_or(DENIED)?
                .pending
                .as_ref()
                .map(|pending| pending.id),
            Some(operation)
        );
        client.set_access(Access::Revoked);
        assert_eq!(client.reconcile(), Err(DENIED));
        assert!(client.project().ok_or(DENIED)?.pending.is_none());
        Ok(())
    }

    #[test]
    fn busy_without_owner_and_stale_plans_cannot_launch() -> Result<(), Fault> {
        let mut client = TestClient::new();
        assert!(!client.allowed(Some(3)));
        let review = client.queue_review(3, super::super::queues::Mutation::Dequeue)?;
        client.confirm_queue(review)?;
        client.save_local(
            Some(3),
            Draft {
                title: "Run checks".into(),
                ..draft("Run checks")
            },
        );
        client.preview(3)?;
        let plan = client.current_plan(3).ok_or(EXPIRED)?;
        assert_eq!(plan.wait_reason, Some("workspace_busy"));
        assert!(plan.occupied_by.is_none() && plan.allowed_actions.is_empty());
        assert_eq!(client.launch(3), Err(BLOCKED));
        client.save_local(None, draft("First"));
        let id = client.create()?;
        client.save_local(Some(id), draft("First"));
        client.preview(id)?;
        client.plan.as_mut().ok_or(EXPIRED)?.preview_id.push('x');
        assert_eq!(client.launch(id), Err(EXPIRED));
        client.preview(id)?;
        client.rules_revision += 1;
        assert_eq!(client.launch(id), Err("Rules changed. Preview again"));
        client.preview(id)?;
        client
            .project_mut()
            .ok_or(DENIED)?
            .cards
            .last_mut()
            .ok_or(DENIED)?
            .revision += 1;
        assert_eq!(client.launch(id), Err(STALE));
        assert_eq!(client.save_prompt(id), Err(STALE));
        assert_eq!(client.draft(Some(id)), Some(&draft("First")));
        Ok(())
    }

    #[test]
    fn thirty_two_attempts_leave_only_settings() -> Result<(), Fault> {
        let mut client = TestClient::new();
        client.save_local(None, draft("First"));
        let id = client.create()?;
        for _ in 0..32 {
            client.save_local(Some(id), draft("First"));
            client.preview(id)?;
            client.launch(id)?;
        }
        assert_eq!(
            client.card(id).ok_or(DENIED)?.allowed_actions,
            ["tasks.edit", "messages.list"]
        );
        client.settings(id, Options::preset())?;
        assert_eq!(client.preview(id), Err(LIMIT));
        assert_eq!(client.launch(id), Err(LIMIT));
        Ok(())
    }

    #[test]
    fn retry_reuses_confirmed_replacement_and_invalidates_source() -> Result<(), Fault> {
        let mut client = TestClient::new();
        client.save_local(None, draft("Original"));
        let id = client.create()?;
        for (run, text) in [(None, "Original"), (Some(1), "Replacement")] {
            client.save_local(
                Some(id),
                Draft {
                    source_run: run,
                    ..draft(text)
                },
            );
            client.preview(id)?;
            client.project_mut().ok_or(DENIED)?.server.fail_next = true;
            client.launch(id)?;
        }
        for (run, text) in [(1, "Original"), (2, "Replacement")] {
            client.save_local(
                Some(id),
                Draft {
                    source_run: Some(run),
                    ..draft("")
                },
            );
            assert!(client.current_plan(id).is_none());
            client.preview(id)?;
            assert_eq!(client.checked_plan(id)?.prompt, text);
        }
        client.launch(id)?;
        assert_eq!(
            client
                .project()
                .ok_or(DENIED)?
                .server
                .instructions
                .get(&(id, 3))
                .map(String::as_str),
            Some("Replacement")
        );
        Ok(())
    }

    #[test]
    fn both_actions_and_nonconsecutive_steps() -> Result<(), Fault> {
        let mut client = TestClient::new();
        client.save_local(None, draft("Original"));
        let id = client.create()?;
        client.save_local(Some(id), draft("Original"));
        client.preview(id)?;
        client.launch(id)?;
        for (source, failed) in [(None, true), (Some(1), false), (None, false)] {
            for choice in [Some(1), None, source] {
                client.save_local(
                    Some(id),
                    Draft {
                        source_run: choice,
                        ..draft("Next")
                    },
                );
                client.preview(id)?;
                let method = if choice.is_some() {
                    "tasks.retry"
                } else {
                    "tasks.resume"
                };
                assert_eq!(client.checked_plan(id)?.allowed_actions, [method]);
            }
            client.project_mut().ok_or(DENIED)?.server.fail_next = failed;
            client.launch(id)?;
        }
        assert_eq!(
            client
                .card(id)
                .ok_or(DENIED)?
                .attempts
                .iter()
                .map(|attempt| attempt.step)
                .collect::<Vec<_>>(),
            [1, 2, 1, 3]
        );
        client
            .project_mut()
            .ok_or(DENIED)?
            .cards
            .last_mut()
            .ok_or(DENIED)?
            .preview_actions = &["tasks.retry"];
        client.save_local(Some(id), draft("Next"));
        assert_eq!(client.preview(id), Err(BLOCKED));
        client.select("p2");
        assert!(client.launch(id).is_err());
        Ok(())
    }
}
