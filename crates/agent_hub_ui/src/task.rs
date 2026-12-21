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

struct Card {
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

struct Plan {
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
            id,
            path,
            access: Access::Online,
            write_consent: true,
            drafts: HashMap::new(),
            cards: vec![
                Card {
                    id: 1,
                    preview_actions: &["tasks.start"],
                    title: title.into(),
                    prompt: "Edit sample".into(),
                    revision: 2,
                    section: Section::Attention,
                    archived: false,
                    wait_reason: Some("Awaiting review"),
                    attempts: vec![],
                    allowed_actions: vec!["tasks.edit", "tasks.preview"],
                },
                Card {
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
                    allowed_actions: vec![],
                },
                Card {
                    id: 3,
                    preview_actions: &[],
                    title: "Run checks".into(),
                    prompt: "Run checks".into(),
                    revision: 1,
                    section: Section::Queue,
                    archived: false,
                    wait_reason: Some("Working copy busy"),
                    attempts: vec![],
                    allowed_actions: vec![],
                },
                Card {
                    id: 4,
                    preview_actions: &["tasks.resume"],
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
                    allowed_actions: vec!["tasks.preview"],
                },
                Card {
                    id: 5,
                    preview_actions: &["tasks.retry"],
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
                    allowed_actions: vec!["tasks.preview"],
                },
                Card {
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
            capabilities: vec!["tasks.read", "tasks.write"],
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
            if access == Access::Revoked {
                project.write_consent = false;
                project.cards.clear();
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
            && self.project().is_some_and(|project| project.write_consent)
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

    fn save_on_fixture(&mut self, id: u32) -> bool {
        if !self.can_edit(id) {
            return false;
        }
        self.plan = None;
        if let Some(project) = self.project_mut()
            && let Some(draft) = project.drafts.get(&Some(id))
            && draft.valid()
            && let Some(card) = project.cards.iter_mut().find(|card| card.id == id)
        {
            card.prompt = draft.prompt.clone();
            card.revision += 1;
            return true;
        }
        false
    }

    fn request(&self, id: u32) -> Option<Preview> {
        if !self.allowed(Some(id)) {
            return None;
        }
        let card = self.card(id)?;
        let draft = self.draft(Some(id))?;
        if draft.prompt.len() > 16384 || draft.title != card.title {
            return None;
        }
        let action = match card.section {
            Section::History => {
                let run = draft.source_run?;
                if !card.attempts.iter().any(|attempt| attempt.run == run) {
                    return None;
                }
                Action::Retry {
                    run,
                    instructions: (!draft.prompt.trim().is_empty()).then(|| draft.prompt.clone()),
                }
            }
            Section::Ready if !draft.prompt.trim().is_empty() => Action::Resume {
                instructions: draft.prompt.clone(),
            },
            Section::Attention if draft.prompt == card.prompt && draft.valid() => Action::Start,
            _ => return None,
        };
        Some(Preview {
            project_id: self.project_id,
            task_id: id,
            expected_revision: card.revision,
            action,
        })
    }

    fn preview(&mut self, id: u32) {
        self.plan = None;
        let Some(request) = self.request(id) else {
            return;
        };
        self.next_preview += 1;
        let Some(card) = self.card(id) else {
            return;
        };
        self.plan = Some(Plan {
            preview_id: format!("preview-{}", self.next_preview),
            rules_revision: self.rules_revision,
            allowed_actions: card.preview_actions,
            prompt: card.prompt.clone(),
            request,
        });
    }

    fn current_plan(&self, id: u32) -> Option<&Plan> {
        let plan = self.plan.as_ref()?;
        (plan.request == self.request(id)?
            && !plan.preview_id.trim().is_empty()
            && plan.rules_revision == self.rules_revision
            && plan.allowed_actions.contains(&plan.request.action.method()))
        .then_some(plan)
    }
}

impl Draft {
    fn valid(&self) -> bool {
        !self.title.trim().is_empty()
            && self.title.len() <= 256
            && !self.prompt.trim().is_empty()
            && self.prompt.len() <= 16384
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
        client.preview(1);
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
        assert!(client.save_on_fixture(1));
        client.preview(1);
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
        client.preview(5);
        assert!(client.current_plan(5).is_some());
        input.prompt.push('!');
        client.save_local(Some(5), input);
        client.preview(5);
        assert!(client.current_plan(5).is_none());
        client.save_local(Some(1), draft());
        client.preview(1);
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
        client.preview(1);
        assert!(client.current_plan(1).is_some_and(
            |plan| plan.prompt == "Edit sample" && plan.request.expected_revision == 2
        ));
        if let Some(plan) = &mut client.plan {
            plan.preview_id.clear();
        }
        assert!(client.current_plan(1).is_none());
        client.preview(1);
        if let Some(plan) = &mut client.plan {
            plan.allowed_actions = &["tasks.retry"];
        }
        assert!(client.current_plan(1).is_none());
        client.preview(1);
        client.rules_revision += 1;
        assert!(client.current_plan(1).is_none());
        client.preview(1);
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
        assert!(changed.valid());
        client.save_local(None, changed.clone());
        assert!(client.plan.is_none());
        client.save_local(Some(1), changed);
        client.preview(1);
        assert!(client.plan.is_none());
        assert!(client.save_on_fixture(1));
        client.preview(1);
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
            client.preview(5);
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
            client.preview(4);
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
