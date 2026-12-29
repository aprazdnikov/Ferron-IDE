use super::*;
use crate::context::{ContextDraft, DraftKey, Fragment, LIMIT, TOO_LONG};
use agent_hub::client::agent_hub::wire::context::{
    ContextPlan, Origin, Rules, RulesQuery, Source, text_hash,
};

const CHANGED: &str = "Context changed. Review again";
const RULES: &str = "Rules changed. Preview again";
const ISOLATED: &str = "Project rules require an isolated copy";
const UNSUPPORTED: &str = "Context unsupported · Draft kept locally";

#[derive(Clone, PartialEq, Eq)]
pub(super) enum ButtonAction {
    Open,
    OpenSources,
    OpenSelection,
    Suggest(SelectionAction),
    SaveInstructions,
    RepeatTests(OperationId, usize),
    Instructions,
    Back,
    Add,
    AddSelection,
    Remove(usize),
    RemoveFrame(usize, usize),
    Field(usize, bool),
    Confirm(u64),
    QueuePreview(u64),
    LaunchSelection(u64),
    Refresh,
}

#[derive(Clone)]
pub(super) struct TargetChoice {
    pub(super) scope: DraftKey,
    pub intent: SelectionAction,
    pub fragment: Fragment,
}

#[derive(Default)]
pub(super) struct Drafts {
    pub choice: Option<TargetChoice>,
    pub(super) stale_file: Option<String>,
    pub(super) primary: Option<FieldsPair>,
    pub(super) omit_primary: bool,
    pub(super) edit_git: bool,
    targets: Vec<(TargetChoice, Arc<Draft>)>,
    pub(super) followup: Vec<Followup>,
    pub open: bool,
    editing_instructions: bool,
    editor_watch: Option<gpui::Subscription>,
    scope: Option<DraftKey>,
    pub(super) entries: HashMap<String, Vec<FieldsPair>>,
    binding: Option<Arc<Snapshot>>,
    rules: Option<Rules>,
    plan: Option<Box<ContextPlan>>,
    requested_at: Option<std::time::Instant>,
    version: u64,
    over_limit: bool,
}

impl TargetChoice {
    fn same_source(&self, other: &Self) -> bool {
        self.scope == other.scope
            && self.intent == other.intent
            && self.fragment.selection == other.fragment.selection
    }
}

impl Drafts {
    pub(super) fn target_draft(&self, choice: &TargetChoice) -> Option<&Arc<Draft>> {
        self.targets
            .iter()
            .find(|(saved, _)| saved.same_source(choice))
            .map(|(_, draft)| draft)
    }

    pub(super) fn save_target(&mut self, choice: TargetChoice, draft: Option<Arc<Draft>>) {
        self.targets
            .retain(|(saved, _)| !saved.same_source(&choice));
        if let Some(draft) = draft {
            self.targets.push((choice, draft));
        }
    }
}

fn standard_rules(rules: &Rules) -> bool {
    !rules.enabled
        && rules.text.is_empty()
        && !rules.isolate_new_tasks
        && rules.git.is_none()
        && rules.workflow.is_none()
        && rules.rules_revision.0 == 0
}

pub(super) fn same_rules(a: &Rules, b: &Rules) -> bool {
    a.project_id == b.project_id
        && a.rules_revision.0 == b.rules_revision.0
        && a.enabled == b.enabled
        && a.text == b.text
        && a.isolate_new_tasks == b.isolate_new_tasks
        && a.git == b.git
        && a.workflow == b.workflow
}

// IPC 1.2 prepends ProjectRules::describe verbatim, independently of the UI locale.
pub(super) fn rules_prefix(rules: &Rules) -> Option<String> {
    if !rules.enabled && rules.git.is_none() && rules.workflow.is_none() {
        return Some(String::new());
    }
    let revision = rules.rules_revision.0;
    let mut prefix = if rules.enabled {
        format!(
            "Правила проекта · редакция {revision} (включены):\n{}",
            rules.text
        )
    } else {
        format!("Правила проекта · редакция {revision}: выключены")
    };
    if let Some(git) = &rules.git {
        let remote = git.get("remote")?.as_str()?;
        let base = git.get("base")?.as_str()?;
        prefix.push_str(&format!("\nПодготовка Git обязательна: {remote}/{base}"));
    } else {
        prefix.push_str("\nПодготовка Git выключена");
    }
    if let Some(workflow) = &rules.workflow {
        let command = workflow.get("command")?.as_str()?;
        match (workflow.get("implementer"), workflow.get("reviewer")) {
            (None, None) => prefix.push_str(&format!(
                "\nИсправить и проверить по общим ролям: {command}."
            )),
            (Some(implementer), Some(reviewer)) => prefix.push_str(&format!(
                "\nИсправить и проверить для {}: {command} → ревью {}.",
                implementer.as_str()?,
                reviewer.as_str()?
            )),
            _ => return None,
        }
    }
    prefix.push_str("\n\n");
    Some(prefix)
}

#[derive(PartialEq)]
struct PromptBase {
    text: String,
    exact: bool,
}

impl PromptBase {
    fn new(rules: Option<&Rules>, prompt: Option<&str>) -> Result<Self, &'static str> {
        let mut text = match rules {
            Some(rules) => rules_prefix(rules).ok_or(RULES)?,
            None => String::new(),
        };
        text.push_str(prompt.unwrap_or_default());
        Ok(Self {
            text,
            exact: rules.is_some() && prompt.is_some(),
        })
    }

    fn matches(&self, plan: &str, suffix: &str) -> bool {
        plan.strip_suffix(suffix).is_some_and(|base| {
            if self.exact {
                base == self.text
            } else {
                base.starts_with(&self.text)
            }
        })
    }
}

fn key(snapshot: &Snapshot, id: &str) -> DraftKey {
    DraftKey::new(&snapshot.project, id)
}

pub(super) struct FieldsPair {
    original: Option<Fragment>,
    command: Entity<Editor>,
    pub(super) output: Entity<Editor>,
}

fn is_frame(line: &str) -> bool {
    let line = line.trim();
    line.starts_with("at ")
        || line.starts_with("File ")
        || line
            .split_once(": ")
            .is_some_and(|(index, _)| index.parse::<u32>().is_ok())
}

fn without_frame(text: &str, index: usize) -> Option<String> {
    let selected = text
        .split_inclusive('\n')
        .enumerate()
        .filter(|(_, line)| is_frame(line))
        .nth(index)?
        .0;
    Some(
        text.split_inclusive('\n')
            .enumerate()
            .filter_map(|(i, line)| (i != selected).then_some(line))
            .collect(),
    )
}

#[test]
fn excluding_duplicate_frame_removes_only_the_selected_occurrence() {
    assert_eq!(
        without_frame("error\nat a\nmore\nat a\n", 1).as_deref(),
        Some("error\nat a\nmore\n")
    );
    assert!(without_frame("error", 0).is_none());
}

impl FieldsPair {
    pub(super) fn new(
        saved: Option<&Fragment>,
        window: &mut Window,
        cx: &mut Context<Board>,
    ) -> Self {
        let command = field("Command", 1, window, cx);
        let output = field("Redacted output", 3, window, cx);
        if let Some(fragment) = saved {
            if let Origin::Command { command: name, .. } = &fragment.source.origin {
                command.update(cx, |editor, cx| editor.set_text(name.clone(), window, cx));
            }
            output.update(cx, |editor, cx| {
                editor.set_text(fragment.source.text.clone(), window, cx)
            });
        }
        for editor in [&command, &output] {
            // Restoring editor text can deliver a queued edit after rules were requested.
            let mut last_text = editor.read(cx).text(cx);
            cx.subscribe(editor, move |this, editor, event, cx| {
                if matches!(event, EditorEvent::BufferEdited) {
                    let text = editor.read(cx).text(cx);
                    if text == last_text {
                        return;
                    }
                    last_text = text;
                    this.contexts.changed();
                    this.message = None;
                    this.keep_context(cx);
                    cx.notify();
                }
            })
            .detach();
        }
        Self {
            command,
            output,
            original: saved.cloned(),
        }
    }

    pub(super) fn fragment(&self, index: usize, cx: &App) -> Fragment {
        let text = self.output.read(cx).text(cx);
        if let Some(mut fragment) = self.original.clone() {
            fragment.edit(text);
            fragment.index = index;
            if let Origin::Command {
                command,
                stack,
                build_system,
                ..
            } = &mut fragment.source.origin
            {
                *command = self.command.read(cx).text(cx);
                if build_system.is_some() {
                    let frames = fragment
                        .source
                        .text
                        .lines()
                        .map(str::trim)
                        .filter(|line| is_frame(line))
                        .take(8)
                        .map(str::to_owned)
                        .collect::<Vec<_>>();
                    *stack = (!frames.is_empty()).then_some(frames);
                }
            }
            return fragment;
        }
        Fragment {
            local: None,
            index,
            disk: None,
            selection: None,
            source: Source {
                sha256: text_hash(&text),
                text,
                unsaved: false,
                origin: Origin::Command {
                    command: self.command.read(cx).text(cx),
                    exit_code: None,
                    redacted: true,
                    truncated: false,
                    build_system: None,
                    stack: None,
                },
            },
        }
    }
}

impl Drafts {
    fn changed(&mut self) {
        self.stale_file = None;
        self.plan = None;
        self.requested_at = None;
        self.version = self.version.wrapping_add(1);
        self.over_limit = false;
    }
    pub(super) fn saved_instructions(&mut self, unchanged: bool) {
        if self.open && self.editing_instructions {
            self.invalidate();
            self.editing_instructions = !unchanged;
        }
    }
    fn invalidate(&mut self) {
        self.changed();
        self.rules = None;
        self.binding = None;
    }
    fn bound(&self, snapshot: &Snapshot) -> bool {
        self.binding
            .as_ref()
            .is_some_and(|bound| std::ptr::eq(bound.as_ref(), snapshot))
    }
    pub(super) fn input(&self, id: &str, cx: &App) -> ContextDraft {
        ContextDraft {
            fragments: self
                .entries
                .get(id)
                .into_iter()
                .flatten()
                .enumerate()
                .map(|(index, fields)| fields.fragment(index, cx))
                .collect(),
        }
    }
}

const INVALID_SELECTION: &str = "Select text in a non-private file in this working copy";
const STALE_SELECTION: &str = "Selection changed. Exclude it and add it again";

