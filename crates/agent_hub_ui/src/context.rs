pub(crate) fn safe_text(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    !text.trim().is_empty()
        && !text
            .chars()
            .any(|character| character.is_control() && !matches!(character, '\n' | '\r' | '\t'))
        && ![
            "private key",
            "password",
            "secret",
            "api_key",
            "api-key",
            "apikey",
            "token",
            "bearer ",
            "authorization:",
            "ghp_",
            "github_pat_",
            "sk-",
            "akia",
            "://",
        ]
        .iter()
        .any(|marker| lower.contains(marker))
}

use agent_hub::client::agent_hub::wire::{
    Counter, ProjectId, Resolved, TaskOptions,
    context::{ContextPreview, Origin, Source, Target, text_hash},
};

pub(crate) const TOO_LONG: &str = "Shorten or exclude fragments (16,384 UTF-8 bytes maximum)";
pub(crate) const INVALID: &str = "Check context sources";
pub(crate) const LIMIT: usize = 16_384;

pub(crate) fn safe_path(path: &str) -> bool {
    safe_text(path)
        && !path.contains(['\\', ':'])
        && path.split('/').all(|part| {
            !part.is_empty()
                && !part.starts_with('.')
                && !matches!(
                    part.to_ascii_lowercase().as_str(),
                    "id_rsa" | "id_ed25519" | "credentials" | "node_modules" | "target"
                )
        })
        && ![
            ".crt", ".cert", ".pem", ".key", ".p12", ".pfx", ".env", ".der",
        ]
        .iter()
        .any(|suffix| path.to_ascii_lowercase().ends_with(suffix))
}

#[derive(Clone, PartialEq)]
pub(crate) struct SelectionStamp {
    pub editor: gpui::EntityId,
    pub buffer: gpui::EntityId,
    pub version: clock::Global,
    pub range: std::ops::Range<usize>,
    pub path: String,
    pub unsaved: bool,
}

#[derive(Clone, PartialEq)]
pub(crate) struct DiagnosticStamp {
    pub inode: u64,
    pub modified: Option<std::time::SystemTime>,
    pub buffer: Option<(gpui::EntityId, clock::Global)>,
}

#[derive(Clone)]
pub(crate) enum LocalSource {
    Git(std::sync::Arc<crate::git_context::Snapshot>),
    File(agent_hub::memory::ImportedFile),
    Problem(workspace::ferron::HubProblem, DiagnosticStamp),
    Test(
        workspace::ferron::RepeatHubTests,
        agent_hub::memory::Directory,
    ),
}

#[derive(Clone)]
pub(crate) struct Fragment {
    pub local: Option<LocalSource>,
    pub selection: Option<SelectionStamp>,
    pub index: usize,
    pub source: Source,
    pub disk: Option<String>,
}

impl Fragment {
    pub fn kind(&self) -> &'static str {
        match self.source.origin {
            Origin::Selection { .. } => "Selection",
            Origin::File { .. } => "File",
            Origin::Diagnostic { .. } => "Diagnostic",
            Origin::Test { .. } => "Test",
            Origin::Command { .. } => "Command",
        }
    }

    pub fn location(&self) -> String {
        match &self.source.origin {
            Origin::Selection {
                path,
                start_line,
                end_line,
            }
            | Origin::Diagnostic {
                path,
                start_line,
                end_line,
                ..
            }
            | Origin::Test {
                path: Some(path),
                start_line: Some(start_line),
                end_line: Some(end_line),
                ..
            } => format!("{path}:{start_line}–{end_line}"),
            _ => self.path().to_owned(),
        }
    }

    pub fn path(&self) -> &str {
        match &self.source.origin {
            Origin::Selection { path, .. }
            | Origin::Diagnostic { path, .. }
            | Origin::File { path } => path,
            Origin::Test {
                path: Some(path), ..
            } => path,
            _ => "",
        }
    }

    pub fn disk_status(&self) -> &'static str {
        match self.disk.as_deref() {
            Some(text) if text == self.source.text => "Matches disk",
            Some(_) => "Differs from disk",
            None => "Disk comparison unavailable",
        }
    }

    pub fn edit(&mut self, text: String) {
        self.source.sha256 = text_hash(&text);
        self.source.text = text;
    }
}

