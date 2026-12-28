use anyhow::{Context, Result, ensure};
use smol::{io::AsyncWriteExt, process::Command};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    process::Stdio,
};
#[derive(Clone, Debug)]
pub struct RegisteredCopy {
    folder: crate::memory::Directory,
    metadata: Option<crate::memory::Directory>,
}

fn registration_path(path: &Path) -> Result<PathBuf> {
    #[cfg(windows)]
    hub_client::local::check_local_drive(path)?;
    let canonical = path.canonicalize()?;
    #[cfg(windows)]
    hub_client::local::check_local_drive(&canonical)?;
    Ok(canonical)
}

fn registration(root: &Path, copy: &Path) -> Result<PathBuf> {
    #[cfg(windows)]
    let (root, copy) = (
        crate::memory::physical_path(root)?,
        crate::memory::physical_path(copy)?,
    );
    let common = root.join(".git");
    #[cfg(windows)]
    hub_client::local::check_local_drive(&common)?;
    if root == copy {
        ensure!(
            common.is_dir() && common.canonicalize()? == common,
            "Invalid primary checkout"
        );
        return Ok(common);
    }
    let link = copy.join(".git");
    #[cfg(windows)]
    hub_client::local::check_local_drive(&link)?;
    ensure!(
        common.canonicalize()? == common && link.canonicalize()? == link && link.is_file(),
        "Missing linked worktree"
    );
    let pointer = std::fs::read_to_string(&link)?;
    let directory = registration_path(
        &copy.join(
            pointer
                .trim_end_matches(['\n', '\r'])
                .strip_prefix("gitdir: ")
                .context("Not a Git worktree")?,
        ),
    )?;
    ensure!(
        directory.parent() == Some(common.join("worktrees").as_path()),
        "Unrelated worktree"
    );
    let read = |file: &str| -> Result<PathBuf> {
        let path = directory.join(file);
        #[cfg(windows)]
        hub_client::local::check_local_drive(&path)?;
        let value = std::fs::read_to_string(path)?;
        registration_path(&directory.join(value.trim_end_matches(['\n', '\r'])))
    };
    ensure!(
        read("gitdir")? == link && read("commondir")? == common,
        "Registration changed"
    );
    Ok(directory)
}
impl RegisteredCopy {
    pub fn workspace(root: &Path) -> Result<Self> {
        Ok(Self {
            folder: crate::memory::Directory::capture(root)?,
            metadata: None,
        })
    }

    pub fn capture(root: &Path, copy: &Path) -> Result<Self> {
        let folder = crate::memory::Directory::capture(copy)?;
        let metadata = crate::memory::Directory::capture(&registration(root, copy)?)?;
        Ok(Self {
            folder,
            metadata: Some(metadata),
        })
    }
    pub fn matches(&self, root: &Path, copy: &Path) -> bool {
        self.folder.matches(copy)
            && match &self.metadata {
                None => root == copy,
                Some(metadata) => {
                    registration(root, copy).is_ok_and(|directory| metadata.matches(&directory))
                }
            }
    }
}

