#[cfg(any(target_os = "linux", target_os = "macos", windows))]
pub mod transfer;
use anyhow::{Context, Result, ensure};
use std::collections::BTreeMap;
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Key {
    pub project: String,
    pub task: String,
    pub run: u32,
    pub snapshot: String,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct File {
    pub path: String,
    pub before: Option<String>,
    pub after: Option<String>,
    pub truncated: bool,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub key: Key,
    pub step: u32,
    pub summary: String,
    pub base: Option<String>,
    pub branch: String,
    pub sha: String,
    pub root: String,
    pub mode: String,
    pub time: String,
    pub checks: Vec<String>,
    pub files: Vec<File>,
    pub delta: Option<String>,
    pub all: Option<String>,
}
#[derive(Default)]
pub struct History(BTreeMap<Key, Snapshot>);
impl History {
    pub fn insert(&mut self, snapshot: Snapshot) -> Result<()> {
        if let Some(old) = self.get(&snapshot.key) {
            ensure!(old == &snapshot, "snapshot changed");
            return Ok(());
        }
        self.0.insert(snapshot.key.clone(), snapshot);
        Ok(())
    }
    pub fn get(&self, key: &Key) -> Option<&Snapshot> {
        self.0.get(key)
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Before,
    After,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Comment {
    pub key: Key,
    pub side: Side,
    pub path: String,
    pub line: usize,
    pub excerpt: String,
    pub text: String,
    id: Uuid,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Packet {
    pub key: Key,
    pub comments: Vec<Comment>,
}
#[derive(Default)]
pub struct Draft {
    pub comments: Vec<Comment>,
    pending: Option<(Uuid, Packet)>,
}
impl Draft {
    pub fn add(
        &mut self,
        snapshot: &Snapshot,
        file: usize,
        side: Side,
        line: usize,
        text: &str,
    ) -> Result<()> {
        let file = snapshot.files.get(file).context("missing file")?;
        ensure!(
            !file.truncated && line > 0 && !text.trim().is_empty(),
            "invalid comment"
        );
        let content = match side {
            Side::Before => &file.before,
            Side::After => &file.after,
        };
        let excerpt = content
            .as_ref()
            .and_then(|s| s.lines().nth(line - 1))
            .context("missing line")?;
        self.comments.push(Comment {
            key: snapshot.key.clone(),
            path: file.path.clone(),
            side,
            line,
            excerpt: excerpt.into(),
            text: text.into(),
            id: Uuid::new_v4(),
        });
        Ok(())
    }
    pub fn preview(&self, snapshot: &Snapshot) -> Result<Packet> {
        let comments: Vec<_> = self
            .comments
            .iter()
            .filter(|comment| comment.key == snapshot.key)
            .cloned()
            .collect();
        ensure!(
            !comments.is_empty()
                && comments
                    .iter()
                    .all(|comment| !comment.text.trim().is_empty()),
            "empty comments"
        );
        Ok(Packet {
            key: snapshot.key.clone(),
            comments,
        })
    }
    pub fn begin(&mut self, packet: &Packet) -> Result<Uuid> {
        ensure!(
            self.pending.is_none()
                && !packet.comments.is_empty()
                && self
                    .comments
                    .iter()
                    .filter(|comment| comment.key == packet.key)
                    .eq(&packet.comments),
            "stale or pending"
        );
        let id = Uuid::new_v4();
        self.pending = Some((id, packet.clone()));
        Ok(id)
    }
    pub fn pending(&self) -> Option<&(Uuid, Packet)> {
        self.pending.as_ref()
    }
    pub fn confirm(&mut self, key: &Key, id: Uuid) -> bool {
        let Some((expected, packet)) = &self.pending else {
            return false;
        };
        if expected != &id || &packet.key != key {
            return false;
        }
        self.comments
            .retain(|comment| !packet.comments.contains(comment));
        self.pending = None;
        true
    }
}
#[cfg(any(test, feature = "git-ipc-test"))]
impl Snapshot {
    pub fn example(run: u32) -> Self {
        let after = if run == 1 {
            "return 42"
        } else {
            "return answer"
        };
        Self {
            key: Key {
                project: "fixture".into(),
                task: "3".into(),
                run,
                snapshot: format!("local-{run}"),
            },
            step: run,
            summary: "check_answer".into(),
            base: Some("origin/main".into()),
            branch: "review/task-3".into(),
            sha: "0123456789abcdef".into(),
            root: "/tmp/fixture/магазин".into(),
            mode: "isolated".into(),
            time: "2026-12-26 10:00 UTC".into(),
            checks: vec!["✓ check_answer".into()],
            files: vec![File {
                path: "answer.py".into(),
                before: Some("return 0".into()),
                after: Some(after.into()),
                truncated: false,
            }],
            delta: Some(format!("answer.py\n- return 0\n+ {after}")),
            all: Some(format!(
                "notes.txt\n+ TODO\nanswer.py\n- return 0\n+ {after}"
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn snapshot_is_immutable() -> anyhow::Result<()> {
        let mut history = History::default();
        let snapshot = Snapshot::example(1);
        history.insert(snapshot.clone())?;
        let mut altered = snapshot.clone();
        altered.summary.push('!');
        assert!(history.insert(altered).is_err());
        assert_eq!(history.get(&snapshot.key), Some(&snapshot));
        Ok(())
    }

    #[test]
    fn rework_lost_ack_keeps_comments() -> anyhow::Result<()> {
        let snapshot = Snapshot::example(1);
        let mut draft = Draft::default();
        draft.add(&snapshot, 0, Side::Before, 1, "first")?;
        draft.add(&snapshot, 0, Side::After, 1, "second")?;
        let packet = draft.preview(&snapshot)?;
        let operation = draft.begin(&packet)?;
        assert!(draft.begin(&packet).is_err());
        assert!(!draft.confirm(&snapshot.key, uuid::Uuid::new_v4()));
        assert_eq!(draft.comments.len(), 2);
        draft.comments[0].text = "new".into();
        assert!(draft.confirm(&snapshot.key, operation));
        assert_eq!(draft.comments.len(), 1);
        assert_eq!(draft.comments[0].text, "new");
        Ok(())
    }
}
