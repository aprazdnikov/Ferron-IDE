use crate::discovery::Installation;
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fmt,
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Active,
    Stale,
    Archived,
    All,
}

impl fmt::Display for Status {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Active => "active",
            Self::Stale => "stale",
            Self::Archived => "archived",
            Self::All => "all",
        })
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Decision,
    Progress,
    Context,
    Artifact,
}

impl fmt::Display for Kind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Decision => "decision",
            Self::Progress => "progress",
            Self::Context => "context",
            Self::Artifact => "artifact",
        })
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct Hit {
    pub key: String,
    pub title: String,
    pub excerpt: String,
    pub revision: u32,
    pub kind: Kind,
    pub status: Option<Status>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Entry {
    pub key: String,
    pub title: String,
    pub body: String,
    pub author: String,
    pub revision: u32,
    pub kind: Kind,
    pub status: Status,
    pub sources: Vec<String>,
    pub revisions: Vec<u32>,
    pub history_pruned: bool,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Draft {
    pub key: String,
    pub title: String,
    pub body: String,
    pub kind: Kind,
    pub expected_revision: u32,
    pub sources: Vec<String>,
}

pub(crate) fn physical_path(path: &Path) -> Result<PathBuf> {
    #[cfg(windows)]
    hub_client::local::check_local_drive(path)?;
    let canonical = path.canonicalize()?;
    #[cfg(windows)]
    hub_client::local::check_local_drive(&canonical)?;
    #[cfg(windows)]
    if let Some(regular) = canonical
        .to_str()
        .and_then(|value| value.strip_prefix(r"\\?\"))
        && matches!(Path::new(regular).components().next(),Some(std::path::Component::Prefix(prefix)) if matches!(prefix.kind(), std::path::Prefix::Disk(_)))
        && Path::new(regular) == path
    {
        return Ok(canonical);
    }
    ensure!(canonical == path, "Physical path changed");
    Ok(canonical)
}

#[derive(Clone, Debug)]
pub struct Directory {
    path: PathBuf,
    identity: Arc<same_file::Handle>,
    #[cfg(target_os = "linux")]
    changes: Arc<rustix::fd::OwnedFd>,
}

impl Directory {
    pub fn capture(path: &Path) -> Result<Self> {
        ensure!(
            path.is_absolute() && physical_path(path).is_ok() && path.is_dir(),
            "Project directory changed"
        );
        let identity = Arc::new(same_file::Handle::from_path(path)?);
        #[cfg(target_os = "linux")]
        let changes = {
            use rustix::fs::inotify::{self, CreateFlags, WatchFlags};
            let events = inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK)?;
            for ancestor in path.ancestors().filter(|item| item.parent().is_some()) {
                inotify::add_watch(
                    &events,
                    ancestor,
                    WatchFlags::MOVE_SELF | WatchFlags::DELETE_SELF | WatchFlags::DONT_FOLLOW,
                )?;
            }
            Arc::new(events)
        };
        let directory = Self {
            path: physical_path(path)?,
            identity,
            #[cfg(target_os = "linux")]
            changes,
        };
        directory.validate()?;
        Ok(directory)
    }

    pub fn same_directory(&self, other: &Self) -> bool {
        self.path == other.path && self.identity == other.identity
    }

    pub fn matches(&self, path: &Path) -> bool {
        if !physical_path(path).is_ok_and(|resolved| resolved == self.path)
            || !same_file::Handle::from_path(path).is_ok_and(|current| current == *self.identity)
        {
            return false;
        }
        // Never drain these events. Even a rename reversed during initialize invalidates consent.
        #[cfg(target_os = "linux")]
        if rustix::io::ioctl_fionread(&*self.changes) != Ok(0) {
            return false;
        }
        true
    }

    fn validate(&self) -> Result<()> {
        ensure!(self.matches(&self.path), "Project directory changed");
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct MemoryClient {
    installation: Installation,
    root: Directory,
    supports_read_only: bool,
    write_access: bool,
    cancelled: Arc<AtomicBool>,
    #[cfg(test)]
    store: Option<PathBuf>,
}

impl MemoryClient {
    pub fn new(installation: &Installation, root: &Path, supports_read_only: bool) -> Result<Self> {
        Self::for_directory(installation, Directory::capture(root)?, supports_read_only)
    }

    pub fn for_directory(
        installation: &Installation,
        root: Directory,
        supports_read_only: bool,
    ) -> Result<Self> {
        root.validate()?;
        Ok(Self {
            installation: installation.clone(),
            root,
            supports_read_only,
            write_access: false,
            cancelled: Arc::default(),
            #[cfg(test)]
            store: None,
        })
    }

    pub fn with_write_access(mut self) -> Self {
        self.write_access = true;
        self
    }

    pub fn with_cancellation(mut self, token: Arc<AtomicBool>) -> Self {
        self.cancelled = token;
        self
    }

    pub fn search(&self, query: &str, status: Status) -> Result<Vec<Hit>> {
        #[derive(Deserialize)]
        struct Search {
            hits: Vec<Hit>,
        }
        ensure!(query.len() <= 512, "Search exceeds 512 bytes");
        let mut results: Search = serde_json::from_value(self.call(
            "memory_search",
            json!({"query":query,"limit":20,"status":status}),
        )?)?;
        // Hub filters hits by status but returns the actual status only in memory_get.
        if status != Status::All {
            for hit in &mut results.hits {
                hit.status = Some(status);
            }
        }
        Ok(results.hits)
    }

    pub fn get(&self, key: &str, revision: Option<u32>) -> Result<Entry> {
        let mut arguments = json!({"key":key});
        if let Some(revision) = revision {
            arguments["revision"] = json!(revision);
        }
        let entry: Entry = serde_json::from_value(self.call("memory_get", arguments)?)?;
        ensure!(
            entry.key == key && revision.is_none_or(|value| value == entry.revision),
            "Unexpected memory revision"
        );
        Ok(entry)
    }

    pub fn confirm_relevance(&self, original: &Entry) -> Result<Option<Entry>> {
        ensure!(
            self.write_access && original.status == Status::Stale,
            "Cannot confirm this entry"
        );
        let response = self.call("memory_confirm", json!({
            "key": original.key, "expected_revision": original.revision, "expected_status": "stale"
        }));
        let current = match response {
            Ok(value) => serde_json::from_value::<Entry>(value).ok(),
            Err(error) if error.is::<MissingConfirmation>() => return Ok(None),
            Err(_) => None,
        };
        if let Some(entry) = current.filter(|entry| confirms_relevance(original, entry)) {
            return Ok(Some(entry));
        }
        let entry = self.get(&original.key, None)?;
        ensure!(
            confirms_relevance(original, &entry),
            "Memory changed. Reload the current entry."
        );
        Ok(Some(entry))
    }

    pub fn write(&self, draft: &Draft) -> Result<u32> {
        ensure!(self.write_access, "Project memory is read-only");
        let saved = self.call("memory_write", serde_json::to_value(draft)?)?;
        let revision = draft
            .expected_revision
            .checked_add(1)
            .context("Revision overflow")?;
        ensure!(
            saved["key"] == draft.key && saved["revision"] == revision,
            "Unexpected saved revision. Reload before retrying"
        );
        Ok(revision)
    }

    #[expect(
        clippy::disallowed_methods,
        reason = "The background worker owns and reaps the MCP child on timeout or cancellation"
    )]
    fn call(&self, name: &'static str, arguments: Value) -> Result<Value> {
        ensure!(
            !self.cancelled.load(Ordering::Acquire),
            "Memory request cancelled"
        );
        self.root.validate()?;
        let mut command = self.installation.command()?;
        command
            .arg("--memory-mcp")
            .arg("--project-dir")
            .arg(&self.root.path)
            .args(["--actor", "ferron"]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let metadata = self.root.identity.as_file().metadata()?;
            command
                .arg("--project-identity")
                .arg(format!("{}:{}", metadata.dev(), metadata.ino()));
        }
        if !matches!(name, "memory_write" | "memory_confirm") && self.supports_read_only {
            command.arg("--read-only");
        }
        #[cfg(test)]
        if let Some(store) = &self.store {
            command.arg("--store-dir").arg(store);
        }

        self.root.validate()?;
        ensure!(
            !self.cancelled.load(Ordering::Acquire),
            "Memory request cancelled"
        );
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let result = (|| {
            let input = child.stdin.take().context("Missing Hub stdin")?;
            let output = child.stdout.take().context("Missing Hub stdout")?;
            let (sender, receiver) = mpsc::channel();
            let cancelled = self.cancelled.clone();
            let root = self.root.clone();
            let deadline = Instant::now() + Duration::from_secs(8);
            thread::Builder::new().spawn(move || {
                let response = exchange(input, output, name, arguments, &cancelled, &root);
                // The caller drops the receiver on cancellation or timeout.
                sender.send(response).unwrap_or_else(drop);
            })?;
            loop {
                ensure!(
                    !self.cancelled.load(Ordering::Acquire),
                    "Memory request cancelled"
                );
                ensure!(
                    Instant::now() < deadline,
                    "Hub memory timed out. Reload before retrying"
                );
                match receiver.recv_timeout(Duration::from_millis(25)) {
                    Ok(response) => return response,
                    Err(mpsc::RecvTimeoutError::Disconnected) => bail!("Hub memory worker stopped"),
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                }
            }
        })();
        if child.try_wait()?.is_none() {
            child.kill()?;
            child.wait()?;
        }
        self.root.validate()?;
        result
    }
}

fn confirms_relevance(original: &Entry, current: &Entry) -> bool {
    original.status == Status::Stale
        && current.status == Status::Active
        && original.key == current.key
        && original.revision == current.revision
        && original.title == current.title
        && original.body == current.body
        && original.kind == current.kind
        && original.sources == current.sources
}

#[derive(Debug)]
struct MissingConfirmation;
impl fmt::Display for MissingConfirmation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Memory confirmation unavailable")
    }
}
impl std::error::Error for MissingConfirmation {}

fn exchange(
    mut input: impl Write,
    output: impl Read,
    name: &str,
    arguments: Value,
    cancelled: &AtomicBool,
    root: &Directory,
) -> Result<Value> {
    let mut output = BufReader::new(output.take(1024 * 1024));
    let mut receive = |id: u32| -> Result<Value> {
        let mut line = String::new();
        output.read_line(&mut line)?;
        ensure!(
            line.ends_with('\n'),
            "Missing or oversized Hub memory response"
        );
        let mut response: Value = serde_json::from_str(&line)?;
        ensure!(
            response["jsonrpc"] == "2.0" && response["id"] == id,
            "Unexpected Hub message"
        );
        if let Some(message) = response["error"]["message"].as_str() {
            bail!("Hub memory: {message}");
        }
        ensure!(response["result"].is_object(), "Missing Hub result");
        Ok(response["result"].take())
    };
    let initialize = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
        "protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"ferron","version":env!("CARGO_PKG_VERSION")}
    }});
    writeln!(input, "{initialize}")?;
    input.flush()?;
    let initialized = receive(1)?;
    ensure!(
        initialized["protocolVersion"] == "2025-06-18"
            && initialized["capabilities"]["tools"].is_object(),
        "Unsupported Hub memory protocol"
    );
    let ready = json!({"jsonrpc":"2.0","method":"notifications/initialized"});
    let request = json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":name,"arguments":arguments}});
    ensure!(
        !cancelled.load(Ordering::Acquire),
        "Memory request cancelled"
    );
    root.validate()?;
    writeln!(input, "{ready}")?;
    if name == "memory_confirm" {
        let list = json!({"jsonrpc":"2.0","id":3,"method":"tools/list","params":{}});
        writeln!(input, "{list}")?;
        input.flush()?;
        let tools = receive(3)?;
        if !tools["tools"]
            .as_array()
            .is_some_and(|tools| tools.iter().filter(|tool| tool["name"] == name).count() == 1)
        {
            return Err(MissingConfirmation.into());
        }
        root.validate()?;
        ensure!(
            !cancelled.load(Ordering::Acquire),
            "Memory request cancelled"
        );
    }
    writeln!(input, "{request}")?;
    input.flush()?;
    drop(input);
    let mut result = receive(2)?;
    root.validate()?;
    if result["isError"] == true {
        bail!(
            "{}",
            result["content"][0]["text"]
                .as_str()
                .unwrap_or("Hub memory request failed")
        );
    }
    ensure!(
        result["structuredContent"].is_object(),
        "Missing Hub memory data"
    );
    Ok(result["structuredContent"].take())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn legacy_memory_never_receives_confirmation() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let root = Directory::capture(directory.path())?;
        let responses = concat!(
            r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}}}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":3,"result":{"tools":[{"name":"memory_write"}]}}"#,
            "\n"
        );
        let mut sent = Vec::new();
        let reply = exchange(
            &mut sent,
            responses.as_bytes(),
            "memory_confirm",
            json!({}),
            &AtomicBool::new(false),
            &root,
        );
        assert!(reply.is_err_and(|error| error.is::<MissingConfirmation>()));
        assert!(!String::from_utf8(sent)?.contains("tools/call"));
        Ok(())
    }

    #[test]
    fn confirming_memory_requires_unchanged_sources_and_revision() {
        let original = Entry {
            key: "ledger".into(),
            title: "test".into(),
            body: "text".into(),
            author: "user".into(),
            revision: 2,
            kind: Kind::Decision,
            status: Status::Stale,
            sources: vec!["source".into(); 8],
            revisions: vec![1, 2],
            history_pruned: false,
        };
        let mut current = original.clone();
        current.status = Status::Active;
        assert!(confirms_relevance(&original, &current));
        current.revision += 1;
        assert!(!confirms_relevance(&original, &current));
        current.revision -= 1;
        current.sources.clear();
        assert!(!confirms_relevance(&original, &current));
        current.status = Status::Archived;
        assert!(!confirms_relevance(&original, &current));
    }

    fn draft() -> Draft {
        Draft {
            key: "decision".into(),
            expected_revision: 0,
            title: "Test decision".into(),
            body: "First".into(),
            kind: Kind::Decision,
            sources: vec!["user: test".into()],
        }
    }

    #[cfg(unix)]
    #[test]
    fn replaced_directory_cannot_read_or_write() -> Result<()> {
        use std::os::unix::fs::{PermissionsExt as _, symlink};
        let directory = tempfile::tempdir()?;
        let binary = directory.path().join("hub");
        fs::write(&binary, "#!/bin/sh\ntouch called\n")?;
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700))?;
        let root = directory.path().join("A");
        let other = directory.path().join("B");
        fs::create_dir(&root)?;
        fs::create_dir(&other)?;
        let installation = crate::discovery::discover(Some(&binary), &[])?;
        let client = MemoryClient::new(&installation, &root, true)?.with_write_access();
        fs::rename(&root, directory.path().join("original"))?;
        symlink(&other, &root)?;
        assert!(client.get("decision", None).is_err());
        assert!(client.write(&draft()).is_err());
        fs::remove_file(&root)?;
        fs::create_dir(&root)?;
        assert!(client.search("", Status::All).is_err());
        assert!(!directory.path().join("called").exists());
        assert_eq!(fs::read_dir(other)?.count(), 0);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn temporary_swap_invalidates_initialize_and_late_results() -> Result<()> {
        struct Barrier<'a> {
            path: &'a Path,
            after: usize,
            sent: Vec<u8>,
        }
        impl Write for Barrier<'_> {
            fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
                self.sent.write(data)
            }
            fn flush(&mut self) -> std::io::Result<()> {
                self.after -= 1;
                if self.after == 0 {
                    let before = self.path.with_file_name("before");
                    fs::rename(self.path, &before)?;
                    std::os::unix::fs::symlink(self.path.with_file_name("B"), self.path)?;
                    fs::remove_file(self.path)?;
                    fs::rename(before, self.path)?;
                }
                Ok(())
            }
        }
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("A");
        fs::create_dir(&path)?;
        fs::create_dir(directory.path().join("B"))?;
        let responses = concat!(
            r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}}}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":2,"result":{"structuredContent":{"key":"decision","revision":2}}}"#,
            "\n"
        );
        for method in ["memory_get", "memory_write"] {
            for after in [1, 2] {
                let root = Directory::capture(&path)?;
                let mut barrier = Barrier {
                    path: &path,
                    after,
                    sent: Vec::new(),
                };
                let result = exchange(
                    &mut barrier,
                    responses.as_bytes(),
                    method,
                    json!({"key":"decision"}),
                    &AtomicBool::default(),
                    &root,
                );
                assert_eq!(
                    result.expect_err("changed root").to_string(),
                    "Project directory changed"
                );
                assert_eq!(
                    String::from_utf8(barrier.sent)?.contains("tools/call"),
                    after == 2
                );
                assert!(!root.matches(&path));
                assert!(root.same_directory(&Directory::capture(&path)?));
            }
        }
        Ok(())
    }

    #[test]
    fn memory_conflict_keeps_draft() -> Result<()> {
        let response = concat!(
            r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}}}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":2,"result":{"isError":true,"content":[{"type":"text","text":"changed: expected revision 0, current revision 1"}]}}"#,
            "\n"
        );
        let original = draft();
        let mut requests = Vec::new();
        let error = exchange(
            &mut requests,
            response.as_bytes(),
            "memory_write",
            serde_json::to_value(&original)?,
            &AtomicBool::new(false),
            &Directory::capture(&std::env::current_dir()?)?,
        )
        .expect_err("conflicting write");
        assert!(error.to_string().contains("current revision 1"));
        let requests = String::from_utf8(requests)?;
        assert_eq!(requests.matches("memory_write").count(), 1);
        assert_eq!(original, draft());
        Ok(())
    }

    #[test]
    #[ignore = "set FERRON_TEST_HUB to the absolute path of a Hub build"]
    #[expect(
        clippy::disallowed_methods,
        reason = "Standalone synchronous Git fixture setup without an application executor"
    )]
    fn two_roots_memory_isolated() -> Result<()> {
        #[cfg(unix)]
        let _fixture = crate::test_support::executable_fixture()?;
        let executable =
            PathBuf::from(std::env::var_os("FERRON_TEST_HUB").context("Missing FERRON_TEST_HUB")?);
        let installation = crate::discovery::discover(Some(&executable), &[])?;
        let temp = tempfile::tempdir()?;
        let store = temp.path().join("store");
        let project = |relative: &str| -> Result<MemoryClient> {
            let path = temp.path().join(relative);
            fs::create_dir_all(&path)?;
            let mut client = MemoryClient::new(&installation, &path, true)?;
            client.store = Some(store.clone());
            Ok(client)
        };
        let first = project("one/проект test")?;
        let second = project("two/проект test")?;
        let worktree = project("worktree")?;
        let git = |arguments: &[&str]| -> Result<()> {
            let output = std::process::Command::new("git")
                .current_dir(temp.path())
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", temp.path().join("empty-config"))
                .args(arguments)
                .output()?;
            ensure!(
                output.status.success(),
                "Git setup failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            Ok(())
        };
        git(&["init", "one/проект test"])?;
        git(&[
            "-C",
            "one/проект test",
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "--allow-empty",
            "-m",
            "Initial",
        ])?;
        git(&["clone", "one/проект test", "two/проект test"])?;
        git(&[
            "-C",
            "one/проект test",
            "worktree",
            "add",
            "--detach",
            "../../worktree",
        ])?;
        let mut update = draft();
        assert!(first.write(&update).is_err());
        assert!(first.search("", Status::All)?.is_empty());
        let writer = first.clone().with_write_access();
        assert_eq!(writer.write(&update)?, 1);
        assert!(second.search("", Status::All)?.is_empty());
        assert!(worktree.search("", Status::All)?.is_empty());
        update.body = "Second".into();
        let conflict = writer.write(&update).expect_err("stale revision");
        assert!(conflict.to_string().contains("current revision 1"));
        assert_eq!(update.body, "Second");
        update.expected_revision = 1;
        assert_eq!(writer.write(&update)?, 2);
        assert_eq!(first.get(&update.key, Some(1))?.body, "First");
        let latest = first.get(&update.key, None)?;
        assert_eq!(latest.status, Status::Active);
        assert_eq!(latest.sources, update.sources);
        assert_eq!(latest.revisions.len(), 2);
        assert_eq!(first.search("Second", Status::Active)?.len(), 1);

        assert!(worktree.search("", Status::All)?.is_empty());
        assert!(
            writer
                .with_cancellation(Arc::new(AtomicBool::new(true)))
                .write(&update)
                .is_err()
        );
        Ok(())
    }
}