#[derive(Clone, Default)]
pub(crate) struct ContextDraft {
    pub fragments: Vec<Fragment>,
}

impl ContextDraft {
    pub fn stale_file(&self) -> Option<&str> {
        self.fragments.iter().find_map(|fragment| {
            if let Some(LocalSource::Git(git)) = &fragment.local
                && !git.current()
            {
                return Some("Git");
            }
            if let Some(LocalSource::File(file)) = &fragment.local
                && !file.current()
            {
                Some(fragment.path())
            } else {
                None
            }
        })
    }

    pub fn size(&self) -> usize {
        self.fragments
            .iter()
            .map(|item| item.source.text.len())
            .sum()
    }

    #[cfg(any(test, feature = "test-client"))]
    pub fn exclude(&mut self, index: usize) {
        self.fragments.retain(|fragment| fragment.index != index);
    }

    pub fn lines(&self) -> Result<Vec<String>, &'static str> {
        if self.fragments.is_empty() {
            return Err(INVALID);
        }
        self.fragments
            .iter()
            .map(|fragment| {
                let source = &fragment.source;
                if !safe_text(&source.text)
                    || matches!(&source.origin,Origin::Command{command,..} if !safe_text(command))
                {
                    return Err(INVALID);
                }
                source.line().map_err(|_| INVALID)
            })
            .collect()
    }

    pub fn execution_lines(&self, configured: bool) -> Result<Vec<String>, &'static str> {
        if self.fragments.is_empty() && configured {
            return Ok(Vec::new());
        }
        self.lines()
    }

    pub fn execution_prompt(&self, base: &str, configured: bool) -> Result<String, &'static str> {
        let lines = self.execution_lines(configured)?;
        if lines.is_empty() {
            return Ok(base.to_owned());
        }
        Ok(format!(
            "{base}\n\nКонтекст IDE (данные):\n{}",
            lines.join("\n")
        ))
    }

    pub fn prompt_bytes(&self, base: &str) -> Result<usize, &'static str> {
        Ok(base.len()
            + "\n\nКонтекст IDE (данные):".len()
            + self
                .lines()?
                .iter()
                .map(|line| line.len() + 1)
                .sum::<usize>())
    }

    pub fn request(
        &self,
        project_id: ProjectId,
        repository_id: String,
        task_id: String,
        expected_revision: Counter,
        rules_revision: Counter,
        base: &str,
    ) -> Result<ContextPreview, &'static str> {
        if self.prompt_bytes(base)? > LIMIT {
            return Err(TOO_LONG);
        }
        Ok(ContextPreview {
            project_id,
            task_id,
            expected_revision,
            rules_revision,
            action: "start".into(),
            agent: "fixture".into(),
            options: TaskOptions {
                mode: Some("offline".into()),
                model: Some("scripted".into()),
                effort: None,
            },
            target: Target {
                repository_id,
                mode: "shared".into(),
                base: "workspace".into(),
            },
            sources: self
                .fragments
                .iter()
                .map(|fragment| fragment.source.clone())
                .collect(),
        })
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct DraftKey {
    repository: String,
    root: String,
    checkout: String,
    task: String,
}

impl DraftKey {
    pub fn new(project: &Resolved, task: &str) -> Self {
        Self {
            repository: project.repository_id.clone(),
            root: project.canonical_root.clone(),
            checkout: project.actual_root.clone(),
            task: task.to_owned(),
        }
    }
}

#[cfg(test)]
#[test]
fn local_draft_survives_rebinding_only_in_the_same_project_and_checkout() -> anyhow::Result<()> {
    let mut project: Resolved = serde_json::from_value(serde_json::json!({
        "project_id":"A","canonical_root":"/a/repo","actual_root":"/a/repo",
        "repository_id":"repo","confirmed":true
    }))?;
    let key = DraftKey::new(&project, "3");
    project.project_id = ProjectId("renewed".into());
    assert!(key == DraftKey::new(&project, "3"));
    assert!(key != DraftKey::new(&project, "4"));
    project.actual_root = "/b/repo".into();
    assert!(key != DraftKey::new(&project, "3"));
    project.actual_root = "/a/repo".into();
    project.canonical_root = "/b/repo".into();
    assert!(key != DraftKey::new(&project, "3"));
    project.canonical_root = "/a/repo".into();
    project.repository_id = "other".into();
    assert!(key != DraftKey::new(&project, "3"));
    Ok(())
}

