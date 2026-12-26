use anyhow::{Context, Result, ensure};
use std::{
    collections::BTreeSet,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
fn git(root: &Path, args: &[&str], input: Option<&str>) -> Result<String> {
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
            .write_all(text.as_bytes())?;
    }
    let output = child.wait_with_output()?;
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
    fn read(path: &Path, base: &str) -> Result<Self> {
        let identity = same_file::Handle::from_path(path)?;
        ensure!(
            path.canonicalize()? == path
                && Path::new(git(path, &["rev-parse", "--show-toplevel"], None)?.trim_end())
                    == path,
            "wrong checkout"
        );
        let branch = git(path, &["symbolic-ref", "--short", "HEAD"], None)?;
        let head = git(path, &["rev-parse", "HEAD"], None)?;
        let index = git(path, &["ls-files", "--stage", "-z"], None)?;
        ensure!(
            git(path, &["ls-files", "--unmerged"], None)?.is_empty(),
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
        )?;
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
    pub fn inspect(source: &Path, target: &Path, base: &str) -> Result<Self> {
        ensure!(
            matches!(base.len(), 40 | 64) && base.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "missing base"
        );
        let source = CopyState::read(source, base)?;
        let target = CopyState::read(target, base)?;
        ensure!(
            source.identity != target.identity && target.head.trim() == base,
            "wrong base"
        );
        ensure!(
            git(
                &source.path,
                &["ls-files", "--others", "--exclude-standard"],
                None
            )?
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
    pub fn blocks(&self) -> &[String] {
        &self.blocks
    }
    pub fn branch(&self) -> &str {
        self.target.branch.trim()
    }
    pub fn apply(&self, choice: &[usize], allowed: impl Fn() -> bool) -> Result<()> {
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
        let verify = || -> Result<()> {
            ensure!(
                allowed()
                    && CopyState::read(&self.source.path, &self.base)? == self.source
                    && CopyState::read(&self.target.path, &self.base)? == self.target,
                "stale selection"
            );
            Ok(())
        };
        verify()?;
        git(
            &self.target.path,
            &["apply", "--check", "--whitespace=nowarn", "-"],
            Some(&patch),
        )?;
        verify()?;
        git(
            &self.target.path,
            &["apply", "--whitespace=nowarn", "-"],
            Some(&patch),
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    #[test]
    fn apply_conflict_writes_nothing() -> Result<()> {
        let home = tempfile::tempdir()?;
        let source = home.path().join("source");
        let target = home.path().join("target");
        fs::create_dir(&source)?;
        git(&source, &["init", "-b", "main"], None)?;
        for name in ["a", "b", "other"] {
            fs::write(source.join(name), "original\n")?;
        }
        git(&source, &["add", "."], None)?;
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
        )?;
        git(home.path(), &["clone", "source", "target"], None)?;
        let base = git(&source, &["rev-parse", "HEAD"], None)?;
        fs::write(source.join("a"), "fixed\n")?;
        fs::write(source.join("b"), "also fixed\n")?;
        fs::write(target.join("other"), "local\n")?;
        fs::write(target.join("b"), "conflict\n")?;
        let plan = Transfer::inspect(&source, &target, base.trim())?;
        assert!(plan.apply(&[0, 1], || true).is_err());
        assert_eq!(fs::read_to_string(target.join("a"))?, "original\n");
        assert!(plan.apply(&[0], || false).is_err());
        plan.apply(&[0], || true)?;
        assert_eq!(fs::read_to_string(target.join("a"))?, "fixed\n");
        assert_eq!(fs::read_to_string(target.join("other"))?, "local\n");
        assert_eq!(fs::read_to_string(target.join("b"))?, "conflict\n");
        assert!(plan.apply(&[0], || true).is_err());
        Ok(())
    }
}