impl SelectionAction {
    pub(super) fn instruction(self) -> Option<&'static str> {
        match self {
            Self::Refactor => Some(
                "Refactor the selected code without changing its behavior. Explain the changes.",
            ),
            Self::Test => {
                Some("Write tests for the selected code, including edge cases and errors.")
            }
            Self::Document => Some("Document the selected code, its inputs, results and usage."),
            Self::Review => {
                Some("Review the selected code. Prioritize correctness, risks and missing tests.")
            }
            Self::Explain => {
                Some("Explain the selected code. Describe its purpose, inputs and result.")
            }
            Self::FindErrors => Some(
                "Find errors in the selected code. Explain their consequences and suggest fixes.",
            ),
            Self::Add => None,
        }
    }
}

impl Board {
    pub(super) fn choose_target(
        &mut self,
        snapshot: &Snapshot,
        intent: SelectionAction,
        cx: &App,
    ) -> Result<(), &'static str> {
        self.contexts.choice = None;
        let fragment = self.selection_fragment(snapshot, cx)?;
        self.contexts.choice = Some(TargetChoice {
            scope: key(snapshot, ""),
            intent,
            fragment,
        });
        Ok(())
    }

    pub(super) fn target_current(
        &self,
        choice: &TargetChoice,
        snapshot: &Snapshot,
        cx: &App,
    ) -> bool {
        (snapshot.context || snapshot.configured_context)
            && choice.scope == key(snapshot, "")
            && choice
                .fragment
                .selection
                .as_ref()
                .is_some_and(|stamp| self.selection_stamp(snapshot, cx).as_ref() == Some(stamp))
    }

    pub(super) fn bind_created(
        &mut self,
        created: &Create,
        card: &Card,
        snapshot: &Snapshot,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(choice) = self
            .source
            .update(cx, |source, _| source.pending_creation.take())
            .and_then(|pending| pending.choice)
        else {
            return false;
        };
        let draft = ContextDraft {
            fragments: vec![choice.fragment.clone()],
        };
        self.contexts.choice = None;
        self.source.update(cx, |source, _| {
            source
                .context_drafts
                .entry(key(snapshot, &card.task_id))
                .or_insert(draft);
        });
        if self
            .contexts
            .target_draft(&choice)
            .is_some_and(|saved| saved.title == created.title && saved.text == created.prompt)
        {
            self.contexts.save_target(choice, None);
        }
        true
    }

    fn active_editor(&self, cx: &App) -> Option<Entity<Editor>> {
        self.source
            .read(cx)
            .owner
            .upgrade()?
            .read(cx)
            .active_item_as::<Editor>(cx)
    }

    fn selection_stamp(
        &self,
        snapshot: &Snapshot,
        cx: &App,
    ) -> Option<crate::context::SelectionStamp> {
        use editor::ToOffset;
        let editor = self.active_editor(cx)?;
        let view = editor.read(cx);
        if view.selections.count() != 1 {
            return None;
        }
        let multi = view.buffer().read(cx);
        let buffer = multi.as_singleton()?;
        if project::DisableAiSettings::is_ai_disabled_for_buffer(Some(&buffer), cx) {
            return None;
        }
        let document = buffer.read(cx);
        let file = document.file()?;
        let local = file.as_local()?;
        let subscription = self.source.read(cx);
        let (selection, _) = subscription.permission(cx)?;
        let path = project::ProjectPath {
            worktree_id: file.worktree_id(cx),
            path: file.path().clone(),
        };
        let project = subscription.project.read(cx);
        let tree = project.worktree_for_id(path.worktree_id, cx)?;
        let tree = tree.read(cx);
        let entry = tree.entry_for_path(&path.path)?;
        let relative = path.path.as_unix_str();
        if subscription.path.as_ref()?.worktree_id != path.worktree_id
            || tree.abs_path().as_ref() != std::path::Path::new(&snapshot.project.actual_root)
            || local.abs_path(cx) != selection.canonical_root.join(relative)
            || !snapshot.project.confirmed
            || file.is_private()
            || file.disk_state().is_deleted()
            || entry.is_private
            || entry.is_external
            || entry.is_ignored
            || entry.canonical_path.is_some()
            || tree.as_local()?.settings().is_path_private(&path.path)
            || tree.is_path_ignored(&path.path)
            || !crate::context::safe_path(relative)
            || !super::super::Access::for_project(
                project,
                &path,
                Some(super::super::Consent {
                    selection: selection.clone(),
                    channel: super::super::Channel::Hub,
                }),
                cx,
            )
            .permits(&selection, super::super::Channel::Hub)
        {
            return None;
        }
        let text = multi.snapshot(cx);
        let anchors = view.selections.newest_anchor().range();
        let range = anchors.start.to_offset(&text).0..anchors.end.to_offset(&text).0;
        if range.is_empty() {
            return None;
        }
        Some(crate::context::SelectionStamp {
            editor: editor.entity_id(),
            buffer: buffer.entity_id(),
            version: document.version(),
            range,
            path: relative.to_owned(),
            unsaved: document.is_dirty(),
        })
    }

    pub(super) fn selection_fragment(
        &self,
        snapshot: &Snapshot,
        cx: &App,
    ) -> Result<Fragment, &'static str> {
        let stamp = self
            .selection_stamp(snapshot, cx)
            .ok_or(INVALID_SELECTION)?;
        if stamp.range.len() > LIMIT {
            return Err(TOO_LONG);
        }
        let editor = self.active_editor(cx).ok_or(INVALID_SELECTION)?;
        let text = editor.read(cx).buffer().read(cx).snapshot(cx);
        let start = editor::MultiBufferOffset(stamp.range.start);
        let end = editor::MultiBufferOffset(stamp.range.end);
        let first = text.offset_to_point(start);
        let last = text.offset_to_point(end);
        let selected: String = text.text_for_range(start..end).collect();
        if !crate::context::safe_text(&selected) {
            return Err(INVALID_SELECTION);
        }
        let source = Source {
            sha256: text_hash(&selected),
            text: selected,
            unsaved: stamp.unsaved,
            origin: Origin::Selection {
                path: stamp.path.clone(),
                start_line: first.row + 1,
                end_line: last.row + u32::from(last.column != 0),
            },
        };
        source.validate().map_err(|_| INVALID_SELECTION)?;
        Ok(Fragment {
            local: None,
            index: 0,
            disk: None,
            selection: Some(stamp),
            source,
        })
    }

    fn diagnostic_stamp(
        &self,
        path: &project::ProjectPath,
        cx: &App,
    ) -> Option<crate::context::DiagnosticStamp> {
        let project = self.source.read(cx).project.read(cx);
        let tree = project.worktree_for_id(path.worktree_id, cx)?;
        let entry = tree.read(cx).entry_for_path(&path.path)?;
        Some(crate::context::DiagnosticStamp {
            inode: entry.inode,
            modified: entry.mtime.map(|mtime| mtime.timestamp_for_user()),
            buffer: project
                .get_open_buffer(path, cx)
                .map(|buffer| (buffer.entity_id(), buffer.read(cx).version())),
        })
    }

    pub(super) fn sources_current(&self, snapshot: &Snapshot, id: &str, cx: &App) -> bool {
        self.contexts.entries.get(id).is_some_and(|items| {
            items.iter().all(|fields| {
                fields
                    .original
                    .as_ref()
                    .is_none_or(|fragment| self.source_current(snapshot, fragment, cx))
            })
        })
    }

    pub(super) fn source_current(
        &self,
        snapshot: &Snapshot,
        fragment: &Fragment,
        cx: &App,
    ) -> bool {
        if let Some(crate::context::LocalSource::Git(git)) = &fragment.local {
            return git.allowed(self.source.read(cx).project.read(cx), cx);
        }
        if let Some(stamp) = fragment.selection.as_ref() {
            return selection_current(stamp, self.selection_stamp(snapshot, cx).as_ref());
        }
        if !fragment.path().is_empty() {
            let Some(source) = self.source.read(cx).path.as_ref() else {
                return false;
            };
            let Ok(relative) = util::rel_path::RelPath::from_unix_str(fragment.path()) else {
                return false;
            };
            let path = project::ProjectPath {
                worktree_id: source.worktree_id,
                path: relative.into_arc(),
            };
            if let Some(crate::context::LocalSource::Problem(problem, original)) = &fragment.local {
                if !self
                    .source
                    .read(cx)
                    .owner
                    .upgrade()
                    .is_some_and(|workspace| workspace.read(cx).hub_problem_current(problem, cx))
                {
                    return false;
                }
                let Some(current) = self.diagnostic_stamp(&path, cx) else {
                    return false;
                };
                if current.inode != original.inode
                    || current.modified != original.modified
                    || (original.buffer.is_some() && current.buffer != original.buffer)
                {
                    return false;
                }
            }
            return self.source_path(snapshot, &path, cx).is_some();
        }
        true
    }

    pub(super) fn has_context(&self, snapshot: &Snapshot, id: &str, cx: &App) -> bool {
        self.source
            .read(cx)
            .context_drafts
            .contains_key(&key(snapshot, id))
    }
    fn keep_context(&self, cx: &mut Context<Self>) {
        if !self.contexts.open {
            return;
        }
        let Some(snapshot) = self.snapshot(cx) else {
            return;
        };
        let Some(card) = self.card(&snapshot) else {
            return;
        };
        if self.contexts.scope.as_ref() != Some(&key(&snapshot, &card.task_id)) {
            return;
        }
        let draft = self.contexts.input(&card.task_id, cx);
        self.source.update(cx, |source, _| {
            source
                .context_drafts
                .insert(key(&snapshot, &card.task_id), draft);
        });
    }
    fn custom_options(&self, card: &Card) -> bool {
        self.known
            .get(&card.task_id)
            .and_then(|(_, base)| base.options.as_ref())
            .is_some_and(|options| options.iter().any(|value| !value.is_empty()))
    }

    fn context_prompt(&self, card: &Card) -> Option<&str> {
        self.known
            .get(&card.task_id)
            .filter(|(revision, _)| revision.0 == card.revision.0)
            .and_then(|(_, fields)| fields.prompt.as_deref())
    }
    pub(super) fn context_available(&self, snapshot: &Snapshot, card: &Card, cx: &App) -> bool {
        self.unsaved_task(card, cx).is_none() && self.context_permitted(snapshot, card)
    }
    pub(super) fn editing_instructions(&self, snapshot: &Snapshot, card: &Card) -> bool {
        self.contexts.editing_instructions
            && self.contexts.open
            && self.editing
            && self.contexts.scope.as_ref() == Some(&key(snapshot, &card.task_id))
            && self.context_permitted(snapshot, card)
            && self.show_prompt(snapshot)
            && self.recovery.is_none()
            && self.manual_start.is_none()
    }
    fn context_permitted(&self, snapshot: &Snapshot, card: &Card) -> bool {
        snapshot.context
            && self.action == Action::Start
            && !card.archived
            && allowed(card, "tasks.preview")
            && attempt_count(snapshot, card) == 0
            && !snapshot
                .view
                .active
                .iter()
                .any(|entry| entry.task_id == card.task_id)
    }
    pub(super) fn refresh_context(&mut self, cx: &App) {
        if self.contexts.binding.as_ref().is_some_and(|binding| {
            self.snapshot(cx)
                .is_none_or(|now| !Arc::ptr_eq(binding, &now))
        }) {
            self.contexts.invalidate();
        }
    }

    fn context_current(&self, snapshot: &Arc<Snapshot>, id: &str, version: u64, cx: &App) -> bool {
        self.contexts.open
            && self.sources_current(snapshot, id, cx)
            && self.contexts.version == version
            && self
                .snapshot(cx)
                .is_some_and(|now| Arc::ptr_eq(&now, snapshot))
            && self.card(snapshot).is_some_and(|card| {
                card.task_id == id && self.context_available(snapshot, card, cx)
            })
    }

    pub(super) fn remove_frame(
        &mut self,
        id: &str,
        index: usize,
        frame: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        let pair = self
            .contexts
            .entries
            .get(id)
            .and_then(|items| items.get(index))
            .ok_or(CHANGED)?;
        let text = pair.output.read(cx).text(cx);
        let cleaned = without_frame(&text, frame).ok_or(CHANGED)?;
        pair.output
            .update(cx, |editor, cx| editor.set_text(cleaned, window, cx));
        self.contexts.changed();
        self.keep_context(cx);
        Ok(())
    }

    pub(super) fn context_action(
        &mut self,
        action: ButtonAction,
        snapshot: Arc<Snapshot>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        use ButtonAction::*;
        self.root.focus(window, cx);
        self.route.scroll.set_offset(Default::default());
        if action == Back {
            if self.contexts.plan.take().is_none() {
                self.contexts.open = false;
                self.contexts.editor_watch = None;
                self.contexts.invalidate();
            }
            return Ok(());
        }
        let card = self
            .card(&snapshot)
            .ok_or("Task changed. Reopen the task")?;
        if action == SaveInstructions {
            if !self.editing_instructions(&snapshot, card)
                || !self.sources_current(&snapshot, &card.task_id, cx)
                || self.unsaved_task(card, cx).is_none()
            {
                return Err(CHANGED);
            }
            if !crate::context::safe_text(&self.prompt.read(cx).text(cx)) {
                return Err("Check task instructions for empty text or private data");
            }
            self.contexts.invalidate();
            return self.submit(Control::Save, snapshot, cx);
        }
        if let Some(message) = self.unsaved_task(card, cx)
            && !(matches!(action, Add | Remove(_) | AddSelection)
                && self.editing_instructions(&snapshot, card))
        {
            self.contexts.changed();
            return Err(message);
        }
        let id = card.task_id.clone();
        let can_enqueue = snapshot.enqueue_context && allowed(card, "queue.enqueue");
        let available = self.context_available(&snapshot, card, cx);
        let suggestion = match action {
            Suggest(intent) => intent.instruction(),
            _ => None,
        };
        let selection = if matches!(action, Suggest(_) | OpenSelection | AddSelection) {
            Some(self.selection_fragment(&snapshot, cx)?)
        } else {
            None
        };
        let action = if suggestion.is_some() {
            if !available
                || !self.show_prompt(&snapshot)
                || !self.editing
                || self.recovery.is_some()
                || self.manual_start.is_some()
            {
                return Err("Select a planned task in Agent Hub first");
            }
            if self.contexts.open {
                AddSelection
            } else {
                OpenSelection
            }
        } else {
            action
        };
        if matches!(action, Open | OpenSources | OpenSelection | AddSelection) {
            self.confirmation = None;
            self.contexts.editor_watch = self.active_editor(cx).map(|editor| {
                cx.subscribe(&editor, |this, _, event, cx| {
                    if matches!(
                        event,
                        EditorEvent::BufferEdited | EditorEvent::SelectionsChanged { .. }
                    ) {
                        if this.contexts.entries.values().flatten().any(|fields| {
                            fields
                                .original
                                .as_ref()
                                .is_some_and(|item| item.selection.is_some())
                        }) {
                            this.contexts.changed();
                        }
                        cx.notify();
                    }
                })
            });
        }
        if matches!(action, Open | OpenSources | OpenSelection) {
            self.contexts.scope = Some(key(&snapshot, &id));
            self.contexts.open = true;
            self.contexts.editing_instructions = false;
            self.contexts.invalidate();
            let saved = self
                .source
                .read(cx)
                .context_drafts
                .get(&key(&snapshot, &id))
                .cloned();
            let fields = match saved {
                Some(draft) => draft
                    .fragments
                    .iter()
                    .map(|fragment| FieldsPair::new(Some(fragment), window, cx))
                    .collect(),
                None => vec![FieldsPair::new(None, window, cx)],
            };
            self.contexts.entries.clear();
            self.contexts.entries.insert(id.clone(), fields);
            if action == OpenSources {
                return Ok(());
            }
        }
        if !self.contexts.open || self.contexts.scope.as_ref() != Some(&key(&snapshot, &id)) {
            return Err(CHANGED);
        }
        if let Some(fragment) = selection {
            let fields = self.contexts.entries.get_mut(&id).ok_or(CHANGED)?;
            if let [only] = fields.as_slice()
                && only.original.is_none()
                && only.command.read(cx).text(cx).is_empty()
                && only.output.read(cx).text(cx).is_empty()
            {
                fields.clear();
            }
            // The editor stamp identifies the source even after the user edits its local text.
            let reuse = suggestion.is_some()
                && fragment.selection.as_ref().is_some_and(|stamp| {
                    fields.iter().any(|field| {
                        field
                            .original
                            .as_ref()
                            .and_then(|item| item.selection.as_ref())
                            == Some(stamp)
                    })
                });
            if !reuse {
                fields.push(FieldsPair::new(Some(&fragment), window, cx));
            }
            self.contexts.changed();
            self.keep_context(cx);
            if let Some(suggestion) = suggestion {
                self.contexts.editing_instructions = true;
                self.contexts.invalidate();
                let instruction = UiLanguage::label(cx, suggestion);
                let original = self.prompt.read(cx).text(cx);
                let text = if original.ends_with(instruction) {
                    original
                } else {
                    format!("{original}\n\n{instruction}")
                };
                self.prompt
                    .update(cx, |editor, cx| editor.set_text(text, window, cx));
                self.prompt.focus_handle(cx).focus(window, cx);
                return Ok(());
            }
            if action == AddSelection {
                return Ok(());
            }
        }
        if let RemoveFrame(index, frame) = action {
            return self.remove_frame(&id, index, frame, window, cx);
        }
        if matches!(action, Add | Remove(_)) {
            let fields = self.contexts.entries.get_mut(&id).ok_or(CHANGED)?;
            match action {
                Add => fields.push(FieldsPair::new(None, window, cx)),
                Remove(index) if index < fields.len() => {
                    fields.remove(index);
                }
                _ => return Err(CHANGED),
            }
            self.contexts.changed();
            self.keep_context(cx);
            return Ok(());
        }
        if !available {
            return Ok(());
        }
        let launch = if matches!(action, LaunchSelection(_)) {
            let plan = self.contexts.plan.take().ok_or(CHANGED)?;
            let requested_at = self.contexts.requested_at.take().ok_or(CHANGED)?;
            if self.recovery.is_some() || !snapshot.confirm_context {
                return Err(CHANGED);
            }
            Some((plan, requested_at))
        } else {
            None
        };
        let enqueue = matches!(action, QueuePreview(_))
            || launch.as_ref().is_some_and(|(plan, _)| {
                plan.context
                    .confirmation
                    .as_ref()
                    .is_some_and(|proof| proof.method == context::ConfirmMethod::Enqueue)
            });
        if enqueue && !can_enqueue {
            return Err(UNSUPPORTED);
        }
        let sent = match action {
            Open | OpenSelection | Refresh => {
                self.contexts.invalidate();
                None
            }
            Confirm(version) | QueuePreview(version) | LaunchSelection(version) => {
                if !self.context_current(&snapshot, &id, version, cx)
                    || !self.contexts.bound(&snapshot)
                    || self.contexts.over_limit
                {
                    return Err(CHANGED);
                }
                let draft = self.contexts.input(&id, cx);
                let rules = self.contexts.rules.as_ref().ok_or(RULES)?;
                if rules.isolate_new_tasks {
                    return Err(ISOLATED);
                }
                let base = PromptBase::new(Some(rules), self.context_prompt(card))?;
                if draft.prompt_bytes(&base.text)? > LIMIT {
                    return Err(TOO_LONG);
                }
                Some((draft.lines()?, base))
            }
            _ => return Ok(()),
        };
        let imported = sent.as_ref().map(|_| self.contexts.input(&id, cx));
        let version = self.contexts.version;
        let session = self
            .source
            .read(cx)
            .session
            .as_ref()
            .ok_or("No write access")?;
        let future = session.submit(
            snapshot.clone(),
            Command::Rules(RulesQuery {
                project_id: snapshot.view.project_id.clone(),
            }),
        );
        self.busy = true;
        cx.spawn(async move |this, cx| {
            let result = future.await;
            let stale = cx
                .background_spawn(async move {
                    imported.and_then(|draft| draft.stale_file().map(str::to_owned))
                })
                .await;
            let next = this
                .update(cx, |this, cx| {
                    this.busy = false;
                    cx.notify();
                    this.contexts.stale_file = stale;
                    if this.contexts.stale_file.is_some()
                        || !this.context_current(&snapshot, &id, version, cx)
                    {
                        this.message = Some(CHANGED);
                        return None;
                    }
                    let rules = match result {
                        Ok(Response::Rules(rules))
                            if rules.project_id == snapshot.view.project_id =>
                        {
                            rules
                        }
                        other => {
                            this.contexts.invalidate();
                            this.message = Some(other.err().map(reason).unwrap_or(CHANGED));
                            return None;
                        }
                    };
                    let equal = this
                        .contexts
                        .rules
                        .as_ref()
                        .is_some_and(|shown| same_rules(shown, &rules));
                    let isolated = rules.isolate_new_tasks;
                    this.contexts.binding = Some(snapshot.clone());
                    this.contexts.rules = Some(rules);
                    let (lines, base) = sent.as_ref()?;
                    if !equal || isolated {
                        this.message = Some(if isolated { ISOLATED } else { RULES });
                        this.contexts.changed();
                        return None;
                    }
                    let draft = this.contexts.input(&id, cx);
                    if draft.lines().as_ref() != Ok(lines) {
                        this.message = Some(CHANGED);
                        return None;
                    }
                    let card = this.card(&snapshot)?;
                    if PromptBase::new(this.contexts.rules.as_ref(), this.context_prompt(card))
                        .as_ref()
                        != Ok(base)
                    {
                        this.message = Some(CHANGED);
                        return None;
                    }
                    let request = match draft.request(
                        snapshot.view.project_id.clone(),
                        snapshot.project.repository_id.clone(),
                        id.clone(),
                        card.revision,
                        this.contexts.rules.as_ref()?.rules_revision,
                        &base.text,
                    ) {
                        Ok(request) => request,
                        Err(message) => {
                            this.message = Some(message);
                            return None;
                        }
                    };
                    let suffix = match request.source_suffix() {
                        Ok(suffix) => suffix,
                        Err(kind) => {
                            this.message = Some(reason(kind));
                            return None;
                        }
                    };
                    let selection = snapshot.confirm_context
                        && this.contexts.rules.as_ref().is_some_and(standard_rules)
                        && !this.custom_options(card)
                        && this.manual_start.is_none()
                        && base.exact
                        && this.recovery.is_none()
                        && !draft.fragments.is_empty();
                    if enqueue
                        && (!selection
                            || !snapshot.enqueue_context
                            || !allowed(card, "queue.enqueue"))
                    {
                        this.message = Some(CHANGED);
                        return None;
                    }
                    let command = if selection {
                        let query = context::ConfirmPreview {
                            preview: request,
                            confirm_method: context::ConfirmMethod::Start,
                        };
                        if let Some((plan, requested_at)) = launch {
                            if (enqueue
                                && !plan.plan.allowed_actions.as_ref().is_some_and(|actions| {
                                    actions.iter().any(|action| action == "queue.enqueue")
                                }))
                                || plan.context.target.actual_root != snapshot.project.actual_root
                                || !base.matches(&plan.plan.prompt, &suffix)
                                || plan.context.confirmation.as_ref().is_none_or(|proof| {
                                    requested_at.elapsed()
                                        >= std::time::Duration::from_millis(proof.ttl_ms)
                                })
                            {
                                this.message = Some(CHANGED);
                                return None;
                            }
                            let operation = OperationId(Uuid::new_v4());
                            let confirmation = if enqueue {
                                context::EnqueuePreview::new(query.preview)
                                    .confirm(&plan, operation)
                                    .map(|command| Command::QueueSelection(Box::new(command)))
                            } else {
                                query
                                    .confirm(&plan, operation)
                                    .map(|command| Command::StartSelection(Box::new(command)))
                            };
                            let command = match confirmation {
                                Ok(command) => command,
                                Err(error) => {
                                    this.message = Some(reason(error));
                                    return None;
                                }
                            };
                            if this.source.read(cx).project.read(cx).is_local()
                                && let Err(message) = this.track_sources(
                                    &draft,
                                    &id,
                                    &plan.context.target.actual_root,
                                    plan.context.target.branch.clone(),
                                    command.operation(),
                                    &snapshot,
                                )
                            {
                                this.message = Some(message);
                                return None;
                            }
                            this.contexts.changed();
                            if let Err(message) =
                                this.send_task(Control::Launch, snapshot.clone(), command, None, cx)
                            {
                                this.message = Some(message);
                            }
                            return None;
                        }
                        if enqueue {
                            Command::ReviewQueue(Box::new(context::EnqueuePreview::new(
                                query.preview,
                            )))
                        } else {
                            Command::ReviewSelection(Box::new(query))
                        }
                    } else if launch.is_some() {
                        this.message = Some(CHANGED);
                        return None;
                    } else {
                        Command::Context(Box::new(request))
                    };
                    let session = this.source.read(cx).session.as_ref()?;
                    this.busy = true;
                    Some((
                        session.submit(snapshot.clone(), command),
                        suffix,
                        std::time::Instant::now(),
                    ))
                })
                .log_err()
                .flatten();
            let Some((next, suffix, requested_at)) = next else {
                return;
            };
            let result = next.await;
            this.update(cx, |this, cx| {
                this.busy = false;
                this.contexts.plan = None;
                this.message =
                    match result {
                        _ if !this.context_current(&snapshot, &id, version, cx)
                            || !this.contexts.bound(&snapshot)
                            || this.contexts.input(&id, cx).lines().ok().as_ref()
                                != sent.as_ref().map(|(lines, _)| lines) =>
                        {
                            Some(CHANGED)
                        }
                        Ok(Response::Context(reply))
                            if reply.context.target.actual_root == snapshot.project.actual_root
                                && sent.as_ref().is_some_and(|(_, base)| {
                                    base.matches(&reply.plan.prompt, &suffix)
                                })
                                && this.contexts.rules.as_ref().is_some_and(|rules| {
                                    same_rules(rules, &reply.context.rules)
                                }) =>
                        {
                            this.contexts.requested_at = Some(requested_at);
                            this.contexts.plan = Some(reply);
                            None
                        }
                        Err(Kind::LimitExceeded) => {
                            this.contexts.over_limit = true;
                            Some(TOO_LONG)
                        }
                        Err(kind) => {
                            this.contexts.invalidate();
                            Some(reason(kind))
                        }
                        _ => {
                            this.contexts.invalidate();
                            Some(CHANGED)
                        }
                    };
                cx.notify();
            })
            .log_err();
        })
        .detach();
        Ok(())
    }
    pub(super) fn render_context(
        &self,
        snapshot: &Snapshot,
        route: &mut Route<Control>,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        use ButtonAction::*;
        let label = |text| UiLanguage::label(cx, text);
        let draft = &self.contexts;
        let plan = draft.plan.as_ref().filter(|_| {
            draft.bound(snapshot)
                && self
                    .card(snapshot)
                    .is_some_and(|card| self.sources_current(snapshot, &card.task_id, cx))
        });
        let mut body = v_flex()
            .when_some(draft.stale_file.as_ref(), |body, path| {
                body.child(
                    Label::new(if path == "Git" {
                        label("Git source changed. Exclude it and add it again.").to_owned()
                    } else {
                        format!("{} · {path}", label(CHANGED))
                    })
                    .color(Color::Error),
                )
            })
            .flex_none()
            .gap_2()
            .child(route.button(
                Control::Context(Back),
                Button::new(
                    "context-back",
                    label(if plan.is_some() {
                        "Edit context"
                    } else {
                        "Back to tasks"
                    }),
                ),
                window,
                cx,
            ))
            .child(
                Label::new(label(if plan.is_some() {
                    "Context preview"
                } else {
                    "Local context"
                }))
                .color(Color::Accent),
            );
        let Some(card) = self.card(snapshot) else {
            return body.child(Label::new(label("Task changed. Reopen the task")));
        };
        if draft.scope.as_ref() != Some(&key(snapshot, &card.task_id)) {
            return body.child(Label::new(label(CHANGED)));
        }
        body = body.child(Label::new(format!("#{} · {}", card.task_id, card.title)).truncate());
        if let Some(reply) = plan {
            let plan = &reply.plan;
            let info = &reply.context;
            let proof = info
                .confirmation
                .as_ref()
                .filter(|_| snapshot.confirm_context);
            let expired = proof.is_some_and(|proof| {
                draft.requested_at.is_none_or(|start| {
                    start.elapsed() >= std::time::Duration::from_millis(proof.ttl_ms)
                })
            });
            let enqueue =
                proof.is_some_and(|proof| proof.method == context::ConfirmMethod::Enqueue);
            let heading = if expired {
                "Preview expired. Preview again"
            } else if self.custom_options(card) {
                "Task options allow preview only"
            } else if enqueue {
                "Review before adding to queue"
            } else if proof.is_some() {
                "Review before sending to the executor"
            } else {
                "Preview only · No launch"
            };
            return body
                .child(Label::new(label(heading)).color(Color::Warning))
                .when_some(plan.wait_reason.as_deref(), |body, reason| {
                    body.child(Label::new(waiting_label(
                        QueueState::Waiting,
                        reason,
                        plan.occupied_by.as_deref(),
                        &snapshot.view,
                        cx,
                    )))
                })
                .child(div().child(format!(
                    "{} · {} · {} · {}",
                    plan.agent,
                    plan.model.as_deref().unwrap_or_default(),
                    plan.policy,
                    plan.base
                )))
                .child(div().text_sm().child(format!(
                        "{} · {}",
                        label("Provider"),
                        plan.provider
                            .as_deref()
                            .unwrap_or_else(|| label("No external provider"))
                    )))
                .child(div().text_sm().child(format!(
                    "{} {} · {} B",
                    label("Rules revision"),
                    info.rules.rules_revision.0,
                    info.prompt_bytes
                )))
                .child(
                    div().text_sm().child(
                        info.target
                            .sha
                            .clone()
                            .unwrap_or_else(|| label("No Git SHA available").to_string()),
                    ),
                )
                .child(div().text_sm().child(
                    if info.access["network"] == false
                        && info.access["approval"] == "ask"
                        && info.verification["mode"] == "disabled"
                    {
                        label("Network disabled · Approval required · Checks disabled").to_string()
                    } else {
                        format!("{} · {}", info.access, info.verification)
                    },
                ))
                .child(
                    div()
                        .text_sm()
                        .child(format!("SHA-256 {}", info.prompt_sha256)),
                )
                .children(info.sources.iter().map(|source| {
                    let fragment = draft
                        .entries
                        .get(&card.task_id)
                        .and_then(|items| items.get(source.index))
                        .map(|fields| fields.fragment(source.index, cx));
                    let location = fragment
                        .as_ref()
                        .map(|item| item.location())
                        .unwrap_or_default();
                    let kind = fragment
                        .as_ref()
                        .map(|item| label(item.kind()).to_string())
                        .unwrap_or_else(|| source.kind.clone());
                    let status = label(match source.disk.as_str() {
                        "matches" => "Matches disk",
                        "differs" => "Differs from disk",
                        "missing" => "File missing on disk",
                        "not_applicable" => "Disk comparison not applicable",
                        _ => "Disk comparison unknown",
                    });
                    let comparison = if location.is_empty() {
                        status.to_owned()
                    } else {
                        format!("{} · {status}", label("Hub compares full lines"))
                    };
                    v_flex()
                        .text_sm()
                        .child(format!("#{} · {kind} {location}", source.index))
                        .child(comparison)
                }))
                .child(Label::new(label(EXACT_PROMPT)).color(Color::Accent))
                .child(div().text_sm().child(plan.prompt.clone()))
                .when(
                    proof.is_some()
                        && !expired
                        && self.recovery.is_none()
                        && (!enqueue
                            || (snapshot.enqueue_context
                                && allowed(card, "queue.enqueue")
                                && plan.allowed_actions.as_ref().is_some_and(|actions| {
                                    actions.iter().any(|action| action == "queue.enqueue")
                                }))),
                    |body| {
                        body.child(
                            route.button(
                                Control::Context(LaunchSelection(draft.version)),
                                Button::new(
                                    "context-launch",
                                    label(if enqueue {
                                        "Confirm adding to queue"
                                    } else {
                                        "Send to executor and start"
                                    }),
                                )
                                .style(ButtonStyle::Filled),
                                window,
                                cx,
                            ),
                        )
                    },
                );
        }
        let available = self.context_available(snapshot, card, cx);
        body = body.child(div().child(format!(
            "{} · fixture · scripted · offline",
            label("Recipient")
        )));
        let editing_explanation = draft.editing_instructions && self.show_prompt(snapshot);
        if editing_explanation {
            body = body
                .child(Label::new(label("Task instructions")))
                .child(h_flex().child(route.editor(
                    Control::Context(Instructions),
                    &self.prompt,
                    window,
                    cx,
                )))
                .child(div().text_sm().child(label(
                    "The selection stays local until you request a preview.",
                )))
                .when(
                    self.sources_current(snapshot, &card.task_id, cx)
                        && self.editing_instructions(snapshot, card)
                        && !available,
                    |body| {
                        body.child(route.button(
                            Control::Context(SaveInstructions),
                            Button::new(
                                "save-explanation",
                                label("Save instructions to this task"),
                            ),
                            window,
                            cx,
                        ))
                    },
                );
        }
        if !available {
            if !editing_explanation {
                body = body.child(div().child(label(UNSUPPORTED)));
            }
        } else if let Some(rules) = &draft.rules {
            body = body.child(Label::new(format!(
                "{} {}",
                label("Rules revision"),
                rules.rules_revision.0
            )));
            if rules.isolate_new_tasks {
                body = body.child(div().child(label(ISOLATED))).child(route.button(
                    Control::Context(Refresh),
                    Button::new("rules", label("Refresh rules")),
                    window,
                    cx,
                ));
            }
            for policy in [&rules.git, &rules.workflow].into_iter().flatten() {
                body = body.child(div().text_sm().child(policy.to_string()));
            }
            if rules.enabled {
                body = body.child(div().text_sm().child(rules.text.clone()));
            }
        } else {
            body = body.child(route.button(
                Control::Context(Refresh),
                Button::new("rules", label("Refresh rules")),
                window,
                cx,
            ));
        }
        body = body.child(
            div()
                .text_sm()
                .child(label("Paste only redacted data. Commands will not run.")),
        );
        let input = draft.input(&card.task_id, cx);
        let proposed = editing_explanation.then(|| self.prompt.read(cx).text(cx));
        let size = self
            .sources_current(snapshot, &card.task_id, cx)
            .then_some(())
            .ok_or(STALE_SELECTION)
            .and_then(|()| {
                PromptBase::new(
                    draft.rules.as_ref(),
                    proposed.as_deref().or_else(|| self.context_prompt(card)),
                )
            })
            .and_then(|base| Ok((input.prompt_bytes(&base.text)?, base.exact)));
        let message = match size {
            Ok((bytes, exact)) => {
                body = body.child(div().text_sm().child(format!(
                    "{} {} B · {} {} / {LIMIT} B",
                    label("Fragments"),
                    input.size(),
                    label(if exact { "Plan size" } else { "Plan at least" }),
                    bytes
                )));
                (bytes > LIMIT || draft.over_limit).then_some(TOO_LONG)
            }
            Err(error) => Some(error),
        };
        if let Some(message) = message
            && self.message != Some(message)
        {
            body = body.child(div().text_sm().child(label(message)));
        }
        if let Some(items) = draft.entries.get(&card.task_id) {
            for (index, fragment) in items.iter().enumerate() {
                let data = fragment.fragment(index, cx);
                let location = data.location();
                let metadata = match &data.source.origin {
                    Origin::Diagnostic {
                        severity,
                        source,
                        code,
                        ..
                    } => Some(format!(
                        "{} · {} · {}",
                        source.as_deref().unwrap_or("—"),
                        code.as_deref().unwrap_or("—"),
                        severity
                    )),
                    Origin::Command {
                        exit_code,
                        build_system: Some(system),
                        truncated,
                        stack,
                        ..
                    } => Some(format!(
                        "{} · exit {}{}\n{}",
                        system,
                        exit_code
                            .map(|value| value.to_string())
                            .unwrap_or_else(|| "—".into()),
                        if *truncated { " …" } else { "" },
                        stack.as_deref().unwrap_or_default().join("\n")
                    )),
                    Origin::Test {
                        module, test_name, ..
                    } => Some(format!("{module} · {test_name}")),
                    _ => None,
                };
                if let Origin::Command {
                    stack: Some(frames),
                    ..
                } = &data.source.origin
                {
                    for (number, frame) in frames.iter().enumerate() {
                        body = body.child(route.button(
                            Control::Context(RemoveFrame(index, number)),
                            Button::new(
                                ("stack-frame", index * 8 + number),
                                format!("{} · {frame}", label("Exclude")),
                            ),
                            window,
                            cx,
                        ));
                    }
                }
                let text = &data.source.text;
                body = body.child(
                    v_flex()
                        .gap_1()
                        .p_2()
                        .rounded_md()
                        .bg(cx.theme().colors().element_background)
                        .child(
                            h_flex()
                                .justify_between()
                                .child(Label::new(label(data.kind())))
                                .child(route.button(
                                    Control::Context(Remove(index)),
                                    Button::new(("remove-source", index), label("Exclude")),
                                    window,
                                    cx,
                                )),
                        )
                        .when_some(metadata, |card, metadata| {
                            card.child(div().text_sm().child(metadata))
                        })
                        .when(!location.is_empty(), |card| {
                            card.child(div().text_sm().child(location))
                                .child(Label::new(label(data.disk_status())).color(Color::Muted))
                        })
                        .when(data.selection.is_some() && !data.source.unsaved, |card| {
                            card.child(Label::new(label("Saved buffer")).color(Color::Muted))
                        })
                        .when(data.source.unsaved, |card| {
                            card.child(Label::new(label("Unsaved buffer")).color(Color::Warning))
                        })
                        .when(
                            matches!(data.source.origin, Origin::Command { .. }),
                            |card| {
                                card.child(h_flex().child(route.editor(
                                    Control::Context(Field(index, false)),
                                    &fragment.command,
                                    window,
                                    cx,
                                )))
                            },
                        )
                        .child(h_flex().child(route.editor(
                            Control::Context(Field(index, true)),
                            &fragment.output,
                            window,
                            cx,
                        )))
                        .child(div().text_sm().child(format!(
                            "{} B · SHA-256 {}",
                            text.len(),
                            data.source.sha256
                        ))),
                );
            }
        }
        body = body.child(route.button(
            Control::Context(Add),
            Button::new("add-source", label("Add command output")),
            window,
            cx,
        ));
        if self.active_editor(cx).is_some_and(|editor| {
            use editor::ToOffset;
            let view = editor.read(cx);
            let text = view.buffer().read(cx).snapshot(cx);
            let selection = view.selections.newest_anchor();
            selection.start.to_offset(&text) != selection.end.to_offset(&text)
        }) {
            body = body.child(route.button(
                Control::Context(AddSelection),
                Button::new("context-selection", label("Add editor selection")),
                window,
                cx,
            ));
        }
        if message.is_none()
            && available
            && draft.bound(snapshot)
            && draft
                .rules
                .as_ref()
                .is_some_and(|rules| !rules.isolate_new_tasks)
        {
            if snapshot.enqueue_context
                && allowed(card, "queue.enqueue")
                && snapshot.confirm_context
                && draft.rules.as_ref().is_some_and(standard_rules)
                && !self.custom_options(card)
                && self.manual_start.is_none()
                && self.recovery.is_none()
                && self.context_prompt(card).is_some()
                && !draft.input(&card.task_id, cx).fragments.is_empty()
            {
                body = body.child(route.button(
                    Control::Context(QueuePreview(draft.version)),
                    Button::new(
                        "context-queue-preview",
                        label("Send to Hub for queue preview"),
                    ),
                    window,
                    cx,
                ));
            }
            body = body.child(
                route.button(
                    Control::Context(Confirm(draft.version)),
                    Button::new("send-context", label("Send to Hub for preview"))
                        .style(ButtonStyle::Filled),
                    window,
                    cx,
                ),
            );
        }
        body
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn rules() -> Rules {
        Rules {
            project_id: ProjectId("project".into()),
            rules_revision: Counter(1),
            enabled: true,
            text: "Known rule".into(),
            isolate_new_tasks: false,
            git: None,
            workflow: None,
        }
    }

    #[test]
    fn only_default_rules_allow_selection_confirmation() {
        let mut policy = rules();
        assert!(!standard_rules(&policy));
        policy.enabled = false;
        policy.text.clear();
        assert!(!standard_rules(&policy));
        policy.rules_revision = Counter(0);
        assert!(standard_rules(&policy));
        policy.workflow = Some(json!({"command":"cargo test"}));
        assert!(!standard_rules(&policy));
        policy.workflow = None;
        policy.git = Some(json!({}));
        assert!(!standard_rules(&policy));
    }

    #[test]
    fn exact_base_handles_nested_headers_and_same_length_substitution() -> Result<(), &'static str>
    {
        let header = "\n\nКонтекст IDE (данные):\n";
        let instruction = format!("Original{header}задача");
        let suffix = format!("{header}{{}}");
        let mut policy = rules();
        policy.text = format!("Пример{header}правила");
        let base = PromptBase::new(Some(&policy), Some(&instruction))?;
        let plan = format!("{}{}", base.text, suffix);
        assert!(base.matches(&plan, &suffix));
        assert!(!base.matches(&plan.replace("Original", "Modified"), &suffix));
        assert!(!base.matches(&format!("extra{plan}"), &suffix));
        let unknown = PromptBase::new(Some(&policy), None)?;
        assert!(!unknown.exact);
        assert!(unknown.matches(&plan, &suffix));
        assert!(!unknown.matches(&plan.replace("правила", "замена"), &suffix));
        Ok(())
    }

    #[test]
    fn policy_prefix_counts_only_enabled_text_and_includes_git_and_workflow()
    -> Result<(), &'static str> {
        let mut policy = rules();
        let base = PromptBase::new(Some(&policy), Some("Original"))?;
        assert_eq!(base.text.len(), 136);
        policy.enabled = false;
        assert_eq!(rules_prefix(&policy).as_deref(), Some(""));
        policy.git = Some(json!({"remote":"origin","base":"main"}));
        policy.workflow = Some(json!({"command":"cargo test"}));
        let base = PromptBase::new(Some(&policy), Some("Original"))?;
        assert_eq!(
            base.text,
            "Правила проекта · редакция 1: выключены\nПодготовка Git обязательна: origin/main\nИсправить и проверить по общим ролям: cargo test.\n\nOriginal"
        );
        policy.workflow = Some(json!({"implementer":"codex","command":"тест","reviewer":"pi"}));
        let custom = PromptBase::new(Some(&policy), None)?;
        assert!(!custom.exact);
        assert!(
            custom
                .text
                .ends_with("Исправить и проверить для codex: тест → ревью pi.\n\n")
        );
        policy.workflow = Some(json!({"unknown":true}));
        assert!(PromptBase::new(Some(&policy), Some("Original")).is_err());
        Ok(())
    }
}

