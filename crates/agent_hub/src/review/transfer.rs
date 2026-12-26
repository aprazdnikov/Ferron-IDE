use anyhow::{Context, Result, ensure};
use smol::{io::AsyncWriteExt, process::Command};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    process::Stdio,
};
async fn git(root: &Path, args: &[&str], input: Option<&str>) -> Result<String> {
    let mut child = Command::new("git")
        .current_dir(root)
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.quotePath=false",
            "-c",
            "color.ui=false",
        ])
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    if let Some(text) = input {
        child
            .stdin
            .take()
            .context("missing stdin")?
            .write_all(text.as_bytes())
            .await?;
    }
    let output = child.output().await?;
    ensure!(output.status.success(), "Git refused operation");
    Ok(String::from_utf8(output.stdout)?)
}
#[derive(Debug, PartialEq, Eq)]
struct CopyState {
    path: PathBuf,
    identity: same_file::Handle,
    head: String,
    branch: String,
    index: String,
    changes: String,
}
impl CopyState {
    async fn read(path: &Path, base: &str) -> Result<Self> {
        let identity = same_file::Handle::from_path(path)?;
        ensure!(
            path.canonicalize()? == path
                && Path::new(
                    git(path, &["rev-parse", "--show-toplevel"], None)
                        .await?
                        .trim_end()
                ) == path,
            "wrong checkout"
        );
        let branch = git(path, &["symbolic-ref", "--short", "HEAD"], None).await?;
        let head = git(path, &["rev-parse", "HEAD"], None).await?;
        let index = git(path, &["ls-files", "--stage", "-z"], None).await?;
        ensure!(
            git(path, &["ls-files", "--unmerged"], None)
                .await?
                .is_empty(),
            "unmerged index"
        );
        let changes = git(
            path,
            &[
                "diff",
                "--full-index",
                "--no-renames",
                "--no-ext-diff",
                "--no-textconv",
                "--binary",
                "--src-prefix=a/",
                "--dst-prefix=b/",
                base,
                "--",
            ],
            None,
        )
        .await?;
        Ok(Self {
            path: path.into(),
            identity,
            head,
            branch,
            index,
            changes,
        })
    }
}
#[derive(Debug)]
pub struct Transfer {
    source: CopyState,
    target: CopyState,
    base: String,
    blocks: Vec<String>,
}
impl Transfer {
    pub async fn inspect(source: &Path, target: &Path, base: &str) -> Result<Self> {
        ensure!(
            matches!(base.len(), 40 | 64) && base.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "missing base"
        );
        let source = CopyState::read(source, base).await?;
        let target = CopyState::read(target, base).await?;
        ensure!(
            source.identity != target.identity && target.head.trim() == base,
            "wrong base"
        );
        ensure!(
            git(
                &source.path,
                &["ls-files", "--others", "--exclude-standard"],
                None
            )
            .await?
            .is_empty(),
            "untracked files require manual Git"
        );
        let mut blocks = Vec::new();
        let mut header = String::new();
        let mut in_hunk = false;
        for line in source.changes.split_inclusive('\n') {
            if line.starts_with("diff --git ") {
                header.clear();
                in_hunk = false;
            }
            if line.starts_with("@@ ") {
                ensure!(
                    header.lines().count() == 4
                        && header
                            .lines()
                            .nth(1)
                            .is_some_and(|index| index.starts_with("index ")
                                && (index.ends_with(" 100644") || index.ends_with(" 100755"))),
                    "unsupported file"
                );
                blocks.push(header.clone());
                in_hunk = true;
            }
            if in_hunk {
                blocks.last_mut().context("missing block")?.push_str(line);
            } else {
                ensure!(
                    ["diff --git ", "index ", "--- a/", "+++ b/"]
                        .iter()
                        .any(|prefix| line.starts_with(prefix)),
                    "manual Git required"
                );
                header.push_str(line);
            }
        }
        ensure!(!blocks.is_empty(), "no complete text changes");
        Ok(Self {
            source,
            target,
            base: base.into(),
            blocks,
        })
    }
    pub fn source_branch(&self) -> &str {
        self.source.branch.trim()
    }
    pub fn source_head(&self) -> &str {
        self.source.head.trim()
    }
    pub fn live_patch(&self) -> &str {
        &self.source.changes
    }
    pub fn paths(&self) -> impl Iterator<Item = &str> {
        self.blocks
            .iter()
            .filter_map(|block| block.lines().nth(3)?.strip_prefix("+++ b/"))
    }
    pub fn blocks(&self) -> &[String] {
        &self.blocks
    }
    pub fn branch(&self) -> &str {
        self.target.branch.trim()
    }
    pub async fn apply(&self, choice: &[usize], allowed: impl Fn() -> bool) -> Result<()> {
        let selected: BTreeSet<_> = choice.iter().copied().collect();
        ensure!(
            allowed() && !selected.is_empty() && selected.len() == choice.len(),
            "invalid selection"
        );
        let mut patch = String::new();
        let mut previous = None;
        for position in selected {
            let block = self.blocks.get(position).context("unknown hunk")?;
            let (header, body) = block.split_once("\n@@ ").context("incomplete patch")?;
            if previous != Some(header) {
                patch.push_str(header);
                patch.push('\n');
                previous = Some(header);
            }
            patch.push_str("@@ ");
            patch.push_str(body);
        }
        let verify = async || -> Result<()> {
            ensure!(
                allowed()
                    && CopyState::read(&self.source.path, &self.base).await? == self.source
                    && CopyState::read(&self.target.path, &self.base).await? == self.target,
                "stale selection"
            );
            Ok(())
        };
        verify().await?;
        git(
            &self.target.path,
            &["apply", "--check", "--whitespace=nowarn", "-"],
            Some(&patch),
        )
        .await?;
        verify().await?;
        ensure!(allowed(), "review access changed");
        git(
            &self.target.path,
            &["apply", "--whitespace=nowarn", "-"],
            Some(&patch),
        )
        .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    #[test]
    fn apply_conflict_writes_nothing() -> Result<()> {
        smol::block_on(async {
            let home = tempfile::tempdir()?;
            let source = home.path().join("source");
            let target = home.path().join("target");
            fs::create_dir(&source)?;
            git(&source, &["init", "-b", "main"], None).await?;
            for name in ["a", "b", "other"] {
                fs::write(source.join(name), "original\n")?;
            }
            git(&source, &["add", "."], None).await?;
            git(
                &source,
                &[
                    "-c",
                    "user.name=Fixture",
                    "-c",
                    "user.email=test@example.org",
                    "commit",
                    "-m",
                    "base",
                ],
                None,
            )
            .await?;
            git(home.path(), &["clone", "source", "target"], None).await?;
            let base = git(&source, &["rev-parse", "HEAD"], None).await?;
            fs::write(source.join("a"), "fixed\n")?;
            fs::write(source.join("b"), "also fixed\n")?;
            fs::write(target.join("other"), "local\n")?;
            fs::write(target.join("b"), "conflict\n")?;
            let plan = Transfer::inspect(&source, &target, base.trim()).await?;
            assert!(plan.apply(&[0, 1], || true).await.is_err());
            assert_eq!(fs::read_to_string(target.join("a"))?, "original\n");
            assert!(plan.apply(&[0], || false).await.is_err());
            plan.apply(&[0], || true).await?;
            assert_eq!(fs::read_to_string(target.join("a"))?, "fixed\n");
            assert_eq!(fs::read_to_string(target.join("other"))?, "local\n");
            assert_eq!(fs::read_to_string(target.join("b"))?, "conflict\n");
            assert!(plan.apply(&[0], || true).await.is_err());
            Ok(())
        })
    }
    #[test]
    fn selected_hunk_repairs_only_the_target_test() -> Result<()> {
        smol::block_on(async {
            let home = tempfile::tempdir()?;
            let source = home.path().join("worktree");
            let target = home.path().join("A/магазин");
            let sibling = home.path().join("B/магазин");
            fs::create_dir_all(&target)?;
            fs::create_dir_all(&sibling)?;
            fs::write(sibling.join("marker"), "B")?;
            git(&target, &["init", "-b", "main"], None).await?;
            let original = format!(
                "answer = 0\n{}assert answer == 42\n# original\n",
                "\n".repeat(12)
            );
            fs::write(target.join("check.py"), &original)?;
            fs::write(target.join("notes"), "base")?;
            git(&target, &["add", "."], None).await?;
            git(
                &target,
                &[
                    "-c",
                    "user.name=Fixture",
                    "-c",
                    "user.email=test@example.org",
                    "commit",
                    "-m",
                    "base",
                ],
                None,
            )
            .await?;
            git(&target, &["clone", "--bare", ".", "../../remote.git"], None).await?;
            git(
                &target,
                &["worktree", "add", "-b", "fix", "../../worktree"],
                None,
            )
            .await?;
            let head = git(&target, &["rev-parse", "HEAD"], None).await?;
            let index = git(&target, &["ls-files", "--stage"], None).await?;
            let passes = async |root: &Path| -> Result<bool> {
                let output = Command::new("python3")
                    .args(["-I", "check.py"])
                    .current_dir(root)
                    .output()
                    .await?;
                ensure!(
                    output.status.success()
                        || String::from_utf8_lossy(&output.stderr).contains("AssertionError"),
                    "fixture failed"
                );
                Ok(output.status.success())
            };
            fs::write(target.join("notes"), "local")?;
            assert!(!passes(&target).await?);
            fs::write(
                source.join("check.py"),
                original
                    .replace("= 0", "= 42")
                    .replace("original", "changed"),
            )?;
            assert!(passes(&source).await?);
            let plan = Transfer::inspect(&source, &target, head.trim()).await?;
            assert_eq!(plan.blocks().len(), 2);
            fs::write(source.join("notes"), "late")?;
            assert!(plan.apply(&[0], || true).await.is_err());
            assert!(!passes(&target).await?);
            fs::write(source.join("notes"), "base")?;
            let plan = Transfer::inspect(&source, &target, head.trim()).await?;
            plan.apply(&[0], || true).await?;
            assert!(passes(&target).await?);
            assert_eq!(
                fs::read_to_string(target.join("check.py"))?,
                original.replace("= 0", "= 42")
            );
            assert_eq!(git(&target, &["rev-parse", "HEAD"], None).await?, head);
            assert_eq!(git(&target, &["ls-files", "--stage"], None).await?, index);
            assert_eq!(fs::read_to_string(target.join("notes"))?, "local");
            assert_eq!(fs::read_to_string(sibling.join("marker"))?, "B");
            fs::write(source.join("notes"), [0, 1, 2])?;
            assert!(
                Transfer::inspect(&source, &target, head.trim())
                    .await
                    .is_err()
            );
            Ok(())
        })
    }
}
