#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn different_keys_cannot_share_a_revision() {
        assert!(!same_key("orders", "money"));
        assert!(same_key("money", "money"));
        assert!(!same_key(" money ", "money"));
        assert!(valid_key(&"a".repeat(64)));
        assert!(valid_key("Z_9-"));
        for key in ["", "a.b", " key", "я", &"a".repeat(65)] {
            assert!(!valid_key(key));
        }
        assert!(!same_key("", ""));
    }

    #[test]
    fn preview_freezes_revision_and_contents() {
        let draft = Draft {
            key: "note".into(),
            title: "test".into(),
            body: "original".into(),
            kind: Kind::Context,
            sources: vec!["sample".into()],
            expected_revision: 2,
        };
        assert!(can_save(Mode::ReadWrite, Some(&draft), &draft));
        let mut full = draft.clone();
        full.sources = (1..=8).map(|i| format!("source {i}")).collect();
        assert!(can_save(Mode::ReadWrite, Some(&full), &full));
        full.title = "я".repeat(128);
        full.body = "x".repeat(16384);
        full.sources = vec!["я".repeat(1024); 8];
        assert!(within_limits(&full));
        full.sources = vec!["я".repeat(1025)];
        assert!(!within_limits(&full));
        full.sources = vec!["test".to_owned(); 8];
        full.sources.push("overflow".into());
        assert!(!can_save(Mode::ReadWrite, Some(&full), &full));
        assert!(!can_save(Mode::ReadOnly, Some(&draft), &draft));
        let changed = Draft {
            body: "edited".into(),
            ..draft.clone()
        };
        assert!(!can_save(Mode::ReadWrite, Some(&draft), &changed));
    }
}

use agent_hub::{
    Selection,
    discovery::{Capabilities, Installation, discover},
    memory::{Directory, Draft, Entry, Hit, Kind, MemoryClient, Status},
    policy::{Access, Channel, Consent},
};
use editor::Editor;
use gpui::{
    AppContext as _, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, Subscription,
    Task, WeakEntity,
};
use project::{
    Project, ProjectPath,
    trusted_worktrees::{TrustedWorktrees, TrustedWorktreesEvent},
};
use settings::{
    AgentHubMemoryMode as Mode, AgentHubSettingsContent as Config, SettingsStore, UiLanguage,
};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use ui::{ButtonStyle, TintColor, prelude::*};
use util::{ResultExt as _, rel_path::RelPath};
use workspace::{ModalView, Toast, Workspace, notifications::NotificationId};

const KEY_ERROR: &str = "Use 1–64 ASCII letters, digits, hyphens or underscores for the key.";