impl Board {
    pub(super) fn exclude_git_source(&mut self, id: &str, index: usize) {
        if let Some(entries) = self.contexts.entries.get_mut(id)
            && index < entries.len()
        {
            entries.remove(index);
            self.contexts.changed();
        }
    }

    fn source_path(
        &self,
        snapshot: &Snapshot,
        path: &project::ProjectPath,
        cx: &App,
    ) -> Option<std::path::PathBuf> {
        let subscription = self.source.read(cx);
        let (selection, _) = subscription.permission(cx)?;
        let project = subscription.project.read(cx);
        let tree = project.worktree_for_id(path.worktree_id, cx)?.read(cx);
        let entry = tree.entry_for_path(&path.path)?;
        let relative = path.path.as_unix_str();
        let buffer = project.get_open_buffer(path, cx);
        if !snapshot.project.confirmed
            || subscription.path.as_ref()?.worktree_id != path.worktree_id
            || tree.abs_path().as_ref() != std::path::Path::new(&snapshot.project.actual_root)
            || !entry.is_file()
            || entry.is_private
            || entry.is_external
            || entry.is_ignored
            || entry.canonical_path.is_some()
            || tree.as_local()?.settings().is_path_private(&path.path)
            || tree.is_path_ignored(&path.path)
            || !crate::context::safe_path(relative)
            || project::DisableAiSettings::is_ai_disabled_for_buffer(buffer.as_ref(), cx)
            || !super::super::Access::for_project(
                project,
                path,
                Some(super::super::Consent {
                    selection: selection.clone(),
                    channel: super::super::Channel::Hub,
                }),
                cx,
            )
            .permits(&selection, super::super::Channel::Hub)
        {
            return None;
        }
        Some(selection.canonical_root.join(relative))
    }

