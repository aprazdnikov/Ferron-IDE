use crate::context::{LIMIT, safe_path, safe_text};
use agent_hub::memory::Directory;
use anyhow::{Context, Result, ensure};
use std::{
    io::Read,
    path::{Path, PathBuf},
    process::Stdio,
};
use workspace::ferron::GitRequest;

pub(crate) struct Snapshot {
    root: PathBuf,
    directory: Directory,
    request: GitRequest,
    pub text: String,
}

fn git(root: &Path, arguments: &[&str], paths: &[String]) -> Result<String> {
    let mut command = util::command::new_std_command("git");
    command
        .current_dir(root)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_LITERAL_PATHSPECS", "1")
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "diff.autoRefreshIndex=false",
            "-c",
            "core.quotePath=false",
            "-c",
            "color.ui=false",
            "--no-pager",
        ])
        .args(arguments)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped());
    if !paths.is_empty() {
        command.arg("--").args(paths);
    }
    let mut child = command.spawn()?;
    let mut data = Vec::new();
    let read = child
        .stdout
        .take()
        .context("Missing Git output")?
        .take(LIMIT as u64 + 1)
        .read_to_end(&mut data);
    let status = child.wait()?;
    read?;
    ensure!(
        status.success() && data.len() <= LIMIT,
        "Git output unavailable"
    );
    Ok(String::from_utf8(data)?)
}

fn revision(root: &Path, name: &str) -> Result<String> {
    ensure!(
        !name.starts_with('-') && safe_text(name),
        "Invalid revision"
    );
    let value = git(
        root,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{name}^{{commit}}"),
        ],
        &[],
    )?;
    let value = value.trim_end();
    ensure!(
        matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "Invalid object"
    );
    Ok(value.into())
}

fn selected_diff(root: &Path, arguments: &[&str], paths: &[String]) -> Result<String> {
    let mut names = arguments.to_vec();
    names.extend(["--name-only", "-z"]);
    let files = git(root, &names, paths)?;
    ensure!(!files.is_empty(), "No changes");
    for name in files.split_terminator('\0') {
        ensure!(
            safe_path(name) && !name.chars().any(char::is_control),
            "Private path"
        );
        ensure!(
            paths.is_empty() || paths.iter().any(|path| path == name),
            "Selection mismatch"
        );
    }
    let text = git(root, arguments, paths)?;
    ensure!(
        !text.contains("Binary files ")
            && !text.contains("GIT binary patch")
            && !text.contains("120000")
            && !text.contains("160000"),
        "Unsupported content"
    );
    Ok(text)
}

impl Snapshot {
    pub fn capture(root: PathBuf, request: GitRequest) -> Result<Self> {
        let directory = Directory::capture(&root)?;
        let text = Self::read(&root, &request)?;
        ensure!(directory.matches(&root), "Root changed");
        Ok(Self {
            root,
            directory,
            request,
            text,
        })
    }

    pub fn current(&self) -> bool {
        self.directory.matches(&self.root)
            && Self::read(&self.root, &self.request).is_ok_and(|value| self.text == value)
    }

