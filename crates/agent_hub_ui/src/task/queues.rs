use super::{
    Card, Section, TestClient,
    transport::{Change, DENIED, Fault, LONG},
};
use std::collections::HashMap;

pub(super) const CHANGED: Fault = "Queue changed. Review again";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Mutation {
    Enqueue,
    Dequeue,
    ResumeRun,
    Append(String),
    Edit(usize, String),
    Move(usize, usize),
    Remove(usize),
    ResumeMessages(Vec<String>),
}
impl Mutation {
    pub(super) fn method(&self) -> &'static str {
        match self {
            Self::Enqueue => "queue.enqueue",
            Self::Dequeue => "queue.dequeue",
            Self::ResumeRun => "queue.resume",
            Self::Append(_) => "messages.enqueue",
            Self::Edit(..) => "messages.edit",
            Self::Move(..) => "messages.move",
            Self::Remove(_) => "messages.remove",
            Self::ResumeMessages(_) => "messages.resume",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Review {
    pub project: &'static str,
    pub task: u32,
    pub revision: u64,
    pub rules: u64,
    pub change: Mutation,
}

#[derive(Clone, Default)]
pub(super) struct Messages {
    pub items: Vec<String>,
    pub paused: bool,
    pub preparing: bool,
}

pub(super) struct Queues {
    pub runs: Vec<u32>,
    pub paused: Vec<u32>,
    pub messages: HashMap<u32, Messages>,
}
impl Default for Queues {
    fn default() -> Self {
        Self {
            runs: vec![3],
            paused: vec![],
            messages: [2, 7]
                .into_iter()
                .map(|id| {
                    (
                        id,
                        Messages {
                            items: vec!["README".into(), "cargo fmt".into(), "cargo test".into()],
                            paused: id == 7,
                            preparing: false,
                        },
                    )
                })
                .collect(),
        }
    }
}
impl Queues {
    pub(super) fn accepts_task_changes(&self, id: u32, section: Section) -> bool {
        section != Section::Running
            && !self.runs.contains(&id)
            && self
                .messages
                .get(&id)
                .is_none_or(|list| list.items.is_empty() && !list.preparing)
    }

    pub(super) fn refresh(&mut self, card: &mut Card) {
        let id = card.id;
        let actions = &mut card.allowed_actions;
        let room =
            card.attempts.len() + self.messages.get(&id).map_or(0, |list| list.items.len()) < 32;
        if self.runs.contains(&id) {
            *actions = vec!["queue.dequeue"];
            if room && self.paused.contains(&id) {
                actions.push("queue.resume");
            }
            return;
        }
        actions.clear();
        if card.archived {
            return;
        }
        if self.accepts_task_changes(card.id, card.section) {
            actions.push("tasks.edit");
            if room {
                actions.extend(["tasks.preview", "queue.enqueue"]);
            }
        }
        if card.attempts.is_empty() {
            return;
        }
        let list = self.messages.entry(id).or_default();
        actions.push("messages.list");
        if list.preparing {
            return;
        }
        if room {
            actions.push("messages.enqueue");
        }
        if !list.items.is_empty() {
            actions.extend(["messages.edit", "messages.remove"]);
            if list.items.len() > 1 {
                actions.push("messages.move");
            }
            if list.paused && card.section != Section::Running {
                actions.push("messages.resume");
            }
        }
    }

    pub(super) fn apply(&mut self, card: &mut Card, review: &Review) -> Result<(), Fault> {
        if card.revision != review.revision {
            return Err(CHANGED);
        }
        let id = card.id;
        let method = review.change.method();
        if !card.allowed_actions.contains(&method) {
            return Err(DENIED);
        }
        if method.starts_with("messages.") {
            let list = self.messages.get_mut(&id).ok_or(DENIED)?;
            if list.preparing {
                return Err("Working copy busy");
            }
            match &review.change {
                Mutation::Append(text) | Mutation::Edit(_, text) => {
                    if text.trim().is_empty() {
                        return Err("Enter task instructions");
                    }
                    if text.len() > 16384 {
                        return Err(LONG);
                    }
                    if let Mutation::Edit(index, _) = review.change {
                        list.items.get_mut(index).ok_or(CHANGED)?.clone_from(text);
                    } else {
                        if list.items.len() + card.attempts.len() >= 32 {
                            return Err("Hub limit exceeded");
                        }
                        list.items.push(text.clone());
                    }
                }
                Mutation::Move(index, to)
                    if *index < list.items.len() && *to < list.items.len() =>
                {
                    let item = list.items.remove(*index);
                    list.items.insert(*to, item);
                }
                Mutation::Remove(index) if *index < list.items.len() => {
                    list.items.remove(*index);
                    if list.items.is_empty() {
                        list.paused = false;
                    }
                }
                Mutation::ResumeMessages(all)
                    if card.section != Section::Running
                        && list.paused
                        && !all.is_empty()
                        && *all == list.items =>
                {
                    list.paused = false
                }
                _ => return Err(CHANGED),
            }
        } else {
            match review.change {
                Mutation::Enqueue
                    if !self.runs.contains(&id)
                        && card.attempts.len() < 32
                        && self
                            .messages
                            .get(&id)
                            .is_none_or(|list| list.items.is_empty()) =>
                {
                    self.runs.push(id);
                    card.section = Section::Queue;
                    card.allowed_actions.retain(|name| *name != "queue.enqueue");
                    card.allowed_actions.push("queue.dequeue");
                }
                Mutation::Dequeue if self.runs.contains(&id) => {
                    self.runs.retain(|task| *task != id);
                    self.paused.retain(|task| *task != id);
                    card.section = Section::Attention;
                    if card.wait_reason != Some("Working copy busy") {
                        card.wait_reason = None;
                    }
                    card.allowed_actions = vec!["tasks.edit"];
                    if card.attempts.len() < 32 {
                        card.allowed_actions.push("tasks.preview");
                    }
                }
                Mutation::ResumeRun if self.paused.contains(&id) => {
                    self.paused.retain(|task| *task != id);
                    card.wait_reason = None;
                    card.allowed_actions.retain(|name| *name != "queue.resume");
                }
                _ => return Err(DENIED),
            }
        }
        self.refresh(card);
        card.revision += 1;
        Ok(())
    }
}

impl TestClient {
    pub(super) fn queue_review(&self, id: u32, change: Mutation) -> Result<Review, Fault> {
        let card = self.card(id).ok_or(DENIED)?;
        if !self.allowed(None)
            || (matches!(change, Mutation::ResumeMessages(_)) && card.section == Section::Running)
            || !card.allowed_actions.contains(&change.method())
            || (change.method().starts_with("messages.")
                && !self.capabilities.contains(&"messages"))
        {
            return Err(DENIED);
        }
        Ok(Review {
            project: self.project_id,
            task: id,
            revision: card.revision,
            rules: self.rules_revision,
            change,
        })
    }
    pub(super) fn confirm_queue(&mut self, review: Review) -> Result<u32, Fault> {
        if self.queue_review(review.task, review.change.clone())? != review {
            return Err(CHANGED);
        }
        self.send(Change::Queue(review))
    }
    pub(super) fn pause_after_error(&mut self, id: u32) -> Result<(), Fault> {
        if !self.allowed(None) {
            return Err(DENIED);
        }
        let project = self.project_mut().ok_or(DENIED)?;
        let card = project
            .cards
            .iter_mut()
            .find(|card| card.id == id)
            .ok_or(DENIED)?;
        let queues = &mut project.server.queues;
        if card.section != Section::Running
            && !queues.runs.contains(&id)
            && let Some(list) = queues.messages.get_mut(&id)
        {
            list.paused = true
        } else if queues.runs.contains(&id) && !queues.paused.contains(&id) {
            queues.paused.push(id);
            card.wait_reason = Some("Queue paused after error");
            card.allowed_actions.push("queue.resume");
        } else {
            return Err(DENIED);
        }
        queues.refresh(card);
        card.revision += 1;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn run_queue_and_confirmations_are_scoped_to_the_project() -> Result<(), Fault> {
        let mut client = TestClient::new();
        let review = client.queue_review(1, Mutation::Enqueue)?;
        client.select("p2");
        assert_eq!(client.confirm_queue(review.clone()), Err(CHANGED));
        client.select("p1");
        client.confirm_queue(review)?;
        assert_eq!(client.project().ok_or(DENIED)?.server.queues.runs, [3, 1]);
        assert_eq!(
            client.card(1).ok_or(DENIED)?.allowed_actions,
            ["queue.dequeue"]
        );
        assert!(
            client
                .settings(1, super::super::Options::default())
                .is_err()
        );
        assert!(!client.allowed(Some(1)));
        let remove = client.queue_review(3, Mutation::Dequeue)?;
        client.confirm_queue(remove)?;
        assert_eq!(client.project().ok_or(DENIED)?.server.queues.runs, [1]);
        client
            .capabilities
            .retain(|capability| *capability != "messages");
        assert_eq!(client.queue_review(2, Mutation::Remove(0)), Err(DENIED));
        Ok(())
    }

    #[test]
    fn attempts_and_messages_share_slots() -> Result<(), Fault> {
        let mut client = TestClient::new();
        for index in 3..31 {
            let change = client.queue_review(2, Mutation::Append(index.to_string()))?;
            client.confirm_queue(change)?;
        }
        assert_eq!(
            client.queue_review(2, Mutation::Append("overflow".into())),
            Err(DENIED)
        );
        let remove = client.queue_review(2, Mutation::Remove(30))?;
        client.confirm_queue(remove)?;
        assert!(
            client
                .queue_review(2, Mutation::Append("last".into()))
                .is_ok()
        );
        Ok(())
    }

    #[test]
    fn absolute_indices_and_review_bind_all_messages() -> Result<(), Fault> {
        let mut client = TestClient::new();
        let running = client.card(2).ok_or(DENIED)?;
        assert!(!running.allowed_actions.contains(&"messages.resume"));
        assert!(
            client
                .queue_review(
                    2,
                    Mutation::ResumeMessages(vec![
                        "README".into(),
                        "cargo fmt".into(),
                        "cargo test".into()
                    ])
                )
                .is_err()
        );
        assert_eq!(client.pause_after_error(2), Err(DENIED));
        let initial = client
            .project()
            .ok_or(DENIED)?
            .server
            .queues
            .messages
            .get(&7)
            .ok_or(DENIED)?
            .items
            .clone();
        let stale = client.queue_review(7, Mutation::ResumeMessages(initial))?;
        for change in [
            Mutation::Edit(2, "last".into()),
            Mutation::Move(2, 0),
            Mutation::Remove(1),
            Mutation::Append("next".into()),
        ] {
            let review = client.queue_review(7, change)?;
            client.confirm_queue(review)?;
        }
        assert_eq!(client.confirm_queue(stale), Err(CHANGED));
        let partial = client.queue_review(7, Mutation::ResumeMessages(vec!["last".into()]))?;
        assert_eq!(client.confirm_queue(partial), Err(CHANGED));
        let full = client.queue_review(
            7,
            Mutation::ResumeMessages(vec!["last".into(), "cargo fmt".into(), "next".into()]),
        )?;
        client.confirm_queue(full)?;
        client.pause_after_error(3)?;
        let run = client.queue_review(3, Mutation::ResumeRun)?;
        client.confirm_queue(run)?;
        let queues = &client.project().ok_or(DENIED)?.server.queues;
        assert!(queues.paused.is_empty() && !queues.messages.get(&7).ok_or(DENIED)?.paused);
        assert_eq!(queues.runs, [3]);
        Ok(())
    }
    #[test]
    fn preparation_blocks_changes_and_lost_message_is_not_resent() -> Result<(), Fault> {
        let mut client = TestClient::new();
        let request = client.queue_review(2, Mutation::Append("once".into()))?;
        client
            .project_mut()
            .ok_or(DENIED)?
            .server
            .queues
            .messages
            .get_mut(&2)
            .ok_or(DENIED)?
            .preparing = true;
        assert_eq!(
            client.confirm_queue(request.clone()),
            Err("Working copy busy")
        );
        let server = &mut client.project_mut().ok_or(DENIED)?.server;
        server.queues.messages.get_mut(&2).ok_or(DENIED)?.preparing = false;
        server.lose_reply = true;
        assert!(client.confirm_queue(request).is_err());
        assert_eq!(client.reconcile()?, 2);
        let list = &client
            .project()
            .ok_or(DENIED)?
            .server
            .queues
            .messages
            .get(&2)
            .ok_or(DENIED)?
            .items;
        assert_eq!(list.iter().filter(|text| *text == "once").count(), 1);
        Ok(())
    }
}