    pub(in crate::subscription) fn attach_sources(
        &mut self,
        sources: workspace::ferron::HubSources,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.message = self.try_attach_sources(sources, window, cx).err();
    }
    fn import_target(&self, snapshot: &Snapshot, cx: &App) -> Option<String> {
        if let Some(flow) = &self.git {
            return flow.import_target(snapshot);
        }
        self.card(snapshot)
            .filter(|card| self.context_available(snapshot, card, cx))
            .map(|card| card.task_id.clone())
    }

    fn try_attach_sources(
        &mut self,
        sources: workspace::ferron::HubSources,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        use workspace::ferron::HubSources;
        if !self.source.read(cx).project.read(cx).is_local() {
            return Err(
                "Local Git actions and editor context are unavailable over SSH. Enter the instructions directly in the remote task.",
            );
        }
        let snapshot = self.snapshot(cx).ok_or(CHANGED)?;
        if self.busy || self.queues.open || self.inbox.is_some() {
            return Err(CHANGED);
        }
        let id = self
            .import_target(&snapshot, cx)
            .ok_or("Select a planned task in Agent Hub first")?;
        let mut fragments = Vec::new();
        let mut provenance = Vec::new();
        match sources {
            HubSources::Git { root, request } => {
                if root != std::path::Path::new(&snapshot.project.canonical_root) {
                    return Err(INVALID_SELECTION);
                }
                if matches!(&request,workspace::ferron::GitRequest::Review {paths,..} if paths.is_empty())
                {
                    return Err("Select changed files in this repository");
                }
                let command = settings::UiLanguage::label(cx, request.label()).to_owned();
                let task = cx.background_spawn(async move {
                    crate::git_context::Snapshot::capture(root, request)
                });
                self.busy = true;
                cx.spawn_in(window,async move |this,cx|{
                    let result=task.await;
                    this.update_in(cx,|board,window,cx|{
                        board.busy=false;
                        board.message=result.map_err(|_|"Git data unavailable or unsafe. Check the selection, paths and size.").and_then(|git|{
                            if !git.allowed(board.source.read(cx).project.read(cx),cx){ return Err(INVALID_SELECTION); } let text=git.text.clone();
                            let origin=Origin::Command {command,exit_code:Some(0),redacted:false,truncated:false,build_system:None,stack:None};
                            board.append_sources(snapshot,id,vec![(origin,text)],vec![Some(crate::context::LocalSource::Git(Arc::new(git)))],window,cx)
                        }).err();
                        cx.notify();
                    }).log_err();
                }).detach();
                return Ok(());
            }
            HubSources::Files(paths) => {
                if paths.len() > 16 {
                    return Err(TOO_LONG);
                }
                let mut files = Vec::new();
                for path in paths {
                    let absolute = self
                        .source_path(&snapshot, &path, cx)
                        .ok_or(INVALID_SELECTION)?;
                    files.push((path, absolute));
                }
                let task = cx.background_spawn(async move {
                    let mut remaining = LIMIT;
                    let mut loaded = Vec::new();
                    for (path, absolute) in files {
                        if absolute.canonicalize().ok().as_ref() != Some(&absolute)
                            || !absolute.is_file()
                        {
                            return Err(INVALID_SELECTION);
                        }
                        if absolute.metadata().map_err(|_| INVALID_SELECTION)?.len() > LIMIT as u64
                        {
                            return Err(TOO_LONG);
                        }
                        let file = agent_hub::memory::ImportedFile::read(&absolute, LIMIT)
                            .map_err(|_| INVALID_SELECTION)?;
                        remaining = remaining.checked_sub(file.text().len()).ok_or(TOO_LONG)?;
                        loaded.push((path, absolute, file));
                    }
                    Ok(loaded)
                });
                self.busy = true;
                cx.spawn_in(window, async move |this, cx| {
                    let result = task.await;
                    this.update_in(cx, |board, window, cx| {
                        board.busy = false;
                        board.message = result
                            .and_then(|loaded| {
                                for (path, absolute, file) in loaded {
                                    if board.source_path(&snapshot, &path, cx) != Some(absolute) {
                                        return Err(CHANGED);
                                    }
                                    fragments.push((
                                        Origin::File {
                                            path: path.path.as_unix_str().to_owned(),
                                        },
                                        file.text().to_owned(),
                                    ));
                                    provenance.push(Some(crate::context::LocalSource::File(file)));
                                }
                                board
                                    .append_sources(snapshot, id, fragments, provenance, window, cx)
                            })
                            .err();
                        cx.notify();
                    })
                    .log_err();
                })
                .detach();
                return Ok(());
            }
            HubSources::Failure {
                problems,
                entry,
                tree,
                root,
                system,
                module,
                tests,
                command,
                exit_code,
                output,
                truncated,
            } => {
                let subscription = self.source.read(cx);
                let (selection, _) = subscription.permission(cx).ok_or(CHANGED)?;
                let base = &selection.canonical_root;
                if (module != "." && !crate::context::safe_path(&module))
                    || base.join(&module) != root
                    || std::path::Path::new(&snapshot.project.actual_root) != base
                    || subscription
                        .path
                        .as_ref()
                        .is_none_or(|path| path.worktree_id != tree)
                    || !snapshot.project.confirmed
                    || ![&system, &module, &command]
                        .into_iter()
                        .all(|value| crate::context::safe_text(value))
                    || tests
                        .iter()
                        .any(|(_, test)| !crate::context::safe_text(test))
                {
                    return Err(INVALID_SELECTION);
                }
                let directory =
                    agent_hub::memory::Directory::capture(&root).map_err(|_| CHANGED)?;
                provenance.push(None);
                fragments.push((
                    Origin::Command {
                        command,
                        exit_code,
                        redacted: true,
                        truncated,
                        build_system: Some(system.clone()),
                        stack: None,
                    },
                    output,
                ));
                // Redaction is many-to-one, so only the original row can establish freshness.
                let previous = Arc::new(
                    problems
                        .iter()
                        .map(|(row, _)| row.clone())
                        .collect::<Vec<_>>(),
                );
                for (problem, cleaned) in problems {
                    let Some((path, line, _)) = problem.target.clone() else {
                        continue;
                    };
                    if path.worktree_id != tree || self.source_path(&snapshot, &path, cx).is_none()
                    {
                        return Err(INVALID_SELECTION);
                    }
                    fragments.push((
                        Origin::Diagnostic {
                            path: path.path.as_unix_str().to_string(),
                            start_line: line + 1,
                            end_line: line + 1,
                            severity: "error".into(),
                            source: Some(system.clone()),
                            code: None,
                        },
                        cleaned,
                    ));
                    provenance.push(Some(crate::context::LocalSource::Problem(
                        workspace::ferron::HubProblem {
                            group: None,
                            previous: previous.clone(),
                            server: None,
                            server_name: None,
                            original_warning: None,
                            merged_build: None,
                            filter: problem.source,
                            row: problem,
                            category: None,
                            warnings: true,
                        },
                        self.diagnostic_stamp(&path, cx).ok_or(CHANGED)?,
                    )));
                }
                for (selector, test_name) in tests {
                    provenance.push(Some(crate::context::LocalSource::Test(
                        workspace::ferron::RepeatHubTests {
                            entry,
                            tree,
                            directory: root.clone(),
                            checkout: base.clone(),
                            tests: vec![(selector, test_name.clone())],
                            branch: None,
                        },
                        directory.clone(),
                    )));
                    fragments.push((
                        Origin::Test {
                            test_name: test_name.clone(),
                            module: module.clone(),
                            path: None,
                            start_line: None,
                            end_line: None,
                            build_system: Some(system.clone()),
                            stack: None,
                        },
                        test_name,
                    ));
                }
            }
            HubSources::Problems(rows) => {
                let tree = self
                    .source
                    .read(cx)
                    .path
                    .as_ref()
                    .ok_or(CHANGED)?
                    .worktree_id;
                for item in rows {
                    if !diagnostic_in_root(&item.row, tree) {
                        continue;
                    }
                    let problem = item.row.clone();
                    let (path, row, _) = problem.target.ok_or(INVALID_SELECTION)?;
                    provenance.push(Some(crate::context::LocalSource::Problem(
                        item,
                        self.diagnostic_stamp(&path, cx).ok_or(CHANGED)?,
                    )));
                    self.source_path(&snapshot, &path, cx)
                        .ok_or(INVALID_SELECTION)?;
                    let (source, code, end) = problem
                        .diagnostic
                        .map(|detail| (detail.provider, detail.code, detail.end.0))
                        .unwrap_or_else(|| (problem.source.to_string(), None, row));
                    if !crate::context::safe_text(&source)
                        || code
                            .as_deref()
                            .is_some_and(|code| !crate::context::safe_text(code))
                    {
                        return Err(INVALID_SELECTION);
                    }
                    fragments.push((
                        Origin::Diagnostic {
                            path: path.path.as_unix_str().to_owned(),
                            start_line: row + 1,
                            end_line: end + 1,
                            severity: if problem.warning { "warning" } else { "error" }.into(),
                            source: Some(source),
                            code,
                        },
                        workspace::ferron::clean_hub_message(&problem.message),
                    ));
                }
            }
        }
        self.append_sources(snapshot, id, fragments, provenance, window, cx)
    }