fn valid_key(key: &str) -> bool {
    (1..=64).contains(&key.len())
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn same_key(input: &str, remote: &str) -> bool {
    valid_key(input) && input == remote
}

fn within_limits(draft: &Draft) -> bool {
    valid_key(&draft.key)
        && draft.title.len() <= 256
        && draft.body.len() <= 16384
        && (1..=8).contains(&draft.sources.len())
        && draft.sources.iter().all(|source| source.len() <= 2048)
}

fn can_save(mode: Mode, preview: Option<&Draft>, current: &Draft) -> bool {
    mode == Mode::ReadWrite && preview == Some(current) && within_limits(current)
}

pub(super) fn config(cx: &App) -> Config {
    cx.global::<SettingsStore>()
        .merged_settings()
        .agent_hub
        .clone()
        .unwrap_or_default()
}

fn label(cx: &App, text: &'static str) -> &'static str {
    UiLanguage::label(cx, text)
}

pub(crate) fn field(
    hint: &'static str,
    lines: usize,
    window: &mut Window,
    cx: &mut App,
) -> Entity<Editor> {
    cx.new(|cx| {
        let mut editor = if lines == 1 {
            Editor::single_line(window, cx)
        } else {
            Editor::auto_height(lines, 10, window, cx)
        };
        editor.set_placeholder_text(label(cx, hint), window, cx);
        editor
    })
}

struct Form {
    key: Entity<Editor>,
    title: Entity<Editor>,
    body: Entity<Editor>,
    sources: Entity<Editor>,
    kind: Kind,
    base: Option<(String, u32)>,
    preview: Option<Draft>,
    comparison: Option<Entry>,
}

impl Form {
    fn new(draft: Draft, window: &mut Window, cx: &mut App) -> Self {
        let key = field("Key (letters, digits, - or _)", 1, window, cx);
        let title = field("Entry title", 1, window, cx);
        let body = field("Write a project note…", 4, window, cx);
        let sources = field("Sources, one per line", 2, window, cx);
        let base =
            (draft.expected_revision > 0).then(|| (draft.key.clone(), draft.expected_revision));
        key.update(cx, |editor, cx| {
            editor.set_text(draft.key, window, cx);
            editor.set_read_only(draft.expected_revision != 0);
        });
        title.update(cx, |editor, cx| editor.set_text(draft.title, window, cx));
        body.update(cx, |editor, cx| editor.set_text(draft.body, window, cx));
        sources.update(cx, |editor, cx| {
            editor.set_text(draft.sources.join("\n"), window, cx)
        });
        window.focus(&title.focus_handle(cx), cx);
        Self {
            key,
            title,
            body,
            sources,
            kind: draft.kind,
            base,
            preview: None,
            comparison: None,
        }
    }

    fn matches_key(&self, key: &str, cx: &App) -> bool {
        same_key(&self.key.read(cx).text(cx), key)
    }

    fn base_matches(&self, cx: &App) -> bool {
        self.comparison.as_ref().is_none_or(|entry| {
            !self.matches_key(&entry.key, cx)
                || (entry.status != Status::Archived
                    && self.base.as_ref().is_some_and(|(key, revision)| {
                        key == &entry.key && *revision == entry.revision
                    }))
        })
    }

    fn draft(&self, cx: &App) -> Draft {
        Draft {
            key: self.key.read(cx).text(cx),
            title: self.title.read(cx).text(cx),
            body: self.body.read(cx).text(cx),
            kind: self.kind,
            expected_revision: self
                .base
                .as_ref()
                .filter(|(key, _)| self.matches_key(key, cx))
                .map_or(0, |(_, revision)| *revision),
            sources: self
                .sources
                .read(cx)
                .text(cx)
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(str::to_owned)
                .collect(),
        }
    }
}

enum Update {
    Found(Installation),
    Checked(Capabilities),
    Desktop,
    List(Vec<Hit>),
    Read(Entry),
    Compare(Entry),
    Relevance(anyhow::Result<Option<Entry>>),
    Saved(u32),
}

pub(crate) struct Memory {
    owner: WeakEntity<Workspace>,
    focus: FocusHandle,
    project: Entity<Project>,
    editor: Option<WeakEntity<Editor>>,
    source: Option<ProjectPath>,
    path: Option<ProjectPath>,
    config: Config,
    installation: Option<Installation>,
    capabilities: Option<Capabilities>,
    authorized_root: Option<Directory>,
    query: Entity<Editor>,
    status: Status,
    hits: Vec<Hit>,
    entry: Option<Entry>,
    form: Option<Form>,
    suspended: Option<(Directory, Form)>,
    message: Option<&'static str>,
    error: Option<String>,
    task: Option<Task<()>>,
    cancelled: Arc<AtomicBool>,
    _subscriptions: Vec<Subscription>,
}

impl ModalView for Memory {}
impl EventEmitter<DismissEvent> for Memory {}
impl Focusable for Memory {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}
impl Drop for Memory {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

impl Memory {
    pub fn new(
        owner: WeakEntity<Workspace>,
        project: Entity<Project>,
        editor: Option<Entity<Editor>>,
        source: Option<ProjectPath>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut subscriptions = vec![cx.observe_global::<SettingsStore>(|this, cx| {
            let next = config(cx);
            if this.config != next || !this.allowed(cx) {
                let disabled = this.config.enabled == Some(true) && next.enabled != Some(true);
                this.config = next;
                this.reset(cx);
                if disabled {
                    cx.emit(DismissEvent);
                }
            }
        })];
        let store = project.read(cx).worktree_store();
        if let Some(trust) = TrustedWorktrees::try_get_global(cx) {
            let weak = store.downgrade();
            subscriptions.push(cx.subscribe(&trust, move |this, _, event, cx| {
                if matches!(event,TrustedWorktreesEvent::Restricted(target,_) if target==&weak) {
                    this.reset(cx);
                }
                cx.notify();
            }));
        }
        let roots: Vec<_> = project
            .read(cx)
            .visible_worktrees(cx)
            .map(|tree| tree.read(cx).id())
            .collect();
        let path = match roots.as_slice() {
            [id] => Some(ProjectPath {
                worktree_id: *id,
                path: RelPath::empty_arc(),
            }),
            _ => None,
        };
        let mut this = Self {
            owner,
            focus: cx.focus_handle(),
            project,
            editor: editor.map(|editor| editor.downgrade()),
            source,
            path,
            config: config(cx),
            installation: None,
            capabilities: None,
            authorized_root: None,
            query: field("Search project memory…", 1, window, cx),
            status: Status::Active,
            hits: Vec::new(),
            entry: None,
            form: None,
            suspended: None,
            message: None,
            error: None,
            task: None,
            cancelled: Arc::default(),
            _subscriptions: subscriptions,
        };
        if this.config.auto_start == Some(true) && this.allowed(cx) {
            this.find(window, cx);
        }
        this
    }

    fn reset(&mut self, cx: &mut Context<Self>) {
        self.cancelled.store(true, Ordering::Release);
        self.cancelled = Arc::default();
        self.task = None;
        let original = self
            .authorized_root
            .take()
            .filter(|directory| self.root(cx).is_some_and(|path| !directory.matches(&path)));
        if let Some(directory) = original {
            if let Some(mut form) = self.form.take() {
                form.preview = None;
                form.comparison = None;
                self.suspended = Some((directory, form));
            }
            self.error = Some("Project directory changed".into());
        } else {
            self.installation = None;
            self.capabilities = None;
            self.suspended = None;
            self.error = None;
        }
        self.hits.clear();
        self.entry = None;
        self.form = None;
        self.message = None;
        cx.notify();
    }

    fn mode(&self) -> Mode {
        self.config.memory_mode.unwrap_or_default()
    }

    fn root(&self, cx: &App) -> Option<PathBuf> {
        let tree = self
            .project
            .read(cx)
            .worktree_for_id(self.path.as_ref()?.worktree_id, cx)?;
        Some(tree.read(cx).abs_path().to_path_buf())
    }

    fn default_profile(&self) -> bool {
        matches!(
            self.config.profile.as_deref().map(str::trim),
            None | Some("" | "default")
        )
    }

    fn allowed(&self, cx: &App) -> bool {
        if !self.project.read(cx).is_local()
            || !self.default_profile()
            || self.config.enabled != Some(true)
            || self.config != config(cx)
        {
            return false;
        }
        let (Some(root), Some(path)) = (self.root(cx), self.path.as_ref()) else {
            return false;
        };
        if self
            .authorized_root
            .as_ref()
            .is_some_and(|granted| !granted.matches(&root))
        {
            return false;
        }
        let path = self
            .source
            .as_ref()
            .filter(|file| file.worktree_id == path.worktree_id)
            .unwrap_or(path);
        let selection = Selection {
            profile: self.config.profile.clone().unwrap_or_default(),
            machine: "local".into(),
            canonical_root: root,
        };
        let channel = if self.authorized_root.is_some() {
            Channel::Mcp
        } else {
            Channel::Hub
        };
        let consent = Consent {
            selection: selection.clone(),
            channel,
        };
        Access::for_project(self.project.read(cx), path, Some(consent), cx)
            .permits(&selection, channel)
    }

    fn run(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        job: impl FnOnce(Arc<AtomicBool>) -> anyhow::Result<Update> + Send + 'static,
    ) {
        if self.task.is_some() || !self.allowed(cx) {
            return;
        }
        self.message = None;
        self.error = None;
        let token = self.cancelled.clone();
        let generation = token.clone();
        let task = cx.background_spawn(async move {
            anyhow::ensure!(!token.load(Ordering::Acquire), "Cancelled");
            job(token)
        });
        self.task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            this.update_in(cx, |this, window, cx| {
                if !Arc::ptr_eq(&generation, &this.cancelled) || generation.load(Ordering::Acquire)
                {
                    return;
                }
                this.task = None;
                if !this.allowed(cx) {
                    this.reset(cx);
                    return;
                }
                match result {
                    Ok(Update::Found(installation)) => this.installation = Some(installation),
                    Ok(Update::Checked(capabilities)) => this.capabilities = Some(capabilities),
                    Ok(Update::Desktop) => this.message = Some("Desktop opened"),
                    Ok(Update::List(hits)) => {
                        this.hits = hits;
                        this.entry = None;
                        window.focus(&this.query.focus_handle(cx), cx);
                    }
                    Ok(Update::Read(entry)) => {
                        this.entry = Some(entry);
                        window.focus(&this.focus, cx);
                    }
                    Ok(Update::Relevance(result)) => match result {
                        Ok(Some(entry)) => {
                            this.hits.clear();
                            this.entry = Some(entry);
                            this.message = Some("Project memory updated");
                        }
                        Ok(None) => {
                            this.message =
                                Some("This Hub cannot confirm relevance. Use Hub Desktop.")
                        }
                        Err(_) => {
                            this.message = Some(
                                "Could not verify the current revision. Reload before confirming.",
                            )
                        }
                    },
                    Ok(Update::Compare(entry)) => {
                        if let Some(form) = this.form.as_mut()
                            && form.matches_key(&entry.key, cx)
                        {
                            form.comparison = Some(entry);
                            form.preview = None;
                        }
                    }
                    Ok(Update::Saved(revision)) => {
                        this.form = None;
                        this.entry = None;
                        this.hits.clear();
                        this.search(window, cx);
                        this.message = Some("Project memory updated");
                        if this.config.notifications == Some(true) {
                            this.owner
                                .update(cx, |workspace, cx| {
                                    workspace.show_toast(
                                        Toast::new(
                                            NotificationId::unique::<Memory>(),
                                            label(cx, "Project memory updated"),
                                        ),
                                        cx,
                                    );
                                })
                                .log_err();
                        }
                        debug_assert!(revision > 0);
                    }
                    Err(error) => {
                        this.error = Some(error.to_string());
                    }
                }
                cx.notify();
            })
            .log_err();
        }));
        cx.notify();
    }

    fn find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let roots = self
            .project
            .read(cx)
            .worktrees(cx)
            .map(|tree| tree.read(cx).abs_path().to_path_buf())
            .collect::<Vec<_>>();
        let binary = self
            .config
            .binary
            .as_ref()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from);
        self.run(window, cx, move |_| {
            discover(binary.as_deref(), &roots).map(Update::Found)
        });
    }

    fn check(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(program) = self.installation.clone() {
            self.run(window, cx, move |token| {
                program.probe(&token).map(Update::Checked)
            });
        }
    }

    fn desktop(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let (Some(program), Some(caps)) = (self.installation.clone(), self.capabilities.clone())
        {
            self.run(window, cx, move |token| {
                caps.open_desktop(&program, &token).map(|_| Update::Desktop)
            });
        }
    }

    fn memory(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        job: impl FnOnce(MemoryClient) -> anyhow::Result<Update> + Send + 'static,
    ) {
        let (Some(program), Some(caps), Some(root)) = (
            self.installation.clone(),
            self.capabilities.as_ref(),
            self.authorized_root.clone(),
        ) else {
            return;
        };
        if !self.allowed(cx) {
            self.reset(cx);
            self.error = Some("Project directory changed".into());
            return;
        }
        if self.mode() == Mode::Off
            || !caps.memory_mcp
            || (cfg!(unix) && !caps.memory_project_identity)
        {
            return;
        }
        let read_only = caps.memory_read_only;
        self.run(window, cx, move |token| {
            let client =
                MemoryClient::for_directory(&program, root, read_only)?.with_cancellation(token);
            job(client)
        });
    }

    fn search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let query = self.query.read(cx).text(cx);
        let status = self.status;
        self.memory(window, cx, move |client| {
            client.search(&query, status).map(Update::List)
        });
    }

    fn read(
        &mut self,
        key: String,
        revision: Option<u32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.memory(window, cx, move |client| {
            client.get(&key, revision).map(Update::Read)
        });
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = self.form.as_ref() else {
            return;
        };
        let draft = form.draft(cx);
        if form
            .base
            .as_ref()
            .is_some_and(|(key, _)| !form.matches_key(key, cx))
        {
            return;
        }
        if form.base_matches(cx) && can_save(self.mode(), form.preview.as_ref(), &draft) {
            self.memory(window, cx, move |client| {
                client.with_write_access().write(&draft).map(Update::Saved)
            });
        }
    }

    fn compose(
        &mut self,
        kind: Kind,
        selection: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.allowed(cx) || self.mode() != Mode::ReadWrite || self.authorized_root.is_none() {
            return;
        }
        let mut draft = Draft {
            key: String::new(),
            title: String::new(),
            body: String::new(),
            kind,
            expected_revision: 0,
            sources: vec!["Ferron".into()],
        };
        if selection {
            let Some(editor) = self.editor.as_ref().and_then(WeakEntity::upgrade) else {
                return;
            };
            let Some(source) = self.source.as_ref() else {
                return;
            };
            if Some(source.worktree_id) != self.path.as_ref().map(|path| path.worktree_id) {
                return;
            }
            let snapshot = editor.update(cx, |editor, cx| editor.display_snapshot(cx));
            let editor = editor.read(cx);
            let range = editor
                .selections
                .newest::<editor::MultiBufferOffset>(&snapshot)
                .range();
            if range.is_empty()
                || range.end.0.saturating_sub(range.start.0) > 16384
                || !snapshot.buffer_snapshot().is_singleton()
            {
                self.message = Some("Select up to 16 KiB in one project file.");
                cx.notify();
                return;
            }
            draft.body = snapshot.buffer_snapshot().text_for_range(range).collect();
            draft.title = source.path.as_unix_str().to_owned();
            draft.sources = vec![draft.title.clone()];
        }
        self.form = Some(Form::new(draft, window, cx));
        cx.notify();
    }
}