    fn read(root: &Path, request: &GitRequest) -> Result<String> {
        ensure!(
            git(root, &["rev-parse", "--show-toplevel"], &[])?.strip_suffix('\n') == root.to_str(),
            "Wrong root"
        );
        let head = revision(root, "HEAD")?;
        let mut args = vec![
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--full-index",
        ];
        let (instruction, body) = match request {
            GitRequest::Review { staged, paths } => {
                ensure!(
                    !paths.is_empty()
                        && paths.len() <= 64
                        && paths.iter().all(|path| safe_path(path)),
                    "Invalid selection"
                );
                let instruction = if *staged {
                    args.extend(["--cached", &head]);
                    "Review selected staged changes (HEAD → index)."
                } else {
                    "Review selected unstaged changes (index → working tree)."
                };
                (instruction, selected_diff(root, &args, paths)?)
            }
            GitRequest::Message => {
                args.extend(["--cached", &head]);
                (
                    "Suggest a commit message for staged changes only (HEAD → index).",
                    selected_diff(root, &args, &[])?,
                )
            }
            GitRequest::Branch(base) => {
                let tip = revision(root, base)?;
                let common = git(root, &["merge-base", &tip, &head], &[])?;
                args.extend([common.trim_end(), &head]);
                (
                    "Review committed branch changes only.",
                    format!(
                        "Base {base} {tip}\nMerge base {}\n{}",
                        common.trim_end(),
                        selected_diff(root, &args, &[])?
                    ),
                )
            }
            GitRequest::Explain(commit) => {
                ensure!(revision(root, commit)? == *commit, "Commit changed");
                let mut show = vec![
                    "show",
                    "--format=%H%n%P%n%s",
                    "--first-parent",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--no-renames",
                    "--full-index",
                    commit,
                ];
                let text = git(root, &show, &[])?;
                show[1] = "--format=";
                show.extend(["--name-only", "-z"]);
                let files = git(root, &show, &[])?;
                ensure!(
                    files.split_terminator('\0').all(safe_path) && !text.contains("Binary files "),
                    "Private change"
                );
                ("Explain this commit.", text)
            }
            GitRequest::Conflicts => {
                args.extend(["--cc", "--diff-filter=U"]);
                (
                    "Suggest alternatives for unresolved conflicts (index stages → working tree).",
                    selected_diff(root, &args, &[])?,
                )
            }
            GitRequest::History { commit, path } => {
                ensure!(
                    safe_path(path) && revision(root, commit)? == *commit,
                    "Invalid history"
                );
                let text = git(
                    root,
                    &[
                        "log",
                        "--max-count=5",
                        "--format=%H%n%s",
                        "--no-ext-diff",
                        "--no-textconv",
                        "--no-renames",
                        "-p",
                        &head,
                    ],
                    std::slice::from_ref(path),
                )?;
                ensure!(
                    !text.is_empty() && !text.contains("Binary files "),
                    "History unavailable"
                );
                (
                    "Investigate the regression in recent committed file history.",
                    format!("Blame {commit} · {path}\n{text}"),
                )
            }
        };
        let text = format!(
            "{instruction} Analysis only. Do not edit files, commit or resolve conflicts.\nHEAD {head}\n{body}"
        );
        ensure!(
            text.len() <= LIMIT && safe_text(&text) && revision(root, "HEAD")? == head,
            "Invalid Git snapshot"
        );
        Ok(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn fixture() -> Result<tempfile::TempDir> {
        let directory = tempfile::tempdir()?;
        let root = directory.path();
        git(root, &["init", "-q", "-b", "main"], &[])?;
        fs::write(root.join("value one.rs"), "initial\n")?;
        git(root, &["add", "value one.rs"], &[])?;
        commit(root)?;
        git(root, &["branch", "baseline"], &[])?;
        Ok(directory)
    }

    fn commit(root: &Path) -> Result<()> {
        git(
            root,
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=test@localhost",
                "commit",
                "-qm",
                "fixture",
            ],
            &[],
        )?;
        Ok(())
    }

    #[test]
    fn same_branch_different_sha() -> Result<()> {
        let directory = fixture()?;
        let root = directory.path().canonicalize()?;
        let path = "value one.rs";
        fs::write(root.join(path), "staged content\n")?;
        git(&root, &["add", path], &[])?;
        fs::write(root.join(path), "unstaged only\n")?;
        let index = fs::read(root.join(".git/index"))?;
        let review = |staged| {
            Snapshot::capture(
                root.clone(),
                GitRequest::Review {
                    staged,
                    paths: vec![path.into()],
                },
            )
        };
        let staged = review(true)?;
        let unstaged = review(false)?;
        let message = Snapshot::capture(root.clone(), GitRequest::Message)?;
        assert!(
            message.text.contains("+staged content") && !message.text.contains("unstaged only")
        );
        assert!(staged.text.contains("+staged content") && !staged.text.contains("unstaged only"));
        assert!(unstaged.text.contains("+unstaged only") && !unstaged.text.contains("-initial"));
        fs::write(root.join(path), "new unstaged\n")?;
        assert!(staged.current() && message.current() && !unstaged.current());
        assert_eq!(fs::read(root.join(".git/index"))?, index);
        commit(&root)?;
        assert!(!staged.current());
        let sha = revision(&root, "HEAD")?;
        let branch = Snapshot::capture(root.clone(), GitRequest::Branch("baseline".into()))?;
        for request in [
            GitRequest::History {
                commit: sha.clone(),
                path: path.into(),
            },
            GitRequest::Explain(sha.clone()),
        ] {
            let snapshot = Snapshot::capture(root.clone(), request)?;
            assert!(snapshot.current() && snapshot.text.contains("+staged content"));
        }
        git(&root, &["add", path], &[])?;
        commit(&root)?;
        assert_ne!(revision(&root, "HEAD")?, sha);
        assert_eq!(
            git(&root, &["branch", "--show-current"], &[])?.trim(),
            "main"
        );
        assert!(!branch.current());
        Ok(())
    }

    #[test]
    fn conflict_review_preserves_all_index_stages() -> Result<()> {
        let directory = fixture()?;
        let root = directory.path().canonicalize()?;
        let path = "value one.rs";
        for (branch, text) in [("main", "ours"), ("baseline", "theirs")] {
            git(&root, &["switch", "-q", branch], &[])?;
            fs::write(root.join(path), format!("{text}\n"))?;
            git(&root, &["add", path], &[])?;
            commit(&root)?;
        }
        git(&root, &["read-tree", "-m", "HEAD^", "HEAD", "main"], &[])?;
        git(&root, &["checkout", "--conflict=merge", "--", path], &[])?;
        let index = fs::read(root.join(".git/index"))?;
        let original = fs::read(root.join(path))?;
        let conflict = Snapshot::capture(root.clone(), GitRequest::Conflicts)?;
        assert!(
            conflict.current()
                && conflict.text.contains("ours")
                && conflict.text.contains("theirs")
        );
        assert_eq!(fs::read(root.join(".git/index"))?, index);
        assert_eq!(fs::read(root.join(path))?, original);
        Ok(())
    }
}