    fn append_sources(
        &mut self,
        snapshot: Arc<Snapshot>,
        id: String,
        items: Vec<(Origin, String)>,
        provenance: Vec<Option<crate::context::LocalSource>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        if items.is_empty()
            || self
                .snapshot(cx)
                .is_none_or(|now| !Arc::ptr_eq(&now, &snapshot))
            || self.import_target(&snapshot, cx).as_ref() != Some(&id)
        {
            return Err(CHANGED);
        }
        let mut fragments = Vec::new();
        let mut provenance = provenance.into_iter();
        for (origin, text) in items {
            if !crate::context::safe_text(&text) {
                return Err(INVALID_SELECTION);
            }
            let source = Source {
                sha256: text_hash(&text),
                text,
                origin,
                unsaved: false,
            };
            source.validate().map_err(|_| INVALID_SELECTION)?;
            fragments.push(Fragment {
                local: provenance.next().flatten(),
                index: fragments.len(),
                selection: None,
                disk: None,
                source,
            });
        }
        if self.git.is_some() {
            let entries = self.contexts.entries.entry(id).or_default();
            entries.extend(
                fragments
                    .iter()
                    .map(|item| FieldsPair::new(Some(item), window, cx)),
            );
            self.contexts.changed();
            return Ok(());
        }
        let opening = !self.contexts.open;
        if opening {
            self.context_action(ButtonAction::OpenSources, snapshot.clone(), window, cx)?;
        }
        if self.contexts.scope.as_ref() != Some(&key(&snapshot, &id)) {
            return Err(CHANGED);
        }
        let fields = self.contexts.entries.get_mut(&id).ok_or(CHANGED)?;
        if let [only] = fields.as_slice()
            && only.original.is_none()
            && only.command.read(cx).text(cx).is_empty()
            && only.output.read(cx).text(cx).is_empty()
        {
            fields.clear();
        }
        fields.extend(
            fragments
                .iter()
                .map(|fragment| FieldsPair::new(Some(fragment), window, cx)),
        );
        self.contexts.changed();
        self.keep_context(cx);
        if opening {
            self.context_action(ButtonAction::Refresh, snapshot, window, cx)?;
        }
        Ok(())
    }
}

