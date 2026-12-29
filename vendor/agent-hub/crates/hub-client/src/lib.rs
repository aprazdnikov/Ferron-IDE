//! One synchronous connection per project. Drop on transport failure.
//! Connection establishment and access proof belong to the host.
#[cfg(any(target_os = "macos", windows, target_os = "linux"))]
pub use hub_local as local;
mod access;
use access::{Call, Session};
use hub_protocol::{
    Event, Failure, Hello, Kind, Method, ProjectId, Reply, Request, Response, Rpc, RpcError,
    Subscribe, View, Welcome, read, write,
};
use serde_json::Value;
use std::io::{BufRead, Write};
#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    Protocol(Kind),
    Remote(RpcError),
}
impl From<Kind> for Error {
    fn from(k: Kind) -> Self {
        Self::Protocol(k)
    }
}
impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}
impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Self::Io(e.into())
    }
}
type Result<T> = std::result::Result<T, Error>;
pub struct Client<R, W> {
    reader: R,
    writer: W,
    id: u64,
    welcome: Option<Welcome>,
    view: Option<View>,
    subscription: Option<ProjectId>,
    access: Option<Session>,
    clock: Box<dyn Fn() -> jiff::Timestamp + Send + Sync>,
}
impl<R: BufRead, W: Write> Client<R, W> {
    pub fn new(reader: R, writer: W) -> Self {
        Self::with_clock(reader, writer, jiff::Timestamp::now)
    }
    /// Use a controlled UTC clock when replaying recorded access decisions.
    pub fn with_clock(
        reader: R,
        writer: W,
        clock: impl Fn() -> jiff::Timestamp + Send + Sync + 'static,
    ) -> Self {
        Self {
            reader,
            writer,
            id: 0,
            welcome: None,
            view: None,
            subscription: None,
            access: None,
            clock: Box::new(clock),
        }
    }
    pub fn hello(&mut self) -> Result<Welcome> {
        self.negotiate("1.0")
    }
    pub fn hello_write(&mut self) -> Result<Welcome> {
        self.negotiate("1.1")
    }
    /// Negotiate only the remote transport. Verify the profile before sending a binding.
    pub fn hello_remote(&mut self) -> Result<Welcome> {
        if self.id != 0 {
            return Err(Kind::Unsupported.into());
        }
        let reply = self.exchange(&Hello {
            client: "ferron-remote".into(),
            min_version: "1.9".into(),
            max_version: "1.9".into(),
        })?;
        let mut profiles = reply
            .capabilities
            .iter()
            .filter_map(|s| s.strip_prefix("remote.profile."));
        if reply.version != "1.9"
            || reply.limits.frame_bytes as usize != hub_protocol::MAX
            || !reply.capabilities.iter().any(|s| s == "remote")
            || reply
                .capabilities
                .iter()
                .any(|s| matches!(s.as_str(), "acp" | "mcp" | "desktop.open"))
            || !profiles
                .next()
                .is_some_and(|p| p.len() == 64 && p.bytes().all(|b| b.is_ascii_hexdigit()))
            || profiles.next().is_some()
        {
            return Err(Kind::IncompatibleVersion.into());
        }
        self.welcome = Some(reply.clone());
        Ok(reply)
    }
    pub fn hello_g08(&mut self) -> Result<Welcome> {
        self.negotiate("1.9")
    }
    pub fn hello_g07(&mut self) -> Result<Welcome> {
        self.negotiate("1.8")
    }
    pub fn hello_g06(&mut self) -> Result<Welcome> {
        self.negotiate("1.7")
    }
    pub fn hello_review(&mut self) -> Result<Welcome> {
        self.negotiate("1.6")
    }
    pub fn hello_git_context(&mut self) -> Result<Welcome> {
        self.negotiate("1.5")
    }
    pub fn hello_git(&mut self) -> Result<Welcome> {
        self.negotiate("1.4")
    }
    pub fn hello_confirm(&mut self) -> Result<Welcome> {
        self.negotiate("1.3")
    }
    pub fn hello_context(&mut self) -> Result<Welcome> {
        self.negotiate("1.2")
    }
    fn negotiate(&mut self, max: &str) -> Result<Welcome> {
        if self.id != 0 {
            return Err(Kind::Unsupported.into());
        }
        let reply = self.exchange(&Hello {
            client: "ferron".into(),
            min_version: "1.0".into(),
            max_version: max.into(),
        })?;
        if reply.version != "1.0"
            && reply.version != max
            && !matches!(
                (max, reply.version.as_str()),
                ("1.2" | "1.3", "1.1")
                    | ("1.3", "1.2")
                    | ("1.4", "1.1" | "1.2" | "1.3")
                    | ("1.5", "1.1" | "1.2" | "1.3" | "1.4")
                    | (
                        "1.9",
                        "1.1" | "1.2" | "1.3" | "1.4" | "1.5" | "1.6" | "1.7" | "1.8"
                    )
                    | ("1.8", "1.1" | "1.2" | "1.3" | "1.4" | "1.5" | "1.6" | "1.7")
                    | ("1.7", "1.1" | "1.2" | "1.3" | "1.4" | "1.5" | "1.6")
                    | ("1.6", "1.1" | "1.2" | "1.3" | "1.4" | "1.5")
            )
        {
            return Err(Kind::IncompatibleVersion.into());
        }
        self.welcome = Some(reply.clone());
        Ok(reply)
    }
    pub fn view(&self) -> Option<&View> {
        self.view.as_ref()
    }
    pub fn subscribe(&mut self, project_id: ProjectId) -> Result<()> {
        self.supports::<Subscribe>()?;
        self.access
            .as_ref()
            .ok_or(Kind::AccessDenied)?
            .require(&project_id, Subscribe::CAPABILITY)?;
        self.view = None;
        let view = self.exchange(&Subscribe { project_id })?;
        self.subscription = Some(view.project_id.clone());
        self.view = Some(view);
        Ok(())
    }
    pub fn recover_second_opinion(
        &mut self,
        command: &hub_protocol::g06::SecondOpinion,
    ) -> Result<hub_protocol::Receipt> {
        self.supports::<hub_protocol::g06::SecondOpinion>()?;
        command.authorize(self.access.as_ref())?;
        let receipt = self.call(hub_protocol::OperationGet {
            project_id: command.preview.project_id.clone(),
            operation_id: command.operation_id.clone(),
        })?;
        command.check(&receipt)?;
        Ok(receipt)
    }
    pub fn recover_assign(
        &mut self,
        command: &hub_protocol::g06::Assign,
    ) -> Result<hub_protocol::Receipt> {
        self.supports::<hub_protocol::g06::Assign>()?;
        command.authorize(self.access.as_ref())?;
        let receipt = self.call(hub_protocol::OperationGet {
            project_id: command.preview.project_id.clone(),
            operation_id: command.operation_id.clone(),
        })?;
        command.check(&receipt)?;
        Ok(receipt)
    }
    /// Recover only by UUID. Use the current project binding for the same physical project.
    pub fn recover_rework(
        &mut self,
        command: &hub_protocol::review::Rework,
    ) -> Result<hub_protocol::Receipt> {
        self.supports::<hub_protocol::review::Rework>()?;
        command.authorize(self.access.as_ref())?;
        let receipt = self.call(hub_protocol::OperationGet {
            project_id: command.project_id.clone(),
            operation_id: command.operation_id.clone(),
        })?;
        command.verify_receipt(&receipt)?;
        Ok(receipt)
    }
    /// Read all pages at one revision. After `StaleRevision`, subscribe again
    /// and restart from the beginning. Never expose a partial list on error.
    pub fn messages_all(
        &mut self,
        project_id: ProjectId,
        task_id: String,
    ) -> Result<hub_protocol::MessagesReply> {
        let mut query = hub_protocol::MessagesList {
            project_id,
            task_id,
            offset: None,
            limit: None,
            expected_revision: None,
        };
        let mut all = self.call(query.clone())?;
        query.expected_revision = Some(all.revision);
        while let Some(next) = all.next_offset {
            query.offset = Some(next);
            let page = self.call(query.clone())?;
            if page.rules_revision.0 != all.rules_revision.0
                || page.paused != all.paused
                || page.allowed_actions != all.allowed_actions
            {
                self.view = None;
                return Err(Kind::StaleRevision.into());
            }
            all.messages.extend(page.messages);
            all.next_offset = page.next_offset;
        }
        Ok(all)
    }
    fn install(&mut self, mut view: View) {
        view.restrict_actions();
        self.view = Some(view);
    }
    pub fn request_session(
        &mut self,
        request: hub_protocol::AccessRequest,
    ) -> Result<hub_protocol::Access> {
        self.call(hub_protocol::SessionRequest(request))
    }
    fn supports<M: Method>(&self) -> Result<()> {
        let hello = self.welcome.as_ref().ok_or(Kind::Unavailable)?;
        if M::CAPABILITY == "execution.second_opinion"
            && (hello.version != "1.9"
                || !hello.capabilities.iter().any(|c| c == "handoff")
                || !hello.capabilities.iter().any(|c| c == M::CAPABILITY)
                || hello.capabilities.iter().any(|c| c == "remote"))
        {
            return Err(Kind::Unsupported.into());
        }
        if matches!(
            M::NAME,
            "access.session" | "templates.receipt" | "automation.receipt"
        ) && (hello.version != "1.9" || !hello.capabilities.iter().any(|c| c == M::NAME))
        {
            return Err(Kind::Unsupported.into());
        }
        if M::NAME == "automation.page"
            && !hello.capabilities.iter().any(|c| c == "automation.pages")
        {
            return Err(Kind::Unsupported.into());
        }
        if M::NAME == "desktop.open" && hello.capabilities.iter().any(|c| c == "remote") {
            return Err(Kind::Unsupported.into());
        }
        if M::NAME.starts_with("automation.")
            && (hello.version != "1.9"
                || !hello.capabilities.iter().any(|c| c == "automation.read"))
        {
            return Err(Kind::Unsupported.into());
        }
        if matches!(M::CAPABILITY, "teams" | "repositories")
            && !matches!(hello.version.as_str(), "1.8" | "1.9")
        {
            return Err(Kind::Unsupported.into());
        }
        if matches!(M::CAPABILITY, "templates" | "handoff" | "acp")
            && !matches!(hello.version.as_str(), "1.7" | "1.8" | "1.9")
        {
            return Err(Kind::Unsupported.into());
        }
        if M::CAPABILITY == "agents.select"
            && !matches!(hello.version.as_str(), "1.6" | "1.7" | "1.8" | "1.9")
        {
            return Err(Kind::Unsupported.into());
        }
        if M::CAPABILITY == "review"
            && (M::REVIEW_V1_6 != matches!(hello.version.as_str(), "1.6" | "1.7" | "1.8" | "1.9"))
        {
            return Err(Kind::Unsupported.into());
        }
        if (M::CAPABILITY == "git.prepare"
            && (!matches!(
                hello.version.as_str(),
                "1.4" | "1.5" | "1.6" | "1.7" | "1.8" | "1.9"
            ) || !["tasks.read", "tasks.write", "git.prepare"]
                .iter()
                .all(|cap| hello.capabilities.iter().any(|c| c == cap))))
            || (M::CAPABILITY == "context"
                && !matches!(
                    hello.version.as_str(),
                    "1.2" | "1.3" | "1.4" | "1.5" | "1.6" | "1.7" | "1.8" | "1.9"
                ))
            || (matches!(M::CAPABILITY, "context.profile" | "context.followup")
                && hello.version != "1.9")
            || (matches!(
                M::CAPABILITY,
                "context.confirm" | "context.enqueue" | "context.profile"
            ) && (!matches!(
                hello.version.as_str(),
                "1.3" | "1.4" | "1.5" | "1.6" | "1.7" | "1.8" | "1.9"
            ) || !["context", "context.snapshot", "context.confirm"]
                .iter()
                .all(|cap| hello.capabilities.iter().any(|c| c == cap))))
        {
            return Err(Kind::Unsupported.into());
        }
        if M::CAPABILITY.is_empty()
            || hello
                .capabilities
                .iter()
                .any(|c| c == M::CAPABILITY || (M::NAME == "operations.get" && c == "interactions"))
        {
            Ok(())
        } else {
            Err(Kind::Unsupported.into())
        }
    }
    fn check_selection(&self, project: Option<&ProjectId>) -> Result<()> {
        self.supports::<hub_protocol::git::SelectedCreate>()?;
        let grant = self.access.as_ref().ok_or(Kind::AccessDenied)?;
        let id = project.ok_or(Kind::WrongProject)?;
        for right in ["tasks.read", "tasks.write"] {
            grant.require(id, right)?;
        }
        if self.view.is_none() {
            return Err(Kind::Unavailable.into());
        }
        Ok(())
    }
    pub fn recover_selected(
        &mut self,
        command: &hub_protocol::git::SelectedCreate,
    ) -> Result<hub_protocol::Receipt> {
        self.check_selection(command.project())?;
        if command.git_mode.is_some() {
            self.access
                .as_ref()
                .ok_or(Kind::AccessDenied)?
                .require(&command.project_id, "git.prepare")?;
        }
        let receipt = self.call(hub_protocol::OperationGet {
            project_id: command.project_id.clone(),
            operation_id: command.operation_id.clone(),
        })?;
        command.check(&receipt)?;
        Ok(receipt)
    }
    /// Read only a saved old/new version. Never expose a partial or mixed file.
    pub fn snapshot_file(
        &mut self,
        summary: &hub_protocol::review::Summary,
        id: &str,
    ) -> Result<Vec<u8>> {
        let mut matches = summary.attachments.iter().filter(|a| a.id == id);
        let item = matches.next().ok_or(Kind::StaleResult)?;
        if matches.next().is_some()
            || !matches!(item.kind.as_str(), "old" | "new")
            || item.size > 98304
        {
            return Err(Kind::StaleResult.into());
        }
        let mut data = Vec::new();
        loop {
            let request = hub_protocol::review::File {
                project_id: summary.project_id.clone(),
                task_id: summary.task_id.clone(),
                run: summary.run,
                snapshot_id: summary.snapshot_id.clone(),
                artifact_id: id.into(),
                offset: u32::try_from(data.len()).map_err(|_| Kind::LimitExceeded)?,
                limit: std::num::NonZeroU32::new(32768).ok_or(Kind::Unsupported)?,
            };
            let reply = self.call(request.clone())?;
            data.extend(reply.bytes_for(&request, item.size)?);
            if data.len() == item.size as usize {
                break;
            }
        }
        item.verify_snapshot(&data)?;
        Ok(data)
    }
    pub fn call<M: Call>(&mut self, params: M) -> Result<M::Output> {
        self.supports::<M>()?;
        access::check_native_request(
            &self.welcome.as_ref().ok_or(Kind::Unavailable)?.capabilities,
            params.requested_actions(),
        )?;
        let hello = self.welcome.as_ref().ok_or(Kind::Unavailable)?;
        if M::REVIEW_V1_6
            && hello
                .capabilities
                .iter()
                .any(|c| c == "execution.workspace")
        {
            let has = |name: &str| hello.capabilities.iter().any(|c| c == name);
            if hello.version != "1.9"
                || has("remote")
                || !has("review.checkout")
                || !has("git.context")
                || !(M::NAME == "results.get"
                    || (matches!(M::NAME, "results.diff" | "results.checks")
                        || M::NAME == "results.file" && has("review.snapshot.file"))
                        && has("review.snapshot.read")
                        && has("execution.shared"))
            {
                return Err(Kind::Unsupported.into());
            }
            let grant = self.access.as_ref().ok_or(Kind::AccessDenied)?;
            for right in ["tasks.read", "tasks.write", "git.prepare", "review"] {
                grant.require(params.project().ok_or(Kind::WrongProject)?, right)?;
            }
            if self.view.is_none() {
                return Err(Kind::AccessDenied.into());
            }
        }
        if params.selected() {
            self.check_selection(params.project())?;
        }
        if params.prepared() {
            let hello = self.welcome.as_ref().ok_or(Kind::Unavailable)?;
            if !matches!(
                hello.version.as_str(),
                "1.5" | "1.6" | "1.7" | "1.8" | "1.9"
            ) || ![
                "tasks.read",
                "tasks.write",
                "git.prepare",
                "git.context",
                "context",
                "context.confirm",
                "context.snapshot",
            ]
            .iter()
            .all(|cap| hello.capabilities.iter().any(|c| c == cap))
            {
                return Err(Kind::Unsupported.into());
            }
            let session = self.access.as_ref().ok_or(Kind::AccessDenied)?;
            let id = params.project().ok_or(Kind::WrongProject)?;
            for right in ["tasks.read", "tasks.write", "git.prepare"] {
                session.require(id, right)?;
            }
        }
        params.authorize(self.access.as_ref())?;
        if !matches!(M::CAPABILITY, "" | "tasks.read" | "context")
            && params.project().is_some()
            && self.view.is_none()
        {
            return Err(Kind::Unavailable.into());
        }
        // A revoke can race a final event. Keep the current cursor until its reply.
        if matches!(M::NAME, "access.request" | "access.session" | "access.bind") {
            self.disconnect_project();
        }
        let result = self.exchange(&params).and_then(|mut reply| {
            if self
                .welcome
                .as_ref()
                .is_some_and(|h| h.capabilities.iter().any(|c| c == "agents.select"))
                && !M::validate_selection(&reply)
            {
                return Err(Kind::StaleResult.into());
            }
            if let Err(kind) = params.accept(&mut reply, &mut self.access, (self.clock)()) {
                self.disconnect_project();
                return Err(kind.into());
            }
            Ok(reply)
        });
        let revoke_conflict = M::NAME == "access.revoke"
            && matches!(&result, Err(Error::Remote(error)) if error.data.kind == Kind::OperationConflict);
        if !revoke_conflict
            && (M::NAME == "access.revoke" || (result.is_err() && M::NAME.starts_with("access.")))
        {
            self.disconnect_project();
        }
        result
    }
    fn disconnect_project(&mut self) {
        self.view = None;
        self.access = None;
        self.subscription = None;
    }
    fn exchange<M: Method>(&mut self, params: &M) -> Result<M::Output> {
        self.id += 1;
        let request = Request {
            jsonrpc: Rpc::V2,
            id: self.id.to_string(),
            method: M::NAME.into(),
            params,
        };
        let result = self.roundtrip(&request);
        if let Err(error) = &result {
            self.invalidate(error);
        }
        result
    }

