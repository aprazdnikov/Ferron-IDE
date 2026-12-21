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
    title: &'static str,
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
    isolated: bool,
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
}

struct Plan {
    project_id: &'static str,
    task_id: Option<u32>,
    revision: Option<u64>,
    rules_revision: u64,
    draft: Draft,
    allowed_actions: Vec<&'static str>,
}

struct TestClient {
    projects: Vec<Project>,
    project_id: &'static str,
    access: Access,
    capabilities: Vec<&'static str>,
    write_consent: bool,
    drafts: HashMap<(&'static str, Option<u32>), Draft>,
    plan: Option<Plan>,
    rules_revision: u64,
}

impl TestClient {
    fn new() -> Self {
        let project = |id, path, title| Project {
            id,
            path,
            cards: vec![
                Card {
                    id: 1,
                    preview_actions: &["tasks.start"],
                    title,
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
                    title: "Build index",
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
                    title: "Run checks",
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
                    title: "Review changes",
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
                    title: "Check schema",
                    revision: 4,
                    section: Section::History,
                    archived: false,
                    wait_reason: None,
                    attempts: vec![Attempt {
                        run: 1,
                        step: 1,
                        state: "Interrupted",
                    }],
                    allowed_actions: vec!["tasks.preview"],
                },
                Card {
                    id: 6,
                    preview_actions: &[],
                    title: "Legacy report",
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
        Self {
            projects: vec![
                project("p1", "/A/demo", "Edit"),
                project("p2", "/B/demo", "Documentation"),
            ],
            project_id: "p1",
            access: Access::Online,
            capabilities: vec!["tasks.read", "tasks.write"],
            write_consent: true,
            drafts: HashMap::new(),
            plan: None,
            rules_revision: 0,
        }
    }

    fn set_access(&mut self, access: Access) {
        self.access = access;
        self.plan = None;
        if access == Access::Revoked {
            self.write_consent = false;
            self.projects.clear();
            self.drafts.clear();
        }
    }

    fn project(&self) -> Option<&Project> {
        self.projects
            .iter()
            .find(|project| project.id == self.project_id)
    }

    fn select(&mut self, id: &'static str) {
        if self.access == Access::Online && self.projects.iter().any(|project| project.id == id) {
            self.project_id = id;
            self.plan = None;
        }
    }

    fn visible(&self, query: &str, archive: bool) -> Vec<&Card> {
        if self.access != Access::Online || !self.capabilities.contains(&"tasks.read") {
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
        self.access == Access::Online
            && self.write_consent
            && ["tasks.read", "tasks.write"]
                .iter()
                .all(|capability| self.capabilities.contains(capability))
            && task.is_none_or(|id| {
                self.card(id)
                    .is_some_and(|card| card.allowed_actions.contains(&"tasks.preview"))
            })
    }

    fn save_local(&mut self, task: Option<u32>, draft: Draft) {
        if self.access != Access::Revoked {
            self.drafts.insert((self.project_id, task), draft);
            self.plan = None;
        }
    }

    fn preview(&mut self, task: Option<u32>) {
        self.plan = None;
        if !self.allowed(task) {
            return;
        }
        let Some(draft) = self.drafts.get(&(self.project_id, task)) else {
            return;
        };
        if draft.title.trim().is_empty()
            || draft.title.len() > 256
            || draft.prompt.trim().is_empty()
            || draft.prompt.len() > 16384
        {
            return;
        }
        let card = task.and_then(|id| self.card(id));
        let actions = card.map_or_else(
            || vec!["tasks.create"],
            |card| card.preview_actions.to_vec(),
        );
        self.plan = Some(Plan {
            project_id: self.project_id,
            task_id: task,
            revision: card.map(|card| card.revision),
            rules_revision: self.rules_revision,
            draft: draft.clone(),
            allowed_actions: actions,
        });
    }

    fn current_plan(&self, task: Option<u32>) -> Option<&Plan> {
        self.plan.as_ref().filter(|plan| {
            self.allowed(task)
                && plan.task_id == task
                && plan.project_id == self.project_id
                && plan.rules_revision == self.rules_revision
                && plan.revision == task.and_then(|id| self.card(id).map(|card| card.revision))
                && self.drafts.get(&(self.project_id, task)) == Some(&plan.draft)
        })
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
            isolated: false,
        }
    }
    #[test]
    fn offline_draft_preserved() {
        let mut client = TestClient::new();
        client.save_local(Some(1), draft());
        client.preview(Some(1));
        assert!(client.current_plan(Some(1)).is_some());
        client.set_access(Access::Offline);
        assert!(client.visible("", false).is_empty());
        assert!(!client.allowed(Some(1)));
        let mut changed = draft();
        changed.prompt.push_str(" offline");
        client.save_local(Some(1), changed.clone());
        client.set_access(Access::Online);
        assert_eq!(client.drafts.get(&("p1", Some(1))), Some(&changed));
        assert!(client.current_plan(Some(1)).is_none());
    }
    #[test]
    fn revoke_clears_drafts_cards_and_preview() {
        let mut client = TestClient::new();
        client.save_local(None, draft());
        client.preview(None);
        assert!(client.current_plan(None).is_some());
        client.set_access(Access::Revoked);
        client.save_local(None, draft());
        assert!(client.project().is_none() && client.drafts.is_empty() && client.plan.is_none());
        assert!(!client.allowed(None));
    }
    #[test]
    fn windows_and_same_named_projects_are_isolated() {
        let mut first = TestClient::new();
        let other = TestClient::new();
        first.save_local(Some(1), draft());
        first.select("p2");
        assert_eq!(first.project().map(|p| p.path), Some("/B/demo"));
        assert!(first.visible("Edit", false).is_empty());
        assert_eq!(first.visible("DOCUMENT", false).len(), 1);
        assert!(!first.drafts.contains_key(&("p2", Some(1))));
        first.set_access(Access::Revoked);
        assert_eq!(other.visible("edit", false).len(), 1);
        assert!(other.drafts.is_empty());
    }
    #[test]
    fn archive_sections_and_attempts() {
        let client = TestClient::new();
        assert_eq!(client.visible("", false).len(), 5);
        assert_eq!(client.visible("legacy", true).len(), 1);
        assert!(client.visible("legacy", false).is_empty());
        assert!(client.card(3).and_then(|card| card.wait_reason).is_some());
        let results = client
            .visible("#4", false)
            .into_iter()
            .flat_map(|card| &card.attempts)
            .map(|a| (a.step, a.run, a.state))
            .collect::<Vec<_>>();
        assert_eq!(
            results,
            [(1, 1, "Failed"), (1, 2, "Completed"), (2, 3, "Completed")]
        );
    }
    #[test]
    fn preview_honors_utf8_limit_and_withdrawn_action() {
        let mut client = TestClient::new();
        let task = Some(5);
        let mut input = draft();
        input.prompt = "я".repeat(8192);
        client.save_local(task, input.clone());
        client.preview(task);
        assert!(client.current_plan(task).is_some());
        input.prompt.push('!');
        client.save_local(task, input);
        client.preview(task);
        assert!(client.current_plan(task).is_none());
        client.save_local(task, draft());
        client.preview(task);
        for card in client
            .projects
            .iter_mut()
            .flat_map(|project| &mut project.cards)
        {
            card.allowed_actions.clear();
        }
        assert!(!client.allowed(task));
        assert!(client.current_plan(task).is_none());
    }

    #[test]
    fn preview_requires_consent_capability_action_and_current_revisions() {
        let mut client = TestClient::new();
        for (id, method) in [(1, "tasks.start"), (4, "tasks.resume"), (5, "tasks.retry")] {
            client.save_local(Some(id), draft());
            client.preview(Some(id));
            assert!(
                client
                    .current_plan(Some(id))
                    .is_some_and(|plan| plan.allowed_actions == [method])
            );
        }
        client.rules_revision += 1;
        assert!(client.current_plan(Some(5)).is_none());
        client.preview(Some(5));
        for card in client.projects.iter_mut().flat_map(|p| &mut p.cards) {
            card.revision += 1;
        }
        assert!(client.current_plan(Some(5)).is_none());
        assert!(!client.allowed(Some(2)) && !client.allowed(Some(6)));
        client.write_consent = false;
        assert!(!client.allowed(Some(1)));
        client.write_consent = true;
        client
            .capabilities
            .retain(|capability| *capability != "tasks.write");
        assert!(!client.allowed(None));
    }
}