pub(super) struct Followup {
    prepared: bool,
    pub(super) origin: Option<agent_hub::client::git_preview::Stand>,
    pub(super) proved_run: Option<u32>,
    pub(super) retry: bool,
    pub(super) manual: bool,
    pub(super) project: agent_hub::memory::Directory,
    run: Option<u32>,
    pub(super) task: String,
    pub(super) operation: OperationId,
    checkout: std::path::PathBuf,
    directory: agent_hub::memory::Directory,
    problems: Vec<workspace::ferron::HubProblem>,
    tests: Vec<(
        workspace::ferron::RepeatHubTests,
        agent_hub::memory::Directory,
        agent_hub::memory::Directory,
    )>,
    pub(super) accepted: bool,
    queue_revision: Option<u64>,
    completed: bool,
}

impl Board {
    pub(super) fn track_sources(
        &mut self,
        draft: &ContextDraft,
        id: &str,
        root: &str,
        branch: Option<String>,
        operation: Option<OperationId>,
        snapshot: &Snapshot,
    ) -> Result<(), &'static str> {
        let operation = operation.ok_or(CHANGED)?;
        let checkout = std::path::PathBuf::from(root);
        let directory = agent_hub::memory::Directory::capture(&checkout).map_err(|_| CHANGED)?;
        let project_root = std::path::Path::new(&snapshot.project.canonical_root);
        let project = agent_hub::memory::Directory::capture(project_root).map_err(|_| CHANGED)?;
        let mut problems = Vec::new();
        let mut tests: Vec<(
            workspace::ferron::RepeatHubTests,
            agent_hub::memory::Directory,
            agent_hub::memory::Directory,
        )> = Vec::new();
        for fragment in &draft.fragments {
            match &fragment.local {
                Some(crate::context::LocalSource::Problem(problem, _)) => {
                    problems.push(problem.clone());
                }
                Some(crate::context::LocalSource::Test(request, original)) => {
                    if let Some((existing, _, _)) = tests.iter_mut().find(|(other, _, _)| {
                        other.entry == request.entry
                            && other.tree == request.tree
                            && other.directory == request.directory
                    }) {
                        for test in &request.tests {
                            if !existing.tests.contains(test) {
                                existing.tests.push(test.clone());
                            }
                        }
                    } else {
                        let mut request = request.clone();
                        request.checkout = checkout.clone();
                        request.branch = branch.clone();
                        let module = request
                            .directory
                            .strip_prefix(project_root)
                            .map_err(|_| CHANGED)?;
                        let target = agent_hub::memory::Directory::capture(&checkout.join(module))
                            .map_err(|_| CHANGED)?;
                        tests.push((request, original.clone(), target));
                    }
                }
                Some(
                    crate::context::LocalSource::Git(_) | crate::context::LocalSource::File(_),
                )
                | None => {}
            }
        }
        if !problems.is_empty() || !tests.is_empty() {
            self.contexts.followup.push(Followup {
                prepared: branch.is_some(),
                origin: None,
                proved_run: None,
                retry: false,
                manual: false,
                project,
                run: None,
                task: id.to_owned(),
                operation,
                checkout,
                directory,
                problems,
                tests,
                accepted: false,
                queue_revision: None,
                completed: false,
            });
        }
        Ok(())
    }

    pub(super) fn accept_sources(&mut self, receipt: &Receipt) {
        if let Some(scope) = self.contexts.followup.iter_mut().find(|scope| {
            receipt.task.task_id == scope.task && receipt.operation_id == scope.operation
        }) {
            scope.accepted = true;
            scope.queue_revision = receipt.active.is_none().then_some(receipt.task.revision.0);
            scope.run = receipt
                .active
                .as_ref()
                .filter(|active| active.task_id == scope.task)
                .and_then(|active| active.run.map(|run| run.get()));
        }
    }

    pub(super) fn completed_sources(
        &mut self,
        snapshot: &Snapshot,
        cx: &mut Context<Self>,
    ) -> Vec<(OperationId, usize, String)> {
        let subscription = self.source.read(cx);
        if !snapshot.project.confirmed || subscription.permission(cx).is_none() {
            return vec![];
        }
        let comparison_owner = subscription.owner.clone();
        let home = self.git_home(cx);
        let working = if snapshot.configured_context
            && self
                .contexts
                .followup
                .iter()
                .any(|scope| scope.manual && scope.origin.is_none())
        {
            self.working_endpoint(cx)
        } else {
            None
        };
        let root_path = std::path::PathBuf::from(&snapshot.project.canonical_root);
        self.contexts.followup.retain(|scope| {
            if !scope.accepted {
                return true;
            }
            if snapshot
                .view
                .queue
                .iter()
                .any(|entry| entry.task_id == scope.task)
            {
                return true;
            }
            // The dequeue can precede the acknowledgement. An older view cannot prove removal.
            !scope.queue_revision.is_some_and(|revision| {
                snapshot
                    .view
                    .tasks
                    .iter()
                    .any(|card| card.task_id == scope.task && card.revision.0 > revision)
            }) || snapshot
                .view
                .active
                .iter()
                .any(|entry| entry.task_id == scope.task)
                || snapshot
                    .view
                    .results
                    .iter()
                    .any(|entry| entry.task_id == scope.task)
        });
        let mut actions = Vec::new();
        for scope in &mut self.contexts.followup {
            if !scope.accepted
                || snapshot
                    .view
                    .active
                    .iter()
                    .any(|entry| entry.task_id == scope.task)
                || snapshot
                    .view
                    .queue
                    .iter()
                    .any(|entry| entry.task_id == scope.task)
            {
                continue;
            }
            let Some(entry) = snapshot
                .view
                .results
                .iter()
                .filter(|entry| entry.task_id == scope.task)
                .max_by_key(|entry| entry.run)
            else {
                continue;
            };
            let run = entry.run.get();
            if scope.run.is_some_and(|expected| expected != run)
                || !matches!(
                    entry.state,
                    RunState::Completed | RunState::Failed | RunState::Interrupted
                )
            {
                continue;
            }
            if !scope.retry
                && (scope.manual || scope.origin.is_some())
                && let Some(home) = home.clone()
            {
                scope.manual = false;
                let root_path = root_path.clone();
                let working = working.clone();
                let queued_at = scope.queue_revision;
                let prepared = scope.prepared;
                let origin = scope.origin.take();
                let task = scope.task.clone();
                let operation = scope.operation.clone();
                let project = scope.project.clone();
                let directory = scope.directory.clone();
                let checkout = scope.checkout.clone();
                cx.spawn(async move |this, cx| {
                    let result = cx
                        .background_spawn({
                            let operation = operation.clone();
                            async move {
                                let mut origin = origin;
                                let check = (|| -> anyhow::Result<Option<u32>> {
                                    anyhow::ensure!(
                                        project.matches(&root_path) && directory.matches(&checkout),
                                        "Project changed"
                                    );
                                    if origin.is_none() {
                                        let mut stand = prepared::request(
                                            working, &home, &root_path, prepared,
                                        )?;
                                        stand.verify_completed_receipt(&task, &operation)?;
                                        origin = Some(stand);
                                    }
                                    let stand = origin
                                        .as_mut()
                                        .ok_or_else(|| anyhow::anyhow!("Access required"))?;
                                    let found =
                                        stand.attempt_run(&task, &operation, run, queued_at)?;
                                    anyhow::ensure!(
                                        project.matches(&root_path) && directory.matches(&checkout),
                                        "Checkout changed"
                                    );
                                    Ok(found)
                                })();
                                (check, origin)
                            }
                        })
                        .await;
                    this.update(cx, |board, cx| {
                        if matches!(result.0, Ok(None)) {
                            board
                                .contexts
                                .followup
                                .retain(|scope| scope.operation != operation);
                            cx.notify();
                            return;
                        }
                        if let Some(scope) = board
                            .contexts
                            .followup
                            .iter_mut()
                            .find(|scope| scope.operation == operation)
                        {
                            let (check, origin) = result;
                            let disconnected = check
                                .as_ref()
                                .is_err_and(agent_hub::client::git_preview::needs_access);
                            scope.proved_run =
                                check.log_err().flatten().filter(|found| *found == run);
                            scope.retry = scope.proved_run.is_none();
                            if scope.retry && !disconnected {
                                scope.origin = origin;
                            }
                            cx.notify();
                        }
                    })
                    .log_err();
                })
                .detach();
            }
            if entry.state == RunState::Interrupted || scope.proved_run != Some(run) {
                continue;
            }
            if !scope.completed {
                scope.completed = true;
                if !scope.problems.is_empty() {
                    let owner = comparison_owner.clone();
                    let checkout = scope.checkout.clone();
                    let directory = scope.directory.clone();
                    let event = workspace::ferron::HubComparison {
                        checkout_current: Arc::new(move || directory.matches(&checkout)),
                        task: scope.task.clone(),
                        run,
                        root: scope.checkout.clone(),
                        problems: scope.problems.clone(),
                    };
                    cx.defer(move |cx| {
                        owner.update(cx, |_, cx| cx.emit(event)).log_err();
                    });
                }
            }
            for (index, (request, _, _)) in scope.tests.iter().enumerate() {
                let names = request
                    .tests
                    .iter()
                    .map(|(index, label)| format!("{} · {label}", index + 1))
                    .collect::<Vec<_>>()
                    .join(", ");
                actions.push((
                    scope.operation.clone(),
                    index,
                    format!(
                        "#{} · {run} · {} · {names}",
                        scope.task,
                        request.checkout.display()
                    ),
                ));
            }
        }
        actions
    }

    pub(super) fn repeat_selected(
        &mut self,
        operation: OperationId,
        index: usize,
        snapshot: &Snapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .completed_sources(snapshot, cx)
            .iter()
            .any(|(id, item, _)| id == &operation && *item == index)
            && let Some((request, directory, target)) = self
                .contexts
                .followup
                .iter()
                .find(|scope| scope.operation == operation)
                .and_then(|scope| scope.tests.get(index))
            && self.contexts.followup.iter().any(|scope| {
                scope.operation == operation
                    && scope
                        .project
                        .matches(std::path::Path::new(&snapshot.project.canonical_root))
                    && scope.directory.matches(&scope.checkout)
            })
            && directory.matches(&request.directory)
            && let Ok(module) = request
                .directory
                .strip_prefix(&snapshot.project.canonical_root)
            && target.matches(&request.checkout.join(module))
        {
            window.dispatch_action(Box::new(request.clone()), cx);
        } else {
            self.message = Some(CHANGED);
            cx.notify();
        }
    }
}