    fn invalidate(&mut self, error: &Error) {
        let kind = match error {
            Error::Remote(e) => e.data.kind,
            Error::Protocol(kind) => *kind,
            Error::Io(_) => return self.disconnect_project(),
        };
        match kind {
            Kind::AccessDenied | Kind::WrongProject | Kind::Expired => self.disconnect_project(),
            Kind::StaleRevision
            | Kind::StaleRules
            | Kind::StaleRun
            | Kind::StaleResult
            | Kind::OutcomeUnknown => self.view = None,
            _ if matches!(error, Error::Protocol(_)) => self.view = None,
            _ => {}
        }
    }

    fn roundtrip<M: Method>(&mut self, request: &Request<&M>) -> Result<M::Output> {
        write(&mut self.writer, request)?;
        loop {
            let msg: Value = read(&mut self.reader)?;
            if msg.get("method").is_some() {
                // Invalidating a snapshot does not unsubscribe the server. Drain
                // already queued frames without publishing a partial snapshot.
                if self.view.is_none()
                    && let Some(project) = &self.subscription
                {
                    if msg.get("id").is_some() {
                        self.disconnect_project();
                        return Err(Kind::Unsupported.into());
                    }
                    let event: Event = serde_json::from_value(msg)?;
                    project.check(&event.params.project_id)?;
                } else {
                    self.apply(msg)?;
                }
                continue;
            }
            if msg.get("id").and_then(Value::as_str) != Some(&request.id)
                || msg.get("result").is_some() == msg.get("error").is_some()
            {
                return Err(Kind::Unavailable.into());
            }
            if msg.get("error").is_some() {
                return Err(Error::Remote(serde_json::from_value::<Failure>(msg)?.error));
            }
            let context = M::NAME == "tasks.preview"
                && (M::CAPABILITY == "context" || M::CAPABILITY.starts_with("context."));
            if context
                && msg
                    .pointer("/result/context/target/mode")
                    .is_some_and(|v| v == "isolated")
                && (!self.welcome.as_ref().is_some_and(|h| {
                    h.capabilities
                        .iter()
                        .any(|c| c == "context.isolated.source_readonly")
                        && h.capabilities.iter().any(|c| c == "context.effective")
                        && !h.capabilities.iter().any(|c| c == "remote")
                }) || msg
                    .pointer("/result/context/access/source_protection")
                    .is_none_or(|v| v != "os_readonly")
                    || !msg
                        .get("result")
                        .is_some_and(hub_protocol::effective::matches_plan))
            {
                return Err(Kind::StaleResult.into());
            }
            if (context
                || matches!(
                    M::NAME,
                    "handoff.preview"
                        | "review.preview"
                        | "templates.preview"
                        | "opinion.preview"
                        | "teams.preview"
                        | "teams.list"
                        | "teams.plan"
                ))
                && self
                    .welcome
                    .as_ref()
                    .is_some_and(|h| h.capabilities.iter().any(|c| c == "context.effective"))
                && !msg
                    .get("result")
                    .is_some_and(if M::NAME == "teams.preview" {
                        hub_protocol::effective::matches_team_plan
                    } else if matches!(M::NAME, "teams.list" | "teams.plan") {
                        hub_protocol::effective::matches_team_roster
                    } else {
                        hub_protocol::effective::matches_plan
                    })
            {
                return Err(Kind::StaleResult.into());
            }
            let mut reply: Reply<M::Output> = serde_json::from_value(msg)?;
            request.params.check(&reply.result)?;
            if reply.result.invalidates_view() {
                self.view = None;
            }
            reply.result.restrict_actions();
            return Ok(reply.result);
        }
    }
    /// Returns false for a duplicate. Any error invalidates the snapshot.
    pub fn changed(&mut self) -> Result<bool> {
        let result = read(&mut self.reader)
            .map_err(Error::from)
            .and_then(|msg| self.apply(msg));
        if let Err(error) = &result {
            self.invalidate(error);
        }
        result
    }
    fn apply(&mut self, msg: Value) -> Result<bool> {
        if msg.get("id").is_some() {
            return Err(Kind::Unsupported.into());
        }
        let next = serde_json::from_value::<Event>(msg)?.params;
        let old = self.view.as_ref().ok_or(Kind::Unavailable)?;
        old.project_id.check(&next.project_id)?;
        if old.cursor.epoch != next.cursor.epoch {
            return Err(Kind::Unavailable.into());
        }
        if next.cursor.seq.0 <= old.cursor.seq.0 {
            return Ok(false);
        }
        if next.cursor.seq.0 - old.cursor.seq.0 != 1 {
            return Err(Kind::Unavailable.into());
        }
        self.install(next);
        Ok(true)
    }
}