async fn git(root: &Path, args: &[&str], input: Option<&str>) -> Result<String> {
    let mut child = Command::new("git")
        .current_dir(root)
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.filemode=true",
            "-c",
            "diff.autoRefreshIndex=false",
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
fn patch_path(block: &str) -> Option<&str> {
    let path = block.lines().nth(3)?.strip_prefix("+++ b/")?;
    let path = path.strip_suffix('\t').unwrap_or(path);
    (!path.is_empty()
        && path.split('/').all(|part| !matches!(part, "" | "." | ".."))
        && !path.chars().any(char::is_control))
    .then_some(path)
}

pub fn supported_modes(patch: &str) -> bool {
    !patch.lines().any(|line| {
        [
            "old mode ",
            "new mode ",
            "new file mode ",
            "deleted file mode ",
        ]
        .iter()
        .any(|prefix| line.starts_with(prefix))
    })
}

async fn verify_mode(root: &Path, block: &str) -> Result<()> {
    let relative = patch_path(block).context("Unsupported path")?;
    let path = root.join(relative);
    let metadata = smol::fs::symlink_metadata(&path).await?;
    ensure!(
        metadata.is_file() && path.canonicalize()? == path,
        "Replaced path"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if metadata.permissions().mode() & 0o100 != 0 {
            "100755"
        } else {
            "100644"
        };
        let expected = block
            .lines()
            .nth(1)
            .and_then(|line| line.split_whitespace().last());
        ensure!(expected == Some(mode), "File mode changed");
        let entry = git(
            root,
            &[
                "--literal-pathspecs",
                "ls-files",
                "--stage",
                "-z",
                "--",
                relative,
            ],
            None,
        )
        .await?;
        ensure!(
            entry
                .split_once(' ')
                .is_some_and(|(value, _)| value == mode),
            "Index mode changed"
        );
        Ok(())
    }
    #[cfg(not(unix))]
    anyhow::bail!("Cannot verify file mode")
}

async fn exact_range(root: &Path, block: &str) -> Result<()> {
    let path = root.join(patch_path(block).context("Unsupported path")?);
    ensure!(path.canonicalize()? == path, "Replaced path");
    let file = smol::fs::read_to_string(path).await?;
    let (_, body) = block.split_once("\n@@ -").context("Missing range")?;
    let (range, changes) = body.split_once('\n').context("Missing changes")?;
    let range = range.split_once(' ').context("Missing end")?.0;
    let (first, count) = range.split_once(',').unwrap_or((range, "1"));
    let count = count.parse::<usize>()?;
    let mut before = String::new();
    let mut old = false;
    for line in changes.split_inclusive('\n') {
        if line.starts_with('\\') {
            if old {
                ensure!(before.pop() == Some('\n'), "Missing newline");
            }
        } else {
            old = line.starts_with([' ', '-']);
            if old {
                before.push_str(line.get(1..).context("Invalid line")?);
            }
        }
    }
    let lines: Vec<_> = file.split_inclusive('\n').collect();
    let expected: Vec<_> = before.split_inclusive('\n').collect();
    ensure!(expected.len() == count, "Incomplete range");
    if count == 0 {
        ensure!(file.is_empty() && first == "0", "Ambiguous insertion");
    } else {
        let start = first
            .parse::<usize>()?
            .checked_sub(1)
            .context("Invalid range")?;
        let mut matches = lines
            .windows(count)
            .enumerate()
            .filter(|(_, slice)| *slice == expected);
        ensure!(
            matches.next().map(|(index, _)| index) == Some(start) && matches.next().is_none(),
            "Conflict or ambiguous range"
        );
    }
    Ok(())
}

#[derive(Debug)]
pub struct Transfer {
    registration: Option<RegisteredCopy>,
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
        let registration = source
            .starts_with(target.join(".agent-hub-worktrees"))
            .then(|| RegisteredCopy::capture(target, source))
            .transpose()?;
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
        ensure!(supported_modes(&source.changes), "Unsupported file mode");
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
        ensure!(
            blocks.iter().all(|block| patch_path(block).is_some()),
            "Unsupported path"
        );
        Ok(Self {
            registration,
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
    pub fn matches_patch(&self, saved: &str) -> bool {
        let content = |patch: &str| {
            patch
                .split_inclusive('\n')
                .filter(|line| !line.starts_with("index "))
                .collect::<String>()
        };
        content(self.live_patch()) == content(saved)
    }
    pub fn live_patch(&self) -> &str {
        &self.source.changes
    }
    pub fn paths(&self) -> impl Iterator<Item = &str> {
        self.blocks.iter().filter_map(|block| patch_path(block))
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
        for &position in &selected {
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
                    && self
                        .registration
                        .as_ref()
                        .is_none_or(|copy| copy.matches(&self.target.path, &self.source.path))
                    && CopyState::read(&self.source.path, &self.base).await? == self.source
                    && CopyState::read(&self.target.path, &self.base).await? == self.target,
                "stale selection"
            );
            ensure!(
                git(
                    &self.source.path,
                    &["ls-files", "--others", "--exclude-standard"],
                    None
                )
                .await?
                .is_empty(),
                "Incomplete source"
            );
            for &position in &selected {
                let block = self.blocks.get(position).context("Missing block")?;
                verify_mode(&self.source.path, block).await?;
                verify_mode(&self.target.path, block).await?;
                exact_range(&self.target.path, block).await?;
            }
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
        ensure!(
            allowed()
                && self
                    .registration
                    .as_ref()
                    .is_none_or(|copy| copy.matches(&self.target.path, &self.source.path)),
            "review access changed"
        );
        git(
            &self.target.path,
            &["apply", "--whitespace=nowarn", "-"],
            Some(&patch),
        )
        .await?;
        Ok(())
    }
}

pub async fn verify_checkout(root: &Path, copy: &Path, branch: &str, sha: &str) -> Result<()> {
    ensure!(
        !branch.is_empty()
            && !branch.chars().any(char::is_control)
            && matches!(sha.len(), 40 | 64)
            && sha.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "Invalid checkout"
    );
    let registered = if root == copy {
        None
    } else {
        Some(RegisteredCopy::capture(root, copy)?)
    };
    let entries = git(root, &["worktree", "list", "--porcelain", "-z"], None).await?;
    let matches_copy = |line: &str| {
        let Some(path) = line.strip_prefix("worktree ") else {
            return false;
        };
        #[cfg(windows)]
        return crate::client::agent_hub::matches_root(path, copy.to_str().unwrap_or_default());
        #[cfg(not(windows))]
        return copy.to_str() == Some(path);
    };
    let head = format!("HEAD {sha}");
    let reference = format!("branch refs/heads/{branch}");
    let matches = entries
        .split("\0\0")
        .filter(|entry| {
            let mut fields = entry.split('\0');
            fields.next().is_some_and(matches_copy)
                && fields.next() == Some(head.as_str())
                && fields.next() == Some(reference.as_str())
        })
        .count();
    ensure!(
        matches == 1
            && git(copy, &["rev-parse", "HEAD"], None).await?.trim() == sha
            && git(copy, &["branch", "--show-current"], None).await?.trim() == branch
            && registered.is_none_or(|pin| pin.matches(root, copy)),
        "Wrong worktree"
    );
    Ok(())
}

pub struct CheckResult {
    pub script: crate::memory::ImportedFile,
    pub status: Option<i32>,
    pub output: String,
    pub truncated: bool,
}

pub fn trusted_runner(relative: &Path) -> Option<PathBuf> {
    #[cfg(not(unix))]
    {
        let _extension = relative.extension();
        None
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let program = match relative.extension()?.to_str()? {
            "py" => "/usr/bin/python3",
            "sh" => "/bin/sh",
            _ => return None,
        };
        let path = Path::new(program);
        let resolved = path.canonicalize().ok()?;
        if !resolved.starts_with("/usr/bin") && !resolved.starts_with("/bin") {
            return None;
        }
        for component in resolved
            .ancestors()
            .take_while(|path| path.parent().is_some())
        {
            let metadata = component.metadata().ok()?;
            let trusted = metadata.uid() == 0;
            // A user namespace can hide the owner of the read-only system mount.
            #[cfg(target_os = "linux")]
            let trusted = trusted
                || rustix::fs::statvfs(component)
                    .ok()?
                    .f_flag
                    .contains(rustix::fs::StatVfsMountFlags::RDONLY);
            if !trusted || metadata.mode() & 0o022 != 0 || metadata.mode() & 0o111 == 0 {
                return None;
            }
        }
        resolved.is_file().then_some(resolved)
    }
}

pub async fn run_check(
    root: &Path,
    relative: &Path,
    timeout: impl std::future::Future,
    allowed: impl FnOnce() -> bool,
) -> Result<CheckResult> {
    use smol::io::AsyncReadExt;
    use std::path::Component;
    let mut runner = Command::new(trusted_runner(relative).context("No trusted system runner")?);
    if relative
        .extension()
        .is_some_and(|extension| extension == "py")
    {
        runner.arg("-B");
    }
    ensure!(relative.components().all(|part|matches!(part,Component::Normal(name) if !name.as_encoded_bytes().starts_with(b"."))) && !relative.as_os_str().as_encoded_bytes().starts_with(b"-"),"Invalid check path");
    let script = crate::memory::ImportedFile::read(&root.join(relative), 1024 * 1024)?;
    ensure!(allowed() && script.current(), "Check changed");
    let mut child = runner
        .current_dir(root)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .arg(relative)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    const LIMIT: usize = 8192;
    async fn read(mut pipe: impl smol::io::AsyncRead + Unpin) -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        (&mut pipe)
            .take((LIMIT + 1) as u64)
            .read_to_end(&mut bytes)
            .await?;
        smol::io::copy(pipe, smol::io::sink()).await?;
        Ok(bytes)
    }
    let stdout = child.stdout.take().context("Missing stdout")?;
    let stderr = child.stderr.take().context("Missing stderr")?;
    smol::future::race(
        async {
            let (mut output, errors) = smol::future::try_zip(read(stdout), read(stderr)).await?;
            let status = child.status().await?.code();
            if !output.is_empty() && !errors.is_empty() {
                output.push(b'\n');
            }
            output.extend(errors);
            let truncated = output.len() > LIMIT;
            output.truncate(LIMIT);
            ensure!(script.current(), "Check changed");
            Ok(CheckResult {
                script,
                status,
                output: String::from_utf8_lossy(&output).into_owned(),
                truncated,
            })
        },
        async {
            drop(timeout.await);
            anyhow::bail!("Check timed out")
        },
    )
    .await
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
            let saved = plan
                .live_patch()
                .split_inclusive('\n')
                .filter(|line| !line.starts_with("index "))
                .collect::<String>();
            assert!(plan.matches_patch(&saved));
            assert!(!plan.matches_patch(&saved.replace("42", "43")));
            assert!(!plan.matches_patch(&format!("{saved}diff --git a/new b/new\n")));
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
    #[test]
    fn shell_check_is_a_single_path_and_requires_trust() -> Result<()> {
        smol::block_on(async {
            let temporary = tempfile::tempdir()?;
            let root = temporary.path().canonicalize()?;
            fs::create_dir(root.join("z"))?;
            let script = Path::new("z/test_25; echo bypass.sh");
            fs::write(root.join(script), "printf checked")?;
            assert!(
                run_check(&root, script, std::future::pending::<()>(), || false)
                    .await
                    .is_err()
            );
            let result = run_check(&root, script, std::future::pending::<()>(), || true).await?;
            assert_eq!(result.status, Some(0));
            assert_eq!(result.output.trim(), "checked");
            Ok(())
        })
    }

    #[test]
    fn selected_python_check_stays_in_registered_copy() -> Result<()> {
        smol::block_on(async {
            let temporary = tempfile::tempdir()?;
            let file = "проверка с пробелами.py";
            let (copy, root, sha) = make(
                temporary.path(),
                file,
                "print('wrong')\nraise SystemExit(1)",
            )
            .await?;
            verify_checkout(&root, &copy, "review/task-2", &sha).await?;
            assert!(verify_checkout(&root, &copy, "main", &sha).await.is_err());
            assert!(
                run_check(&root, Path::new(file), std::future::pending::<()>(), || {
                    false
                })
                .await
                .is_err()
            );
            assert!(
                run_check(
                    &root,
                    Path::new("../test.py"),
                    std::future::pending::<()>(),
                    || true
                )
                .await
                .is_err()
            );
            let failed = run_check(&root, Path::new(file), std::future::pending::<()>(), || {
                true
            })
            .await?;
            assert_eq!(failed.status, Some(1));
            fs::write(copy.join(file), "print('fixed')")?;
            let passed = run_check(&copy, Path::new(file), std::future::pending::<()>(), || {
                true
            })
            .await?;
            assert_eq!(passed.output.trim(), "fixed");
            assert_eq!(passed.status, Some(0));
            assert!(failed.script.current());
            Ok(())
        })
    }

    async fn make(root: &Path, file: &str, data: &str) -> Result<(PathBuf, PathBuf, String)> {
        let target = root.join("магазин");
        let source = target.join(".agent-hub-worktrees/2");
        fs::create_dir(&target)?;
        git(&target, &["init", "-b", "main"], None).await?;
        fs::write(target.join(file), data)?;
        git(&target, &["add", "."], None).await?;
        git(
            &target,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "commit",
                "-m",
                "base",
            ],
            None,
        )
        .await?;
        let base = git(&target, &["rev-parse", "HEAD"], None)
            .await?
            .trim()
            .to_owned();
        git(
            &target,
            &[
                "worktree",
                "add",
                "-b",
                "review/task-2",
                source.to_str().ok_or_else(|| anyhow::anyhow!("path"))?,
            ],
            None,
        )
        .await?;
        Ok((source, target, base))
    }
    #[test]
    fn same_context_in_another_section_is_not_the_selected_hunk() -> Result<()> {
        smol::block_on(async {
            let home = tempfile::tempdir()?;
            let part = "pre1\npre2\npre3\nanswer = 0\npost1\npost2\npost3\n";
            let original = format!("left:\n{part}right:\n{part}end\n");
            let (source, target, base) = make(home.path(), "calc", &original).await?;
            let local = original.replacen("answer = 0", "answer = 7", 1);
            fs::write(target.join("calc"), &local)?;
            fs::write(
                source.join("calc"),
                original.replacen("answer = 0", "answer = 42", 1),
            )?;
            let plan = Transfer::inspect(&source, &target, &base).await?;
            let res = plan.apply(&[0], || true).await;
            let actual = fs::read_to_string(target.join("calc"))?;
            assert_eq!(actual, local, "preflight must leave other section intact");
            assert!(res.is_err());
            Ok(())
        })
    }
    #[test]
    fn reject_mode_headers_even_for_empty_files() {
        for operation in ["new file mode", "deleted file mode", "old mode", "new mode"] {
            for mode in ["100644", "100755"] {
                assert!(!supported_modes(&format!(
                    "diff --git a/a b/a\n{operation} {mode}\n"
                )));
            }
        }
        assert!(supported_modes("+old mode 100755\n-new file mode 100644"));
    }

    #[cfg(unix)]
    #[test]
    fn incompatible_second_mode_prevents_whole_transfer() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        smol::block_on(async {
            let home = tempfile::tempdir()?;
            let before = "0\n".to_owned() + &"line\n".repeat(12) + "1\n";
            let (source, target, base) = make(home.path(), "value", &before).await?;
            fs::write(
                source.join("value"),
                before.replace('0', "42").replace('1', "7"),
            )?;
            git(&target, &["config", "core.filemode", "false"], None).await?;
            fs::set_permissions(target.join("value"), fs::Permissions::from_mode(0o755))?;
            let index = fs::read(target.join(".git/index"))?;
            let plan = Transfer::inspect(&source, &target, &base).await?;
            assert_eq!(plan.blocks().len(), 2);
            assert!(plan.apply(&[0, 1], || true).await.is_err());
            assert_eq!(fs::read_to_string(target.join("value"))?, before);
            assert_eq!(fs::read(target.join(".git/index"))?, index);
            fs::set_permissions(source.join("value"), fs::Permissions::from_mode(0o755))?;
            assert!(Transfer::inspect(&source, &target, &base).await.is_err());
            Ok(())
        })
    }

    #[test]
    fn spaced_path_is_identified_for_dirty_buffer_check() -> Result<()> {
        smol::block_on(async {
            let home = tempfile::tempdir()?;
            let file = "value one.rs";
            let (source, target, base) = make(home.path(), file, "41\n").await?;
            fs::write(source.join(file), "42\n")?;
            let plan = Transfer::inspect(&source, &target, &base).await?;
            let path = target.join(file);
            let res = plan
                .apply(&[0], || {
                    !plan
                        .paths()
                        .any(|file| path == target.join(file) || path == source.join(file))
                })
                .await;
            assert_eq!(fs::read_to_string(&path)?, "41\n");
            plan.apply(&[0], || true).await?;
            assert_eq!(fs::read_to_string(path)?, "42\n");
            assert!(res.is_err());
            Ok(())
        })
    }
    #[test]
    fn new_untracked_while_open_requires_reinspection() -> Result<()> {
        smol::block_on(async {
            let home = tempfile::tempdir()?;
            let (source, target, base) = make(home.path(), "calc", "41\n").await?;
            fs::write(source.join("calc"), "42\n")?;
            let plan = Transfer::inspect(&source, &target, &base).await?;
            fs::write(source.join("added"), "from another edit\n")?;
            let fresh = Transfer::inspect(&source, &target, &base).await;
            let res = plan.apply(&[0], || true).await;
            assert!(fresh.is_err() && res.is_err());
            Ok(())
        })
    }

    #[test]
    fn preview_preserves_index_bytes_after_same_content_save() -> Result<()> {
        smol::block_on(async {
            let home = tempfile::tempdir()?;
            let (source, target, base) = make(home.path(), "calc", "41\n").await?;
            fs::write(source.join("calc"), "47\n")?;
            let index = target.join(".git/index");
            let before = fs::read(&index)?;
            fs::write(target.join("replacement"), "41\n")?;
            fs::rename(target.join("replacement"), target.join("calc"))?;
            Transfer::inspect(&source, &target, &base).await?;
            assert_eq!(before, fs::read(index)?);
            Ok(())
        })
    }

    #[test]
    fn same_branch_clone_cannot_replace_the_registered_checkout() -> Result<()> {
        smol::block_on(async {
            let home = tempfile::tempdir()?;
            let (source, target, base) = make(home.path(), "calc", "41\n").await?;
            let name = source.to_str().context("missing path")?;
            let parent = target.to_str().context("missing parent")?;
            fs::write(source.join("calc"), "47\n")?;
            let plan = Transfer::inspect(&source, &target, &base).await?;
            fs::write(source.join("calc"), "41\n")?;
            git(&target, &["worktree", "remove", name], None).await?;
            git(
                home.path(),
                &["clone", "-q", "--no-local", parent, name],
                None,
            )
            .await?;
            git(&source, &["switch", "review/task-2"], None).await?;
            fs::write(source.join("calc"), "47\n")?;
            assert!(plan.apply(&[0], || true).await.is_err());
            assert!(Transfer::inspect(&source, &target, &base).await.is_err());
            assert_eq!(fs::read_to_string(target.join("calc"))?, "41\n");
            Ok(())
        })
    }
}
