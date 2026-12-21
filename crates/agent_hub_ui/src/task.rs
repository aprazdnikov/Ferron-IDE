use std::collections::HashMap;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Section {
    Attention,
    Running,
    Queue,
    Ready,
    History,
}

#[derive(Clone, Copy)]
struct Attempt {
    run: u32,
    step: u32,
    state: &'static str,
}

mod context;
mod queues;
mod transport;
use transport::*;

struct Card {
    options: Options,
    id: u32,
    title: String,
    prompt: String,
    revision: u64,
    section: Section,
    archived: bool,
    wait_reason: Option<&'static str>,
    attempts: Vec<Attempt>,
    allowed_actions: Vec<&'static str>,
    preview_actions: &'static [&'static str],
}

#[derive(Clone, PartialEq, Eq, Debug)]
struct Draft {
    title: String,
    prompt: String,
    source_run: Option<u32>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Access {
    Online,
    Offline,
    Revoked,
}

struct Project {
    #[cfg(feature = "test-client")]
    supports_context: bool,
    server: Transport,
    subscribed: bool,
    revisions: HashMap<u32, u64>,
    pending: Option<Pending>,
    id: &'static str,
    path: &'static str,
    cards: Vec<Card>,
    access: Access,
    write_consent: bool,
    drafts: HashMap<Option<u32>, Draft>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Action {
    Start,
    Retry {
        run: u32,
        instructions: Option<String>,
    },
    Resume {
        instructions: String,
    },
}

impl Action {
    fn method(&self) -> &'static str {
        match self {
            Self::Start => "tasks.start",
            Self::Retry { .. } => "tasks.retry",
            Self::Resume { .. } => "tasks.resume",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Preview {
    project_id: &'static str,
    task_id: u32,
    expected_revision: u64,
    action: Action,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Plan {
    options: Options,
    wait_reason: Option<&'static str>,
    occupied_by: Option<u32>,
    request: Preview,
    preview_id: String,
    rules_revision: u64,
    allowed_actions: &'static [&'static str],
    prompt: String,
}

struct TestClient {
    projects: Vec<Project>,
    project_id: &'static str,
    capabilities: Vec<&'static str>,
    plan: Option<Plan>,
    rules_revision: u64,
    next_preview: u64,
}

impl TestClient {
    fn fixtures() -> Vec<Project> {
        let project = |id, path, title: &str| Project {
            #[cfg(feature = "test-client")]
            supports_context: id == "p1",
            id,
            path,
            access: Access::Online,
            write_consent: true,
            subscribed: true,
            revisions: HashMap::new(),
            pending: None,
            server: Transport::default(),
            drafts: HashMap::new(),
            cards: vec![
                Card {
                    options: Options::default(),
                    id: 1,
                    preview_actions: &["tasks.start"],
                    title: title.into(),
                    prompt: "Edit sample".into(),
                    revision: 2,
                    section: Section::Attention,
                    archived: false,
                    wait_reason: Some("Awaiting review"),
                    attempts: vec![],
                    allowed_actions: vec!["tasks.edit", "tasks.preview", "queue.enqueue"],
                },
                Card {
                    options: Options::default(),
                    id: 2,
                    preview_actions: &[],
                    title: "Build index".into(),
                    prompt: "Build index".into(),
                    revision: 3,
                    section: Section::Running,
                    archived: false,
                    wait_reason: None,
                    attempts: vec![Attempt {
                        run: 1,
                        step: 1,
                        state: "Running",
                    }],
                    allowed_actions: vec![
                        "messages.list",
                        "messages.enqueue",
                        "messages.move",
                        "messages.remove",
                        "messages.edit",
                    ],
                },
                Card {
                    options: Options::default(),
                    id: 3,
                    preview_actions: &[],
                    title: "Run checks".into(),
                    prompt: "Run checks".into(),
                    revision: 1,
                    section: Section::Queue,
                    archived: false,
                    wait_reason: Some("Working copy busy"),
                    attempts: vec![],
                    allowed_actions: vec!["queue.dequeue"],
                },
                Card {
                    options: Options::default(),
                    id: 4,
                    preview_actions: &["tasks.retry", "tasks.resume"],
                    title: "Review changes".into(),
                    prompt: "Review changes".into(),
                    revision: 8,
                    section: Section::Ready,
                    archived: false,
                    wait_reason: None,
                    attempts: vec![
                        Attempt {
                            run: 1,
                            step: 1,
                            state: "Failed",
                        },
                        Attempt {
                            run: 2,
                            step: 1,
                            state: "Completed",
                        },
                        Attempt {
                            run: 3,
                            step: 2,
                            state: "Completed",
                        },
                    ],
                    allowed_actions: vec!["tasks.edit", "tasks.preview"],
                },
                Card {
                    options: Options::default(),
                    id: 5,
                    preview_actions: &["tasks.retry", "tasks.resume"],
                    title: "Check schema".into(),
                    prompt: "Check schema".into(),
                    revision: 4,
                    section: Section::History,
                    archived: false,
                    wait_reason: None,
                    attempts: vec![
                        Attempt {
                            run: 1,
                            step: 1,
                            state: "Failed",
                        },
                        Attempt {
                            run: 2,
                            step: 1,
                            state: "Interrupted",
                        },
                    ],
                    allowed_actions: vec!["tasks.edit", "tasks.preview"],
                },
                Card {
                    options: Options::default(),
                    id: 6,
                    preview_actions: &[],
                    title: "Legacy report".into(),
                    prompt: "Legacy report".into(),
                    revision: 5,
                    section: Section::History,
                    archived: true,
                    wait_reason: None,
                    attempts: vec![Attempt {
                        run: 1,
                        step: 1,
                        state: "Completed",
                    }],
                    allowed_actions: vec![],
                },
                Card {
                    options: Options::default(),
                    id: 7,
                    preview_actions: &[],
                    title: "Paused checks".into(),
                    prompt: "Paused checks".into(),
                    revision: 3,
                    section: Section::History,
                    archived: false,
                    wait_reason: None,
                    attempts: vec![Attempt {
                        run: 1,
                        step: 1,
                        state: "Interrupted",
                    }],
                    allowed_actions: vec![
                        "messages.list",
                        "messages.enqueue",
                        "messages.move",
                        "messages.remove",
                        "messages.edit",
                        "messages.resume",
                    ],
                },
            ],
        };
        vec![
            project("p1", "/A/demo", "Edit"),
            project("p2", "/B/demo", "Documentation"),
        ]
    }

    fn new() -> Self {
        Self {
            projects: Self::fixtures(),
            project_id: "p1",
            capabilities: vec!["tasks.read", "tasks.write", "messages"],
            plan: None,
            rules_revision: 0,
            next_preview: 0,
        }
    }

    fn project_mut(&mut self) -> Option<&mut Project> {
        self.projects
            .iter_mut()
            .find(|project| project.id == self.project_id)
    }

    fn access(&self) -> Access {
        self.project()
            .map_or(Access::Revoked, |project| project.access)
    }

    fn set_access(&mut self, access: Access) {
        self.plan = None;
        if let Some(project) = self.project_mut() {
            if project.access == Access::Revoked {
                return;
            }
            project.access = access;
            project.subscribed = access == Access::Online;
            if access == Access::Revoked {
                project.write_consent = false;
                project.cards.clear();
                project.revisions.clear();
                project.pending = None;
                project.server = Transport::default();
                project.drafts.clear();
            }
        }
    }

    fn grant(&mut self) {
        if let Some(project) = self.project_mut()
            && project.access == Access::Revoked
            && let Some(fresh) = Self::fixtures()
                .into_iter()
                .find(|candidate| candidate.id == project.id)
        {
            *project = fresh;
        }
    }

    fn project(&self) -> Option<&Project> {
        self.projects
            .iter()
            .find(|project| project.id == self.project_id)
    }

    fn select(&mut self, id: &'static str) {
        if self.projects.iter().any(|project| project.id == id) {
            self.project_id = id;
            self.plan = None;
        }
    }

    fn visible(&self, query: &str, archive: bool) -> Vec<&Card> {
        if self.access() != Access::Online || !self.capabilities.contains(&"tasks.read") {
            return Vec::new();
        }
        let query = query.trim().to_lowercase();
        self.project()
            .into_iter()
            .flat_map(|project| &project.cards)
            .filter(|card| {
                card.archived == archive
                    && format!("#{} {}", card.id, card.title.to_lowercase()).contains(&query)
            })
            .collect()
    }

    fn card(&self, id: u32) -> Option<&Card> {
        self.project()?
            .cards
            .iter()
            .find(|card| card.id == id && !card.archived)
    }

    fn allowed(&self, task: Option<u32>) -> bool {
        self.access() == Access::Online
            && self
                .project()
                .is_some_and(|project| project.write_consent && project.subscribed)
            && ["tasks.read", "tasks.write"]
                .iter()
                .all(|capability| self.capabilities.contains(capability))
            && task.is_none_or(|id| {
                self.card(id)
                    .is_some_and(|card| card.allowed_actions.contains(&"tasks.preview"))
            })
    }

    fn draft(&self, task: Option<u32>) -> Option<&Draft> {
        self.project()?.drafts.get(&task)
    }

    fn save_local(&mut self, task: Option<u32>, draft: Draft) {
        if let Some(project) = self.project_mut()
            && project.access != Access::Revoked
        {
            if let Some(id) = task
                && let Some(card) = project.cards.iter().find(|card| card.id == id)
            {
                project.revisions.entry(id).or_insert(card.revision);
            }
            project.drafts.insert(task, draft);
            self.plan = None;
        }
    }

    fn can_edit(&self, id: u32) -> bool {
        self.allowed(None)
            && self
                .card(id)
                .is_some_and(|card| card.allowed_actions.contains(&"tasks.edit"))
    }

    fn request(&self, id: u32) -> Result<Preview, Fault> {
        let card = self.card(id).ok_or(DENIED)?;
        if card.attempts.len() >= 32 {
            return Err(LIMIT);
        }
        if !self.allowed(Some(id)) {
            return Err(DENIED);
        }
        let draft = self.draft(Some(id)).ok_or(DENIED)?;
        let expected_revision = self.revision(id)?;
        if draft.title != card.title {
            return Err(STALE);
        }
        if draft.prompt.len() > 16384 {
            return Err(LONG);
        }
        let action = match (card.attempts.is_empty(), draft.source_run) {
            (false, Some(_)) => {
                let run = draft
                    .source_run
                    .filter(|run| card.attempts.iter().any(|attempt| attempt.run == *run))
                    .ok_or("Choose a source attempt")?;
                Action::Retry {
                    run,
                    instructions: (!draft.prompt.trim().is_empty()).then(|| draft.prompt.clone()),
                }
            }
            (false, None) => {
                if draft.prompt.trim().is_empty() {
                    return Err("Enter continuation instructions");
                }
                Action::Resume {
                    instructions: draft.prompt.clone(),
                }
            }
            (true, None) => {
                draft.validate()?;
                if draft.prompt != card.prompt {
                    return Err("Save instructions first");
                }
                Action::Start
            }
            _ => return Err(DENIED),
        };
        Ok(Preview {
            project_id: self.project_id,
            task_id: id,
            expected_revision,
            action,
        })
    }

    fn preview(&mut self, id: u32) -> Result<(), Fault> {
        self.plan = None;
        let request = self.request(id)?;
        self.next_preview += 1;
        let plan = self.project().ok_or(DENIED)?.server.preview(
            self.card(id).ok_or(DENIED)?,
            request,
            self.next_preview,
            self.rules_revision,
        );
        self.project_mut().ok_or(DENIED)?.server.plan = Some(plan.clone());
        self.plan = Some(plan);
        self.checked_plan(id).map(|_| ())
    }

    fn checked_plan(&self, id: u32) -> Result<&Plan, Fault> {
        let request = self.request(id)?;
        let plan = self.plan.as_ref().ok_or(EXPIRED)?;
        if plan.request != request || plan.preview_id.trim().is_empty() {
            return Err(EXPIRED);
        }
        if self.rules_revision != plan.rules_revision {
            return Err("Rules changed. Preview again");
        }
        if plan.wait_reason.is_none() && !plan.allowed_actions.contains(&request.action.method()) {
            return Err(BLOCKED);
        }
        Ok(plan)
    }

    fn current_plan(&self, id: u32) -> Option<&Plan> {
        self.checked_plan(id).ok()
    }
}

impl Draft {
    fn validate(&self) -> Result<(), Fault> {
        if self.title.trim().is_empty() || self.title.len() > 256 {
            return Err("Enter a title (up to 256 bytes)");
        }
        if self.prompt.trim().is_empty() {
            return Err("Enter task instructions");
        }
        if self.prompt.len() > 16384 {
            return Err(LONG);
        }
        Ok(())
    }
}

#[cfg(feature = "test-client")]
mod panel;
#[cfg(feature = "test-client")]
pub(crate) use panel::Board;

#[cfg(test)]
mod tests {
    use super::*;
    fn draft() -> Draft {
        Draft {
            title: "Edit".into(),
            prompt: "Edit sample".into(),
            source_run: None,
        }
    }
    #[test]
    fn offline_draft_preserved() {
        let mut client = TestClient::new();
        client.save_local(Some(1), draft());
        assert_eq!(client.preview(1), Ok(()));
        assert!(client.current_plan(1).is_some());
        client.set_access(Access::Offline);
        assert!(client.visible("", false).is_empty());
        assert!(!client.allowed(Some(1)));
        let mut changed = draft();
        changed.prompt.push_str(" offline");
        client.save_local(Some(1), changed.clone());
        client.set_access(Access::Online);
        assert_eq!(client.draft(Some(1)), Some(&changed));
        assert!(client.current_plan(1).is_none());
    }
    #[test]
    fn revoke_only_erases_the_selected_project() {
        let mut client = TestClient::new();
        client.save_local(Some(1), draft());
        client.save_local(None, draft());
        client.select("p2");
        let mut other = draft();
        other.title = "Documentation".into();
        other.prompt = "Private B".into();
        client.save_local(Some(1), other.clone());
        client.save_local(None, other);
        assert_eq!(client.save_prompt(1), Ok(1));
        assert_eq!(client.preview(1), Ok(()));
        assert!(client.current_plan(1).is_some());
        client.set_access(Access::Revoked);
        client.save_local(None, draft());
        assert!(client.card(1).is_none() && client.draft(None).is_none() && client.plan.is_none());
        client.select("p1");
        assert!(client.allowed(Some(1)));
        assert_eq!(client.draft(Some(1)), Some(&draft()));
        assert_eq!(client.draft(None), Some(&draft()));
        client.select("p2");
        client.set_access(Access::Online);
        assert!(!client.allowed(None));
        client.grant();
        assert!(client.allowed(Some(1)));
        assert!(client.draft(Some(1)).is_none());
        assert_eq!(
            client.card(1).map(|card| card.prompt.as_str()),
            Some("Edit sample")
        );
    }
    #[test]
    fn windows_and_same_named_projects_are_isolated() {
        let mut first = TestClient::new();
        let other = TestClient::new();
        first.save_local(Some(1), draft());
        first.select("p2");
        assert_eq!(first.project().map(|project| project.path), Some("/B/demo"));
        assert!(first.visible("Edit", false).is_empty());
        assert_eq!(first.visible("DOCUMENT", false).len(), 1);
        assert!(first.draft(Some(1)).is_none());
        first.set_access(Access::Revoked);
        assert_eq!(other.visible("edit", false).len(), 1);
        assert!(other.draft(Some(1)).is_none());
    }
    #[test]
    fn archive_sections_and_attempts() {
        let client = TestClient::new();
        assert_eq!(
            client
                .visible("", false)
                .iter()
                .map(|card| card.section)
                .collect::<Vec<_>>(),
            [
                Section::Attention,
                Section::Running,
                Section::Queue,
                Section::Ready,
                Section::History,
                Section::History
            ]
        );
        assert_eq!(client.visible("legacy", true).len(), 1);
        assert!(client.visible("legacy", false).is_empty());
        assert!(client.card(3).and_then(|card| card.wait_reason).is_some());
        let results = client
            .visible("#4", false)
            .into_iter()
            .flat_map(|card| &card.attempts)
            .map(|attempt| (attempt.step, attempt.run, attempt.state))
            .collect::<Vec<_>>();
        assert_eq!(
            results,
            [(1, 1, "Failed"), (1, 2, "Completed"), (2, 3, "Completed")]
        );
    }
    #[test]
    fn preview_honors_utf8_limit_and_withdrawn_action() {
        let mut client = TestClient::new();
        let mut input = draft();
        input.title = "Check schema".into();
        input.source_run = Some(1);
        input.prompt = "я".repeat(8192);
        client.save_local(Some(5), input.clone());
        assert_eq!(client.preview(5), Ok(()));
        assert!(client.current_plan(5).is_some());
        input.prompt.push('!');
        client.save_local(Some(5), input);
        assert_eq!(client.preview(5), Err(LONG));
        assert_eq!(
            client.draft(Some(5)).map(|draft| draft.prompt.len()),
            Some(16385)
        );
        assert!(client.current_plan(5).is_none());
        client.save_local(Some(1), draft());
        assert_eq!(client.preview(1), Ok(()));
        for card in client
            .projects
            .iter_mut()
            .flat_map(|project| &mut project.cards)
        {
            card.allowed_actions.clear();
        }
        assert!(!client.allowed(Some(1)) && client.current_plan(1).is_none());
    }

    #[test]
    fn preview_requires_consent_capability_action_and_current_revisions() {
        let mut client = TestClient::new();
        client.save_local(Some(1), draft());
        assert_eq!(client.preview(1), Ok(()));
        assert!(client.current_plan(1).is_some_and(
            |plan| plan.prompt == "Edit sample" && plan.request.expected_revision == 2
        ));
        if let Some(plan) = &mut client.plan {
            plan.preview_id.clear();
        }
        assert!(client.current_plan(1).is_none());
        assert_eq!(client.preview(1), Ok(()));
        if let Some(plan) = &mut client.plan {
            plan.allowed_actions = &["tasks.retry"];
        }
        assert!(client.current_plan(1).is_none());
        assert_eq!(client.preview(1), Ok(()));
        client.rules_revision += 1;
        assert!(client.current_plan(1).is_none());
        assert_eq!(client.preview(1), Ok(()));
        for card in client
            .projects
            .iter_mut()
            .flat_map(|project| &mut project.cards)
        {
            card.revision += 1;
        }
        assert!(client.current_plan(1).is_none());
        assert!(!client.allowed(Some(2)) && !client.allowed(Some(6)));
        if let Some(project) = client.project_mut() {
            project.write_consent = false;
        }
        assert!(!client.allowed(None));
        if let Some(project) = client.project_mut() {
            project.write_consent = true;
        }
        client
            .capabilities
            .retain(|capability| *capability != "tasks.write");
        assert!(!client.allowed(None));
    }

    #[test]
    fn local_validation_is_not_a_saved_plan() {
        let mut client = TestClient::new();
        let mut changed = draft();
        changed.prompt = "Different".into();
        assert_eq!(changed.validate(), Ok(()));
        client.save_local(None, changed.clone());
        assert!(client.plan.is_none());
        client.save_local(Some(1), changed);
        assert_eq!(client.preview(1), Err("Save instructions first"));
        assert!(client.plan.is_none());
        assert_eq!(client.save_prompt(1), Ok(1));
        assert_eq!(client.preview(1), Ok(()));
        assert!(
            client.current_plan(1).is_some_and(
                |plan| plan.request.expected_revision == 3 && plan.prompt == "Different"
            )
        );
    }

    #[test]
    fn retry_and_resume_bind_attempt_and_instructions() {
        let mut client = TestClient::new();
        for run in [1, 2, 99] {
            client.save_local(
                Some(5),
                Draft {
                    title: "Check schema".into(),
                    source_run: Some(run),
                    prompt: String::new(),
                },
            );
            assert_eq!(
                client.preview(5),
                if run == 99 {
                    Err("Choose a source attempt")
                } else {
                    Ok(())
                }
            );
            assert_eq!(
                client
                    .current_plan(5)
                    .map(|plan| plan.request.action.clone()),
                (run != 99).then_some(Action::Retry {
                    run,
                    instructions: None
                })
            );
        }
        for text in ["  ", "Next step"] {
            client.save_local(
                Some(4),
                Draft {
                    title: "Review changes".into(),
                    source_run: None,
                    prompt: text.into(),
                },
            );
            assert_eq!(
                client.preview(4),
                if text.trim().is_empty() {
                    Err("Enter continuation instructions")
                } else {
                    Ok(())
                }
            );
            assert_eq!(
                client
                    .current_plan(4)
                    .map(|plan| plan.request.action.clone()),
                (!text.trim().is_empty()).then(|| Action::Resume {
                    instructions: text.into()
                })
            );
        }
    }
}