impl<R: BufRead, W: Write> Client<R, W> {
    /// Collect a consistent catalog or fail without returning a partial list.
    pub fn automation_catalog(
        &mut self,
        query: &hub_protocol::g08::List,
    ) -> Result<hub_protocol::g08::Catalog> {
        use hub_protocol::g08::{Catalog, Page};
        if !self
            .welcome
            .as_ref()
            .is_some_and(|h| h.capabilities.iter().any(|c| c == "automation.pages"))
        {
            return self.call(query.clone());
        }
        let mut request = Page {
            project_id: query.project_id.clone(),
            offset: 0,
            snapshot: None,
        };
        let mut jobs = Vec::new();
        let mut ids = std::collections::BTreeSet::new();
        let mut remaining = 16 * 1024 * 1024_usize;
        for _ in 0..256 {
            let page = self.call(request.clone())?;
            let size = serde_json::to_vec(&page)
                .map_err(|_| Kind::StaleResult)?
                .len();
            remaining = remaining.checked_sub(size).ok_or(Kind::LimitExceeded)?;
            for job in page.jobs {
                if !ids.insert(job.job_id.clone()) {
                    return Err(Kind::StaleResult.into());
                }
                jobs.push(job);
            }
            let Some(next) = page.next_offset else {
                return Ok(Catalog {
                    project_id: query.project_id.clone(),
                    jobs,
                });
            };
            request.offset = next;
            request.snapshot = Some(page.snapshot);
        }
        Err(Kind::LimitExceeded.into())
    }
}