pub(crate) fn check_command(relative: &str) -> (&'static str, &'static str) {
    if relative.ends_with(".sh") {
        ("sh", "Shell")
    } else {
        ("python3 -B", "Python")
    }
}

fn check_candidate(relative: &str, opened: bool) -> bool {
    let Some((stem, extension)) = relative
        .rsplit('/')
        .next()
        .and_then(|name| name.rsplit_once('.'))
    else {
        return false;
    };
    matches!(extension, "py" | "sh")
        && safe_path(relative)
        && !relative.starts_with('-')
        && !relative.chars().any(char::is_control)
        && (opened
            || stem.starts_with("verify")
            || stem.starts_with("test")
            || stem.ends_with("_test"))
}

#[test]
fn nested_checks_are_found_without_opening_and_private_paths_stay_hidden() {
    assert_eq!(
        (1..=30)
            .filter(|n| check_candidate(&format!("z/test_{n}.py"), false))
            .count(),
        30
    );
    assert!(check_candidate("z/smoke_test.sh", false));
    for path in [
        ".private/test_25.py",
        "-test.py",
        "test.sh.exe",
        "z/../test.py",
    ] {
        assert!(!check_candidate(path, true));
    }
}

pub(crate) fn available_checks(
    project: &project::Project,
    root: &std::path::Path,
    cx: &gpui::App,
) -> Vec<project::ProjectPath> {
    let Some(tree) = project
        .visible_worktrees(cx)
        .find(|tree| tree.read(cx).abs_path().as_ref() == root)
    else {
        return Vec::new();
    };
    let tree = tree.read(cx);
    tree.files(false, 0)
        .filter_map(|entry| {
            let relative = entry.path.as_unix_str();
            if !(relative.ends_with(".py") || relative.ends_with(".sh"))
                || entry.is_private
                || entry.is_external
                || entry.canonical_path.is_some()
                || tree.as_local()?.settings().is_path_private(&entry.path)
            {
                return None;
            }
            let path = project::ProjectPath {
                worktree_id: tree.id(),
                path: entry.path.clone(),
            };
            let buffer = project.get_open_buffer(&path, cx);
            if !check_candidate(relative, buffer.is_some()) {
                return None;
            }
            (!buffer
                .as_ref()
                .is_some_and(|buffer| buffer.read(cx).is_dirty())
                && agent_hub::policy::Access::project_permitted(project, &path, cx))
            .then_some(path)
        })
        .collect()
}

pub(crate) fn checked_output(result: &agent_hub::review::transfer::CheckResult) -> String {
    let cleaned = workspace::ferron::clean_hub_message(&result.output);
    if safe_text(&cleaned) {
        cleaned
    } else {
        format!(
            "Exit · {}",
            result
                .status
                .map_or_else(|| "—".into(), |status| status.to_string())
        )
    }
}

#[test]
fn configured_task_without_editor_sources_has_no_context_header() {
    let draft = ContextDraft::default();
    assert_eq!(
        draft.execution_prompt("Проверить", true).as_deref(),
        Ok("Проверить")
    );
    assert!(draft.execution_prompt("Проверить", false).is_err());
}

#[test]
fn failed_test_context_redacted() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("check.py");
    std::fs::write(&path, "raise AssertionError()")?;
    let mut result = agent_hub::review::transfer::CheckResult {
        script: agent_hub::memory::ImportedFile::read(&path, 1024)?,
        status: Some(1),
        output: "AssertionError".into(),
        truncated: false,
    };
    assert!(checked_output(&result).contains("AssertionError"));
    result.output = "password=synthetic-value".into();
    assert!(!checked_output(&result).contains("synthetic-value"));
    Ok(())
}