#[derive(Clone)]
pub struct ImportedFile {
    identity: Arc<same_file::Handle>,
    path: PathBuf,
    content: Arc<str>,
}

impl ImportedFile {
    pub fn read(path: &Path, limit: usize) -> Result<Self> {
        ensure!(
            physical_path(path).is_ok() && path.is_file(),
            "Invalid source"
        );
        let file = std::fs::File::open(path)?;
        ensure!(file.metadata()?.is_file(), "Invalid source");
        let identity = same_file::Handle::from_file(file.try_clone()?)?;
        let mut content = String::new();
        file.take(limit as u64 + 1).read_to_string(&mut content)?;
        ensure!(content.len() <= limit, "Source too long");
        ensure!(
            physical_path(path).is_ok() && identity == same_file::Handle::from_path(path)?,
            "Source replaced"
        );
        Ok(Self {
            identity: Arc::new(identity),
            path: path.into(),
            content: content.into(),
        })
    }

    pub fn text(&self) -> &str {
        &self.content
    }

    pub fn current(&self) -> bool {
        Self::read(&self.path, self.content.len())
            .is_ok_and(|new| self.identity == new.identity && self.content == new.content)
    }
}

#[test]
fn imported_file_requires_original_identity_and_contents() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().canonicalize()?.join("source");
    std::fs::write(&path, "43")?;
    let original = ImportedFile::read(&path, 2)?;
    assert!(original.current());
    std::fs::write(&path, "99")?;
    assert!(!original.current());
    std::fs::rename(&path, dir.path().join("old"))?;
    std::fs::write(&path, "43")?;
    assert!(!original.current());
    std::fs::remove_file(path)?;
    assert!(!original.current());
    Ok(())
}