#[cfg(test)]
#[test]
fn repeat_rejects_replaced_nested_module_even_if_checkout_matches() -> anyhow::Result<()> {
    use agent_hub::memory::Directory;
    let temporary = tempfile::tempdir()?;
    let checkout = temporary.path().canonicalize()?;
    let module = checkout.join("packages/module");
    std::fs::create_dir_all(&module)?;
    let root = Directory::capture(&checkout)?;
    let target = Directory::capture(&module)?;
    assert!(root.matches(&checkout) && target.matches(&module));
    std::fs::rename(&module, checkout.join("original"))?;
    std::fs::create_dir(&module)?;
    assert!(root.matches(&checkout));
    assert!(!target.matches(&module));
    Ok(())
}

impl Board {
    pub(super) fn check_script(
        &mut self,
        path: project::ProjectPath,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(snapshot) = self.snapshot(cx) else {
            return;
        };
        if self.busy
            || !self.git.as_ref().is_some_and(|flow| flow.allows_check())
            || !snapshot.configured_context
            || self.source_path(&snapshot, &path, cx).is_none()
        {
            return;
        }
        let Some(task) = self.import_target(&snapshot, cx) else {
            return;
        };
        let root = std::path::PathBuf::from(&snapshot.project.canonical_root);
        let relative = path.path.as_unix_str().to_owned();
        self.busy = true;
        cx.spawn_in(window, async move |this, cx| {
            let result = agent_hub::review::transfer::run_check(
                &root,
                std::path::Path::new(&relative),
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(30)),
                || {
                    this.read_with(cx, |board, cx| {
                        board.snapshot(cx).is_some_and(|current| {
                            current.session_id == snapshot.session_id
                                && board.git.as_ref().is_some_and(|flow| flow.allows_check())
                                && board.source_path(&current, &path, cx).is_some()
                                && crate::context::available_checks(
                                    board.source.read(cx).project.read(cx),
                                    &root,
                                    cx,
                                )
                                .contains(&path)
                        })
                    })
                    .unwrap_or(false)
                },
            )
            .await;
            this.update_in(cx, |board, window, cx| {
                board.busy = false;
                board.message = (|| {
                    let current = board.snapshot(cx).ok_or(CHANGED)?;
                    if current.session_id != snapshot.session_id
                        || board.source_path(&current, &path, cx).is_none()
                    {
                        return Err(CHANGED);
                    }
                    let result = result.map_err(|_| INVALID_SELECTION)?;
                    if !result.script.current() {
                        return Err(CHANGED);
                    }
                    let name = path.path.as_unix_str().to_owned();
                    let text = crate::context::checked_output(&result);
                    let (runner, language) = crate::context::check_command(&name);
                    let command = Origin::Command {
                        command: format!("{runner} {name}"),
                        exit_code: result.status,
                        redacted: true,
                        truncated: result.truncated,
                        build_system: Some(language.into()),
                        stack: None,
                    };
                    let test = Origin::Test {
                        test_name: name.clone(),
                        module: ".".into(),
                        path: Some(name.clone()),
                        start_line: None,
                        end_line: None,
                        build_system: Some(language.into()),
                        stack: None,
                    };
                    let pin = crate::context::LocalSource::File(result.script);
                    let status = if result.status == Some(0) {
                        "passed"
                    } else {
                        "failed"
                    };
                    board.append_sources(
                        current,
                        task,
                        vec![(command, text), (test, format!("{name} · {status}"))],
                        vec![Some(pin.clone()), Some(pin)],
                        window,
                        cx,
                    )
                })()
                .err();
                cx.notify()
            })
        })
        .detach_and_log_err(cx);
        cx.notify();
    }
}

