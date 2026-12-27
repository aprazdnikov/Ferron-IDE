use crate::context::{LIMIT, safe_path, safe_text};
use agent_hub::memory::Directory;
use anyhow::{Context, Result, ensure};
use futures::{AsyncReadExt, executor::block_on};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
};
use workspace::ferron::GitRequest;

pub(crate) struct Snapshot {
    root: PathBuf,
    directory: Directory,
    request: GitRequest,
    paths: Vec<String>,
    pub text: String,
}

fn command(root: &Path) -> util::command::Command {
    let mut command = util::command::new_command("git");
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
            "diff.submodule=short",
            "-c",
            "core.quotePath=false",
            "-c",
            "color.ui=false",
            "--no-pager",
        ]);
    command
}
fn git(root: &Path, arguments: &[&str], paths: &[String]) -> Result<String> {
    let mut command = command(root);
    command
        .args(arguments)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped());
    if !paths.is_empty() {
        command.arg("--").args(paths);
    }
    let mut child = command.spawn()?;
    let mut data = Vec::new();
    let read = block_on(
        child
            .stdout
            .take()
            .context("Missing Git output")?
            .take(LIMIT as u64 + 1)
            .read_to_end(&mut data),
    );
    let status = block_on(child.status())?;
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

fn check_path(root: &Path, name: &str) -> Result<()> {
    ensure!(
        safe_path(name) && !name.chars().any(char::is_control),
        "Private path"
    );
    let status = block_on(
        command(root)
            .env_remove("GIT_LITERAL_PATHSPECS")
            .args(["check-ignore", "--no-index", "-q", "--", name])
            .status(),
    )?;
    ensure!(status.code() == Some(1), "Ignored or inaccessible path");
    Ok(())
}
fn selected_diff(
    root: &Path,
    arguments: &[&str],
    paths: &[String],
    checked: &mut Vec<String>,
) -> Result<String> {
    let mut names = arguments.to_vec();
    if names.first() == Some(&"show") {
        names.push("--format=");
    }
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
        ensure!(checked.len() < 64, "Too many files");
        check_path(root, name)?;
        checked.push(name.to_owned());
    }
    let text = git(root, arguments, paths)?;
    let patch = if arguments.first() == Some(&"show") {
        text.split_once('\0').context("Missing commit separator")?.1
    } else {
        &text
    };
    ensure!(
        !patch.lines().any(|line| {
            if line.starts_with("Binary files ") || line == "GIT binary patch" {
                return true;
            }
            [
                "index ",
                "old mode ",
                "new mode ",
                "new file mode ",
                "deleted file mode ",
                "mode ",
            ]
            .iter()
            .any(|prefix| line.starts_with(prefix))
                && line
                    .split([' ', ',', '.'])
                    .any(|token| matches!(token, "120000" | "160000"))
        }),
        "Unsupported content"
    );
    Ok(text.replacen('\0', "", 1))
}

impl Snapshot {
    pub fn capture(root: PathBuf, request: GitRequest) -> Result<Self> {
        let directory = Directory::capture(&root)?;
        let mut paths = Vec::new();
        let text = Self::read(&root, &request, &mut paths)?;
        ensure!(directory.matches(&root), "Root changed");
        Ok(Self {
            root,
            directory,
            request,
            paths,
            text,
        })
    }

    pub fn current(&self) -> bool {
        self.directory.matches(&self.root) && {
            let mut paths = Vec::new();
            Self::read(&self.root, &self.request, &mut paths)
                .is_ok_and(|value| self.text == value && paths == self.paths)
        }
    }