fn status_name(status: Status) -> &'static str {
    match status {
        Status::Active => "Active",
        Status::Stale => "Needs review",
        Status::Archived => "Archived",
        Status::All => "All",
    }
}
fn kind_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Context => "Context",
        Kind::Decision => "Decision",
        Kind::Progress => "Summary",
        Kind::Artifact => "Documentation",
    }
}

pub(crate) fn input(editor: &Entity<Editor>, cx: &App) -> impl IntoElement {
    div()
        .flex_1()
        .min_w_0()
        .bg(cx.theme().colors().editor_background)
        .border_1()
        .border_color(cx.theme().colors().border)
        .rounded_md()
        .py_1p5()
        .px_2()
        .child(editor.clone())
}

fn action(
    text: &'static str,
    cx: &Context<Memory>,
    handler: impl Fn(&mut Memory, &mut Window, &mut Context<Memory>) + 'static,
) -> Button {
    Button::new(text, label(cx, text))
        .tab_index(0isize)
        .on_click(cx.listener(move |this, _, window, cx| handler(this, window, cx)))
}

fn primary(button: Button) -> Button {
    button.style(ButtonStyle::Tinted(TintColor::Accent))
}

impl Memory {
    fn connection(&self, cx: &Context<Self>) -> AnyElement {
        let mut body = v_flex().gap_3().w_full();
        let explanation = if !self.project.read(cx).is_local() {
            Some(
                "Project memory requires MCP. The SSH bridge does not provide MCP. Local memory is disabled for this window.",
            )
        } else if self.config.enabled != Some(true) {
            Some("Enable Agent Hub in your personal settings to connect.")
        } else if !self.default_profile() {
            Some("MCP uses the default Hub profile. Clear the profile field to continue.")
        } else if self.path.is_none() {
            Some("Choose a local project folder to continue.")
        } else if !self.allowed(cx) {
            Some("Enable AI and trust this local project before connecting.")
        } else {
            None
        };
        if let Some(text) = explanation {
            return body
                .child(Label::new(label(cx, text)).color(Color::Muted))
                .into_any_element();
        }
        let Some(program) = &self.installation else {
            return body.child(Label::new(label(cx,"Choose an installed copy of Agent Hub in settings or search trusted locations.")))
                .child(h_flex().gap_2().flex_wrap()
                    .child(primary(action("Find Agent Hub",cx,Self::find)).disabled(self.task.is_some()))
                    .child(action("Download Agent Hub",cx,|_,_,cx|cx.open_url("https://github.com/aprazdnikov/agent-hub-rs/releases/latest"))))
                .into_any_element();
        };
        body = body.child(
            Label::new(program.path().display().to_string())
                .color(Color::Muted)
                .size(LabelSize::Small),
        );
        let Some(caps) = &self.capabilities else {
            return body.child(Label::new(label(cx,"Only run this program if you trust its source. Checking launches it with your user permissions.")))
                .child(h_flex().child(primary(action("Trust and check",cx,Self::check)).disabled(self.task.is_some()))).into_any_element();
        };
        let details = if !caps.memory_mcp {
            "This version does not support project memory."
        } else if cfg!(unix) && !caps.memory_project_identity {
            "Update Agent Hub to verify the project folder before accessing memory."
        } else if caps.legacy || !caps.memory_read_only {
            "Legacy Hub: only the memory panel is available. The program cannot enforce read-only access."
        } else {
            "Project memory is available via MCP. Task management requires the Hub service."
        };
        body = body.child(Label::new(label(cx, details)).color(Color::Muted));
        if self.mode() == Mode::Off {
            body = body.child(Label::new(label(
                cx,
                "Choose a memory access mode in settings.",
            )));
        } else if caps.memory_mcp && (!cfg!(unix) || caps.memory_project_identity) {
            let prompt = if self.mode() == Mode::ReadWrite {
                "Allow reading and confirmed edits for this folder"
            } else {
                "Allow reading for this folder"
            };
            body = body.child(
                h_flex().child(
                    primary(action(prompt, cx, |this, window, cx| {
                        let Some(root) = this.root(cx) else {
                            return;
                        };
                        match Directory::capture(&root) {
                            Ok(directory) => {
                                if this.suspended.as_ref().is_some_and(|(original, _)| {
                                    original.same_directory(&directory)
                                }) {
                                    this.form = this.suspended.take().map(|(_, form)| form);
                                }
                                this.authorized_root = Some(directory);
                            }
                            Err(error) => {
                                this.error = Some(error.to_string());
                                cx.notify();
                                return;
                            }
                        }
                        if let Some(form) = &this.form {
                            this.error = None;
                            window.focus(&form.title.focus_handle(cx), cx);
                            cx.notify();
                        } else {
                            this.search(window, cx);
                        }
                    }))
                    .disabled(self.task.is_some()),
                ),
            );
            body = body.child(Label::new(label(cx,"This folder may share project memory with another folder. Check the source in Hub Desktop before allowing access.")).color(Color::Muted));
        }
        body.into_any_element()
    }