fn diagnostic_in_root(row: &workspace::ferron::Problem, root: settings::WorktreeId) -> bool {
    row.target
        .as_ref()
        .is_some_and(|(path, ..)| path.worktree_id == root)
}

fn selection_current(
    preview: &crate::context::SelectionStamp,
    current: Option<&crate::context::SelectionStamp>,
) -> bool {
    current == Some(preview)
}

#[test]
fn diagnostics_filtered_by_root() -> anyhow::Result<()> {
    let root = settings::WorktreeId::from_usize(1);
    let path = project::ProjectPath {
        worktree_id: root,
        path: util::rel_path::RelPath::from_unix_str("src/main.rs")?.into_arc(),
    };
    let mut row = workspace::ferron::Problem {
        build: None,
        diagnostic: None,
        source: "test",
        message: "error".into(),
        warning: false,
        target: Some((path, 1, 1)),
    };
    assert!(diagnostic_in_root(&row, root));
    assert!(!diagnostic_in_root(
        &row,
        settings::WorktreeId::from_usize(2)
    ));
    row.target = None;
    assert!(!diagnostic_in_root(&row, root));
    Ok(())
}

#[cfg(all(test, feature = "ferron-tests"))]
#[gpui::test]
async fn changed_buffer_needs_preview(cx: &mut gpui::TestAppContext) {
    let editor = cx.new(|_| ());
    let buffer = cx.new(|_| ());
    let stamp = crate::context::SelectionStamp {
        editor: editor.entity_id(),
        buffer: buffer.entity_id(),
        version: clock::Global::new(),
        range: 0..3,
        path: "src/main.rs".into(),
        unsaved: true,
    };
    let mut current = stamp.clone();
    assert!(selection_current(&stamp, Some(&current)));
    current
        .version
        .observe(clock::Lamport::new(clock::ReplicaId::new(1)).tick());
    assert!(!selection_current(&stamp, Some(&current)));
    assert!(selection_current(&current, Some(&current)));
    assert!(!selection_current(&stamp, None));
}