    pub fn allowed(&self, project: &project::Project, cx: &gpui::App) -> bool {
        use settings::Settings;
        self.paths.iter().all(|name| {
            project
                .project_path_for_absolute_path(&self.root.join(name), cx)
                .is_some_and(|path| {
                    let settings = project::WorktreeSettings::get(Some((&path).into()), cx);
                    !settings.is_path_private(&path.path) && !settings.is_path_excluded(&path.path)
                })
        })
    }
    fn read(root: &Path, request: &GitRequest, checked: &mut Vec<String>) -> Result<String> {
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
                (instruction, selected_diff(root, &args, paths, checked)?)
            }
            GitRequest::Message => {
                args.extend(["--cached", &head]);
                (
                    "Suggest a commit message for staged changes only (HEAD → index).",
                    selected_diff(root, &args, &[], checked)?,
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
                        selected_diff(root, &args, &[], checked)?
                    ),
                )
            }
            GitRequest::Explain(commit) => {
                ensure!(revision(root, commit)? == *commit, "Commit changed");
                let text = selected_diff(
                    root,
                    &[
                        "show",
                        "--format=%H%n%P%n%s%x00",
                        "--first-parent",
                        "--no-ext-diff",
                        "--no-textconv",
                        "--no-renames",
                        "--full-index",
                        commit,
                    ],
                    &[],
                    checked,
                )?;
                ("Explain this commit.", text)
            }
            GitRequest::Conflicts => {
                args.extend(["--cc", "--diff-filter=U"]);
                (
                    "Suggest alternatives for unresolved conflicts (index stages → working tree).",
                    selected_diff(root, &args, &[], checked)?,
                )
            }
            GitRequest::History {
                commit,
                path,
                current_path,
            } => {
                check_path(root, current_path)?;
                checked.push(current_path.clone());
                ensure!(
                    safe_path(path) && revision(root, commit)? == *commit,
                    "Invalid history"
                );
                let text = selected_diff(
                    root,
                    &[
                        "show",
                        "--format=%H%n%P%n%s%x00",
                        "--first-parent",
                        "--no-ext-diff",
                        "--no-textconv",
                        "--no-renames",
                        "--full-index",
                        commit,
                    ],
                    std::slice::from_ref(path),
                    checked,
                )?;
                (
                    "Investigate the regression using only the selected blame commit and its path at that revision (first-parent patch).",
                    format!("Current {current_path}\nBlame {commit} · {path}\n{text}"),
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
                current_path: path.into(),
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

    #[test]
    fn ignore_changes_invalidate_tracked_snapshots() -> Result<()> {
        let directory = fixture()?;
        let root = directory.path().canonicalize()?;
        let path = "value one.rs";
        fs::write(root.join(path), "UNIT=120000\nUNIT=160000\n")?;
        git(&root, &["add", path], &[])?;
        let snapshot = Snapshot::capture(root.clone(), GitRequest::Message)?;
        for file in [".gitignore", ".git/info/exclude"] {
            fs::write(root.join(file), "value one.rs\n")?;
            assert!(!snapshot.current());
            fs::write(root.join(file), "")?;
            assert!(snapshot.current());
        }
        commit(&root)?;
        let sha = revision(&root, "HEAD")?;
        for index in 0..6 {
            fs::write(root.join(path), format!("later {index}\n"))?;
            git(&root, &["add", path], &[])?;
            commit(&root)?;
        }
        git(&root, &["mv", path, "after.rs"], &[])?;
        commit(&root)?;
        let history = Snapshot::capture(
            root.clone(),
            GitRequest::History {
                commit: sha,
                path: path.into(),
                current_path: "after.rs".into(),
            },
        )?;
        assert!(history.text.contains("+UNIT=120000") && !history.text.contains("later"));
        fs::write(root.join(".gitignore"), "after.rs")?;
        assert!(!history.current());
        fs::write(root.join(".gitignore"), path)?;
        assert!(!history.current());
        assert!(
            Snapshot::capture(root.clone(), GitRequest::Explain(revision(&root, "HEAD")?)).is_err()
        );
        Ok(())
    }

    #[test]
    fn reject_link_modes_in_history_and_explanation() -> Result<()> {
        for mode in ["120000", "160000"] {
            let directory = fixture()?;
            let root = directory.path().canonicalize()?;
            let object = if mode == "160000" {
                revision(&root, "HEAD")?
            } else {
                git(&root, &["rev-parse", "HEAD:value one.rs"], &[])?
                    .trim()
                    .to_owned()
            };
            git(
                &root,
                &[
                    "update-index",
                    "--add",
                    "--cacheinfo",
                    mode,
                    &object,
                    "entry",
                ],
                &[],
            )?;
            assert!(Snapshot::capture(root.clone(), GitRequest::Message).is_err());
            commit(&root)?;
            let commit = revision(&root, "HEAD")?;
            assert!(Snapshot::capture(root.clone(), GitRequest::Explain(commit.clone())).is_err());
            assert!(
                Snapshot::capture(
                    root,
                    GitRequest::History {
                        commit,
                        path: "entry".into(),
                        current_path: "entry".into()
                    }
                )
                .is_err()
            );
        }
        Ok(())
    }

    #[test]
    fn nested_private_file_never_enters_a_patch() -> Result<()> {
        let directory = fixture()?;
        let root = directory.path().canonicalize()?;
        let nested = root.join("plugin");
        fs::create_dir(&nested)?;
        git(&nested, &["init", "-q"], &[])?;
        fs::write(nested.join(".env"), "NESTED-NOT-FOR-EXPORT")?;
        git(&nested, &["add", "-f", ".env"], &[])?;
        commit(&nested)?;
        git(&root, &["add", "plugin"], &[])?;
        for format in ["diff", "log"] {
            git(&root, &["config", "diff.submodule", format], &[])?;
            for request in [
                GitRequest::Message,
                GitRequest::Review {
                    staged: true,
                    paths: vec!["plugin".into()],
                },
            ] {
                assert!(Snapshot::capture(root.clone(), request).is_err());
            }
        }
        commit(&root)?;
        let commit = revision(&root, "HEAD")?;
        for request in [
            GitRequest::Branch("baseline".into()),
            GitRequest::Explain(commit.clone()),
            GitRequest::History {
                commit,
                path: "plugin".into(),
                current_path: "plugin".into(),
            },
        ] {
            assert!(Snapshot::capture(root.clone(), request).is_err());
        }
        Ok(())
    }

    #[test]
    fn commit_subject_is_not_diff_metadata() -> Result<()> {
        let directory = fixture()?;
        let root = directory.path().canonicalize()?;
        for subject in [
            "mode 120000",
            "mode 160000",
            "Binary files differ",
            "GIT binary patch",
        ] {
            fs::write(root.join("value one.rs"), format!("{subject} text\n"))?;
            git(
                &root,
                &[
                    "-c",
                    "user.name=Fixture",
                    "-c",
                    "user.email=test@localhost",
                    "commit",
                    "-qam",
                    subject,
                ],
                &[],
            )?;
            let sha = revision(&root, "HEAD")?;
            for request in [
                GitRequest::Explain(sha.clone()),
                GitRequest::History {
                    commit: sha,
                    path: "value one.rs".into(),
                    current_path: "value one.rs".into(),
                },
            ] {
                let snapshot = Snapshot::capture(root.clone(), request)?;
                assert!(snapshot.text.contains(subject) && !snapshot.text.contains('\0'));
            }
        }
        Ok(())
    }
}