    fn entries(&self, cx: &Context<Self>) -> AnyElement {
        let busy = self.task.is_some();
        let mut body = v_flex()
            .gap_2()
            .w_full()
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .child(input(&self.query, cx))
                    .child(primary(action("Search", cx, Self::search)).disabled(busy)),
            )
            .child(
                h_flex().gap_1().flex_wrap().children(
                    [Status::Active, Status::Stale, Status::Archived, Status::All]
                        .into_iter()
                        .map(|status| {
                            action(status_name(status), cx, move |this, window, cx| {
                                this.status = status;
                                this.search(window, cx);
                            })
                            .toggle_state(self.status == status)
                            .disabled(busy)
                        }),
                ),
            );
        if !busy && self.hits.is_empty() && self.error.is_none() {
            body = body.child(
                v_flex()
                    .py_4()
                    .items_center()
                    .gap_1()
                    .child(Label::new(label(cx, "No matching entries")))
                    .child(
                        Label::new(label(cx, "Try another search or include all statuses."))
                            .color(Color::Muted)
                            .size(LabelSize::Small),
                    ),
            );
        }
        for (index, hit) in self.hits.iter().enumerate() {
            let key = hit.key.clone();
            body = body.child(
                v_flex()
                    .gap_0p5()
                    .border_t_1()
                    .border_color(cx.theme().colors().border_variant)
                    .py_1()
                    .child(
                        h_flex()
                            .gap_2()
                            .justify_between()
                            .child(
                                Button::new(("memory-entry", index), hit.title.clone())
                                    .tab_index(0isize)
                                    .disabled(busy)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.read(key.clone(), None, window, cx)
                                    })),
                            )
                            .child(
                                Label::new(format!(
                                    "{}  ·  r{}",
                                    label(cx, kind_name(hit.kind)),
                                    hit.revision
                                ))
                                .color(Color::Muted)
                                .size(LabelSize::Small),
                            ),
                    )
                    .child(
                        div().px_1().overflow_hidden().child(
                            Label::new(hit.excerpt.clone())
                                .truncate()
                                .color(Color::Muted)
                                .size(LabelSize::Small),
                        ),
                    ),
            );
        }
        if self.mode() == Mode::ReadWrite {
            let same_root = self
                .source
                .as_ref()
                .zip(self.path.as_ref())
                .is_some_and(|(source, path)| source.worktree_id == path.worktree_id);
            body = body.child(
                h_flex()
                    .gap_1()
                    .flex_wrap()
                    .pt_2()
                    .child(
                        primary(action("New entry", cx, |this, window, cx| {
                            this.compose(Kind::Context, false, window, cx)
                        }))
                        .disabled(busy),
                    )
                    .child(
                        action("Save selection", cx, |this, window, cx| {
                            this.compose(Kind::Context, true, window, cx)
                        })
                        .disabled(busy || !same_root || self.editor.is_none()),
                    )
                    .child(
                        action("Discussion summary", cx, |this, window, cx| {
                            this.compose(Kind::Progress, false, window, cx)
                        })
                        .disabled(busy),
                    )
                    .child(
                        action("Record decision", cx, |this, window, cx| {
                            this.compose(Kind::Decision, false, window, cx)
                        })
                        .disabled(busy),
                    ),
            );
        }
        body.into_any_element()
    }

    fn details(&self, entry: &Entry, cx: &Context<Self>) -> AnyElement {
        let mut body = v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .child(action("Back to entries", cx, |this, _, cx| {
                        this.entry = None;
                        this.error = None;
                        cx.notify();
                    }))
                    .child(
                        Label::new(format!(
                            "{}  ·  {}  ·  r{}  ·  {}",
                            label(cx, kind_name(entry.kind)),
                            label(cx, status_name(entry.status)),
                            entry.revision,
                            entry.author
                        ))
                        .color(Color::Muted),
                    ),
            )
            .child(Label::new(entry.title.clone()).size(LabelSize::Large))
            .child(div().text_ui(cx).child(entry.body.clone()))
            .child(Label::new(label(cx, "Sources")).color(Color::Muted))
            .children(
                entry
                    .sources
                    .iter()
                    .map(|source| Label::new(source.clone()).size(LabelSize::Small)),
            )
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_1()
                    .child(Label::new(label(cx, "Revisions")).color(Color::Muted))
                    .children(entry.revisions.iter().map(|&revision| {
                        let key = entry.key.clone();
                        Button::new(("revision", revision as usize), format!("r{revision}"))
                            .toggle_state(revision == entry.revision)
                            .tab_index(0isize)
                            .disabled(self.task.is_some())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.read(key.clone(), Some(revision), window, cx)
                            }))
                    })),
            );
        if entry.history_pruned {
            body = body
                .child(Label::new(label(cx, "Older revisions were pruned.")).color(Color::Muted));
        }
        if self.mode() == Mode::ReadWrite && entry.status != Status::Archived {
            body = body.child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        primary(action("Edit entry", cx, |this, window, cx| {
                            this.edit(window, cx)
                        }))
                        .disabled(self.task.is_some()),
                    )
                    .child(
                        action("Confirm relevance", cx, |this, window, cx| {
                            this.confirm_relevance(window, cx)
                        })
                        .disabled(self.task.is_some() || entry.status != Status::Stale),
                    ),
            );
        }
        body.into_any_element()
    }

    fn confirm_relevance(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.mode() != Mode::ReadWrite || self.task.is_some() {
            return;
        }
        let Some(entry) = self
            .entry
            .clone()
            .filter(|entry| entry.status == Status::Stale)
        else {
            return;
        };
        self.memory(window, cx, move |client| {
            Ok(Update::Relevance(
                client.with_write_access().confirm_relevance(&entry),
            ))
        });
    }

    fn edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = &self.entry else { return };
        let draft = Draft {
            key: entry.key.clone(),
            title: entry.title.clone(),
            body: entry.body.clone(),
            kind: entry.kind,
            expected_revision: entry.revision,
            sources: entry.sources.clone(),
        };
        self.form = Some(Form::new(draft, window, cx));
        cx.notify();
    }

    fn render_form(&self, form: &Form, cx: &Context<Self>) -> AnyElement {
        let mut body = v_flex().gap_2().w_full();
        if let Some(preview) = &form.preview {
            body = body
                .child(Label::new(label(cx, "Review before saving")).size(LabelSize::Large))
                .child(
                    Label::new(format!(
                        "{}  ·  {}  ·  r{} → r{}",
                        preview.key,
                        label(cx, kind_name(preview.kind)),
                        preview.expected_revision,
                        preview.expected_revision.saturating_add(1)
                    ))
                    .color(Color::Muted),
                )
                .child(Label::new(preview.title.clone()))
                .child(div().text_ui(cx).child(preview.body.clone()))
                .children(
                    preview
                        .sources
                        .iter()
                        .map(|source| div().text_ui(cx).child(source.clone())),
                );
        } else {
            body = body
                .child(
                    h_flex().gap_1().flex_wrap().children(
                        [
                            Kind::Context,
                            Kind::Decision,
                            Kind::Progress,
                            Kind::Artifact,
                        ]
                        .into_iter()
                        .map(|kind| {
                            action(kind_name(kind), cx, move |this, _, cx| {
                                if let Some(form) = &mut this.form {
                                    form.kind = kind;
                                    cx.notify();
                                }
                            })
                            .toggle_state(form.kind == kind)
                        }),
                    ),
                )
                .child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .child(input(&form.key, cx))
                        .child(input(&form.title, cx)),
                )
                .child(h_flex().w_full().child(input(&form.body, cx)))
                .child(h_flex().w_full().child(input(&form.sources, cx)));
        }
        if let Some(remote) = &form.comparison
            && form.matches_key(&remote.key, cx)
        {
            let adopted = form
                .base
                .as_ref()
                .is_some_and(|(key, revision)| key == &remote.key && *revision == remote.revision);
            body = body
                .child(Label::new(label(cx, "Current Hub revision")).color(Color::Accent))
                .child(div().text_ui(cx).child(format!(
                    "{} · r{} · {} · {}",
                    remote.key, remote.revision, label(cx, status_name(remote.status)),
                    label(cx, kind_name(remote.kind))
                )))
                .child(div().text_ui(cx).child(remote.title.clone()))
                .child(div().text_ui(cx).child(remote.body.clone()))
                .child(Label::new(label(cx, "Sources")))
                .children(remote.sources.iter().map(|source| div().text_ui(cx).child(source.clone())))
                .when(remote.status != Status::Archived, |body| {
                    body.child(div().text_ui(cx).child(label(cx,
                        "Saving replaces this revision with your draft, including its type and sources.")))
                    .when(!adopted, |body| body.child(
                        h_flex().child(action("Use this revision as base", cx, |this, _, cx| {
                            if let Some(form) = &mut this.form
                                && let Some(remote) = &form.comparison
                                && remote.status != Status::Archived
                                && form.matches_key(&remote.key, cx)
                            {
                                form.key.update(cx, |editor, _| editor.set_read_only(true));
                                form.base = Some((remote.key.clone(), remote.revision));
                                form.preview = None;
                                cx.notify();
                            }
                        }).disabled(self.task.is_some())),
                    ))
                });
        }
        let busy = self.task.is_some();
        body.child(
            h_flex()
                .w_full()
                .gap_2()
                .flex_wrap()
                .child(
                    action("Cancel", cx, |this, _, cx| {
                        this.form = None;
                        this.error = None;
                        this.message = None;
                        cx.notify();
                    })
                    .disabled(busy),
                )
                .when(form.base.is_some() || self.error.is_some(), |row| {
                    row.child(
                        action("Compare with Hub", cx, |this, window, cx| {
                            if let Some(form) = &this.form {
                                let key = form.key.read(cx).text(cx);
                                if !valid_key(&key) {
                                    this.message = Some(KEY_ERROR);
                                    cx.notify();
                                    return;
                                }
                                this.memory(window, cx, move |client| {
                                    client.get(&key, None).map(Update::Compare)
                                });
                            }
                        })
                        .disabled(busy),
                    )
                })
                .when(form.preview.is_some(), |row| {
                    row.child(
                        action("Back to editing", cx, |this, _, cx| {
                            if let Some(form) = &mut this.form {
                                form.preview = None;
                                cx.notify();
                            }
                        })
                        .disabled(busy),
                    )
                    .child(
                        primary(action("Save revision", cx, Self::save))
                            .disabled(busy || !form.base_matches(cx)),
                    )
                })
                .when(form.preview.is_none(), |row| {
                    row.child(
                        primary(action("Preview", cx, |this, _, cx| {
                            if let Some(form) = &mut this.form {
                                let draft = form.draft(cx);
                                if !valid_key(&draft.key) {
                                    this.message = Some(KEY_ERROR);
                                } else if draft.title.trim().is_empty()
                                    || draft.body.trim().is_empty()
                                    || draft.sources.is_empty()
                                {
                                    this.message = Some("Enter a key, title, body and source.");
                                } else if !within_limits(&draft) {
                                    this.message = Some("Up to 8 sources. Byte limits are 2048 per source, 256 for the title and 16384 for the text.");
                                } else {
                                    this.message = None;
                                    form.preview = Some(draft);
                                    this.error = None;
                                }
                                cx.notify();
                            }
                        }))
                        .disabled(busy),
                    )
                }),
        )
        .into_any_element()
    }
}

impl Render for Memory {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let allowed = self.allowed(cx);
        if !allowed && self.authorized_root.is_some() {
            self.reset(cx);
            self.error = Some("Project directory changed".into());
        }
        let width = (window.viewport_size().width - px(32.)).min(px(720.));
        let mut body = v_flex().w_full().gap_3();
        if let Some(root) = self.root(cx) {
            body = body.child(
                h_flex()
                    .gap_2()
                    .w_full()
                    .overflow_hidden()
                    .child(
                        Icon::new(IconName::Folder)
                            .size(IconSize::Small)
                            .color(Color::Muted),
                    )
                    .child(
                        Label::new(root.display().to_string())
                            .truncate()
                            .color(Color::Muted),
                    ),
            );
        } else {
            for (index, tree) in self.project.read(cx).visible_worktrees(cx).enumerate() {
                let tree = tree.read(cx);
                let worktree_id = tree.id();
                body = body.child(
                    h_flex().child(
                        Button::new(
                            ("select-root", index),
                            tree.abs_path().display().to_string(),
                        )
                        .tab_index(0isize)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.reset(cx);
                            this.path = Some(ProjectPath {
                                worktree_id,
                                path: RelPath::empty_arc(),
                            });
                        })),
                    ),
                );
            }
        }
        if allowed && self.authorized_root.is_some() {
            body = body.child(if let Some(form) = &self.form {
                self.render_form(form, cx)
            } else if let Some(entry) = &self.entry {
                self.details(entry, cx)
            } else {
                self.entries(cx)
            });
        } else {
            body = body.child(self.connection(cx));
        }
        if let Some(error) = &self.error {
            body = body
                .child(
                    Label::new(label(
                        cx,
                        "Hub request failed. Check the program, access and revision.",
                    ))
                    .color(Color::Error),
                )
                .child(
                    Label::new(UiLanguage::current(cx).translate(error).to_owned())
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                );
        }
        if let Some(message) = self.message {
            body = body.child(Label::new(label(cx, message)).color(Color::Accent));
        }
        if self.task.is_some() {
            body = body.child(Label::new(label(cx, "Working…")).color(Color::Muted));
        }
        v_flex()
            .track_focus(&self.focus)
            .key_context("AgentHubMemory")
            .elevation_2(cx)
            .w(width)
            .overflow_hidden()
            .on_action(cx.listener(|_, _: &menu::Cancel, _, cx| cx.emit(DismissEvent)))
            .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| {
                if this.authorized_root.is_some() && this.form.is_none() && this.entry.is_none() {
                    this.search(window, cx);
                }
            }))
            .child(
                h_flex()
                    .gap_2()
                    .w_full()
                    .flex_wrap()
                    .p_3()
                    .border_b_1()
                    .border_color(cx.theme().colors().border_variant)
                    .child(Label::new("Agent Hub").size(LabelSize::Large))
                    .child(Label::new(label(cx, "Project memory")).color(Color::Muted))
                    .when_some(
                        self.capabilities
                            .as_ref()
                            .filter(|caps| !caps.version.is_empty()),
                        |row, caps| {
                            row.child(Label::new(format!("v{}", caps.version)).color(Color::Accent))
                        },
                    )
                    .child(div().flex_1())
                    .child(action("Settings", cx, |_, window, cx| {
                        cx.emit(DismissEvent);
                        window.dispatch_action(
                            Box::new(zed_actions::OpenSettingsAt {
                                path: "agent_hub".into(),
                                target: Some(zed_actions::OpenSettingsAtTarget::User),
                            }),
                            cx,
                        );
                    }))
                    .child(
                        IconButton::new("close-memory", IconName::Close)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                    ),
            )
            .child(
                div()
                    .id("hub-body")
                    .max_h(window.viewport_size().height * 0.58)
                    .overflow_y_scroll()
                    .p_4()
                    .child(body),
            )
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .border_t_1()
                    .border_color(cx.theme().colors().border_variant)
                    .child(
                        Label::new(label(
                            cx,
                            if self.authorized_root.is_some() {
                                if self.mode() == Mode::ReadWrite {
                                    "Read and write"
                                } else {
                                    "Read only"
                                }
                            } else {
                                "Disconnected"
                            },
                        ))
                        .color(if self.authorized_root.is_some() {
                            Color::Success
                        } else {
                            Color::Muted
                        })
                        .size(LabelSize::Small),
                    )
                    .child(div().flex_1())
                    .when(
                        self.capabilities
                            .as_ref()
                            .is_some_and(|caps| caps.desktop_open),
                        |row| {
                            row.child(
                                action("Open Hub Desktop", cx, Self::desktop)
                                    .disabled(self.task.is_some()),
                            )
                        },
                    )
                    .when(self.installation.is_some() || self.task.is_some(), |row| {
                        row.child(action("Disconnect", cx, |this, _, cx| this.reset(cx)))
                    }),
            )
    }
}
