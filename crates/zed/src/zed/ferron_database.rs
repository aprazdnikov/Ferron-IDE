mod diagram;
use anyhow::{Context as _, Result, ensure};
use db::kvp::KeyValueStore;
use editor::Editor;
use futures::{AsyncBufReadExt, AsyncWriteExt, io::BufReader};
use gpui::{Action, ClipboardItem, Entity, EventEmitter, FocusHandle, Focusable, WeakEntity};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    time::Instant,
};
use ui::{Tooltip, prelude::*};
use util::{
    ResultExt as _,
    command::{Child, Stdio, new_command},
};
use workspace::{
    Workspace,
    dock::{DockPosition, Panel, PanelEvent},
};

gpui::actions!(database, [ToggleFocus]);
const KEY: &str = "ferron.database.sources.v1";
const WORKER: &str = include_str!("../../../../ferron/profiles/sql/ferron_database.py");

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Source {
    engine: String,
    target: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Reply {
    structure: Option<Structure>,
    preview: Vec<String>,
    keys: Vec<String>,
    generated: Vec<String>,
    versions: Vec<String>,
    protected: Vec<Vec<String>>,
    columns: Vec<String>,
    rows: Vec<Vec<Option<String>>>,
    truncated: bool,
    error: String,
    message: String,
    pending: bool,
    changed: i64,
}

async fn exchange(
    mut child: Child,
    input: String,
    language: settings::UiLanguage,
) -> Result<(Reply, Option<Child>)> {
    let stdin = child
        .stdin
        .as_mut()
        .context(language.translate("Missing database input"))?;
    stdin.write_all(format!("{input}\n").as_bytes()).await?;
    stdin.flush().await?;
    let mut line = String::new();
    BufReader::new(
        child
            .stdout
            .as_mut()
            .context(language.translate("Missing database output"))?,
    )
    .read_line(&mut line)
    .await?;
    let reply: Reply = serde_json::from_str(&line).context(
        language.translate("Database worker stopped. Check FERRON_SQL_PYTHON and Python 3."),
    )?;
    ensure!(reply.error.is_empty(), "{}", reply.error);
    if reply.pending {
        return Ok((reply, Some(child)));
    }
    ensure!(
        child.status().await?.success(),
        language.translate("Database worker exited unexpectedly")
    );
    Ok((reply, None))
}

fn worker(cx: &App) -> Result<Child> {
    let python = match std::env::var_os("FERRON_SQL_PYTHON") {
        Some(path) => {
            ensure!(
                Path::new(&path).is_absolute(),
                settings::UiLanguage::label(cx, "FERRON_SQL_PYTHON must be an absolute path")
            );
            path
        }
        None => if cfg!(windows) { "python" } else { "python3" }.into(),
    };
    new_command(python)
        .args(["-I", "-u", "-X", "utf8", "-c", WORKER])
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context(settings::UiLanguage::label(
            cx,
            "Cannot start Python 3. Check FERRON_SQL_PYTHON",
        ))
}

fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

#[derive(Default)]
struct Table {
    kind: String,
    columns: Vec<(String, String)>,
}
type Catalog = BTreeMap<String, BTreeMap<String, Table>>;
fn catalog(reply: Reply) -> Catalog {
    let mut schemas = Catalog::new();
    for row in reply.rows {
        if let [
            Some(schema),
            Some(name),
            Some(kind),
            Some(column),
            datatype,
            flag,
        ] = row.as_slice()
        {
            let table = schemas
                .entry(schema.clone())
                .or_default()
                .entry(name.clone())
                .or_default();
            table.kind = kind.clone();
            let constraint = match flag.as_deref() {
                Some("NO") => " NOT NULL",
                Some("YES" | "0") | None => "",
                _ => " PK",
            };
            table.columns.push((
                column.clone(),
                format!("{}{constraint}", datatype.as_deref().unwrap_or_default()),
            ));
        }
    }
    schemas
}

pub(super) fn install(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    if !workspace.project().read(cx).is_local() {
        return;
    }
    let workspace_handle = cx.weak_entity();
    let panel = cx.new(|cx| DatabasePanel::new(workspace_handle, window, cx));
    workspace.add_panel(panel, window, cx);
    workspace.register_action(|workspace, _: &ToggleFocus, window, cx| {
        workspace.toggle_panel_focus::<DatabasePanel>(window, cx);
    });
}

struct Console {
    editor: Entity<Editor>,
    history: Vec<String>,
}

impl Console {
    fn new(window: &mut Window, cx: &mut Context<DatabasePanel>) -> Self {
        let editor = cx.new(|cx| Editor::auto_height(3, 6, window, cx));
        editor.update(cx, |editor, cx| {
            editor.set_placeholder_text("SELECT …", window, cx)
        });
        cx.subscribe(&editor, |_, _, _: &editor::EditorEvent, cx| cx.notify())
            .detach();
        Self {
            editor,
            history: Vec::new(),
        }
    }
}

const PAGE_SIZE: usize = 100;

#[derive(Clone, Default, Serialize)]
struct Page {
    width: usize,
    offset: usize,
    sort: Option<usize>,
    descending: bool,
    filter: String,
}

#[derive(Default)]
struct Draft {
    row: Option<usize>,
    delete: bool,
    cells: BTreeMap<usize, Option<Entity<Editor>>>,
}

#[derive(Deserialize)]
struct Structure {
    edges: Vec<diagram::Edge>,
    kind: String,
    ddl: String,
    columns: Vec<String>,
    constraints: Vec<String>,
    indexes: Vec<String>,
    links: Vec<(String, String, String)>,
}

struct StructureView {
    diagram: diagram::Diagram,
    object: (String, String),
    tab: usize,
    data: Option<Structure>,
    error: Option<String>,
}

enum DatabaseStatus {
    Message(String),
    Failure(String),
    Unconfirmed(String),
    Preview(usize),
    Columns(usize, bool),
    Pending(i64),
    Rows(usize, u128),
}

impl DatabaseStatus {
    fn display(&self, cx: &App) -> String {
        match self {
            Self::Message(message) => settings::UiLanguage::current(cx)
                .translate(message)
                .to_owned(),
            Self::Failure(error) => error.clone(),
            Self::Unconfirmed(error) => format!(
                "{} {error}",
                settings::UiLanguage::label(
                    cx,
                    "Commit was not confirmed. Check the database before retrying."
                )
            ),
            Self::Preview(count) => {
                settings::UiLanguage::label(cx, "{count} operations · SQL and parameters")
                    .replace("{count}", &count.to_string())
            }
            Self::Columns(count, truncated) => {
                let mut message = settings::UiLanguage::label(cx, "{count} columns")
                    .replace("{count}", &count.to_string());
                if *truncated {
                    message.push_str(settings::UiLanguage::label(cx, " · truncated"));
                }
                message
            }
            Self::Pending(count) => {
                settings::UiLanguage::label(cx, "{count} changed · rollback in 2 min")
                    .replace("{count}", &count.to_string())
            }
            Self::Rows(count, time) => settings::UiLanguage::label(cx, "{count} rows · {time} ms")
                .replace("{count}", &count.to_string())
                .replace("{time}", &time.to_string()),
        }
    }
}

struct DatabasePanel {
    structure: Option<StructureView>,
    table: Option<(String, String)>,
    drafts: BTreeMap<usize, Draft>,
    review: Option<(serde_json::Value, Vec<String>)>,
    grid_scroll: gpui::ScrollHandle,
    page: Page,
    result_query: String,
    row_filter: Entity<Editor>,
    workspace: WeakEntity<Workspace>,
    focus: FocusHandle,
    position: DockPosition,
    sources: Vec<Source>,
    active: Option<Source>,
    adding: bool,
    postgres: bool,
    target: Entity<Editor>,
    filter: Entity<Editor>,
    console: Console,
    inactive: BTreeMap<Source, Console>,
    schemas: Catalog,
    collapsed: BTreeSet<String>,
    expanded: BTreeSet<(String, String)>,
    result: Reply,
    status: DatabaseStatus,
    error: bool,
    busy: bool,
    pending: Option<Child>,
    rollback_timer: Option<gpui::Task<()>>,
    show_history: bool,
}

impl DatabasePanel {
    fn new(workspace: WeakEntity<Workspace>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let sources: Vec<Source> = KeyValueStore::global(cx)
            .read_kvp(KEY)
            .log_err()
            .flatten()
            .and_then(|data| serde_json::from_str(&data).log_err())
            .unwrap_or_default();
        let row_filter = cx.new(|cx| Editor::single_line(window, cx));
        row_filter.update(cx, |editor, cx| {
            editor.set_placeholder_text(settings::UiLanguage::label(cx, "Filter rows…"), window, cx)
        });
        let target = cx.new(|cx| Editor::single_line(window, cx));
        let filter = cx.new(|cx| Editor::single_line(window, cx));
        filter.update(cx, |editor, cx| {
            editor.set_placeholder_text(
                settings::UiLanguage::label(cx, "Filter tables and columns"),
                window,
                cx,
            )
        });
        let console = Console::new(window, cx);
        cx.subscribe(&filter, |_, _, _: &editor::EditorEvent, cx| cx.notify())
            .detach();
        Self {
            workspace,
            focus: cx.focus_handle(),
            position: DockPosition::Right,
            adding: sources.is_empty(),
            sources,
            active: None,
            postgres: false,
            target,
            filter,
            console,
            schemas: Catalog::new(),
            collapsed: BTreeSet::new(),
            expanded: BTreeSet::new(),
            result: Reply::default(),
            structure: None,
            table: None,
            drafts: BTreeMap::new(),
            review: None,
            grid_scroll: gpui::ScrollHandle::new(),
            page: Page::default(),
            result_query: String::new(),
            row_filter,
            status: DatabaseStatus::Message("Select a data source".into()),
            error: false,
            busy: false,
            pending: None,
            rollback_timer: None,
            inactive: BTreeMap::new(),
            show_history: false,
        }
    }

    fn save(&self, cx: &mut Context<Self>) {
        let store = KeyValueStore::global(cx);
        if let Some(data) = serde_json::to_string(&self.sources).log_err() {
            cx.background_spawn(async move { store.write_kvp(KEY.into(), data).await })
                .detach_and_log_err(cx);
        }
    }
    fn locked(&self) -> bool {
        self.busy || self.pending.is_some() || !self.drafts.is_empty()
    }
    fn select(&mut self, source: Option<Source>, window: &mut Window, cx: &mut Context<Self>) {
        if self.locked() {
            return;
        }
        if self.active != source {
            if let Some(previous) = self.active.take() {
                let next = source
                    .as_ref()
                    .and_then(|key| self.inactive.remove(key))
                    .unwrap_or_else(|| Console::new(window, cx));
                let old = std::mem::replace(&mut self.console, next);
                if self.sources.contains(&previous) {
                    self.inactive.insert(previous, old);
                }
            } else if let Some(next) = source.as_ref().and_then(|key| self.inactive.remove(key)) {
                self.console = next;
            }
        }
        self.table = None;
        self.active = source;
        self.adding = self.sources.is_empty();
        self.schemas.clear();
        self.expanded.clear();
        self.collapsed.clear();
        self.show_history = false;
        self.result_query.clear();
        self.result = Reply::default();
        self.status = DatabaseStatus::Message("Select a data source".into());
        self.error = false;
        self.filter
            .update(cx, |editor, cx| editor.set_text("", window, cx));
        if self.active.is_some() {
            self.run("schema", String::new(), cx)
        }
        cx.notify();
    }

    fn connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.locked() {
            return;
        }
        let target = self.target.read(cx).text(cx).trim().to_owned();
        if self.postgres
            && (target.is_empty()
                || !target
                    .chars()
                    .all(|c| c.is_alphanumeric() || ".-_".contains(c)))
            || !self.postgres && !Path::new(&target).is_absolute()
        {
            self.status = DatabaseStatus::Message(
                "Enter an absolute path or a PostgreSQL service name".into(),
            );
            self.error = true;
            cx.notify();
            return;
        }
        let source = Source {
            engine: if self.postgres { "postgres" } else { "sqlite" }.into(),
            target,
        };
        if !self.sources.contains(&source) {
            self.sources.push(source.clone());
            self.save(cx)
        }
        self.select(Some(source), window, cx)
    }

    fn run(&mut self, mode: &'static str, query: String, cx: &mut Context<Self>) {
        self.execute(mode, query, None, cx)
    }

    fn worker_task(
        child: Child,
        input: String,
        cx: &mut Context<Self>,
    ) -> gpui::Task<Result<(Reply, Option<Child>)>> {
        let language = settings::UiLanguage::current(cx);
        let timeout = cx
            .background_executor()
            .timer(std::time::Duration::from_secs(30));
        cx.background_spawn(async move {
            smol::future::race(exchange(child, input, language), async move {
                timeout.await;
                anyhow::bail!(language.translate("Database worker timed out after 30 seconds"))
            })
            .await
        })
    }
    fn inspect(&mut self, object: (String, String), tab: usize, cx: &mut Context<Self>) {
        if self.locked() {
            return;
        }
        let Some(source) = &self.active else { return };
        let request = serde_json::json!({"engine":source.engine,"target":source.target,"mode":"structure","query":"","table":object});
        self.structure = Some(StructureView {
            diagram: Default::default(),
            object,
            tab,
            data: None,
            error: None,
        });
        cx.notify();
        let child = match worker(cx) {
            Ok(child) => child,
            Err(error) => {
                if let Some(view) = &mut self.structure {
                    view.error = Some(format!("{error:#}"));
                }
                return;
            }
        };
        self.busy = true;
        let task = Self::worker_task(child, request.to_string(), cx);
        let language = settings::UiLanguage::current(cx);
        cx.spawn(async move |this, cx| {
            let response = task.await.and_then(|(reply, _)| {
                reply
                    .structure
                    .context(language.translate("Missing structure"))
            });
            this.update(cx, |this, cx| {
                this.busy = false;
                if let Some(view) = &mut this.structure {
                    match response {
                        Ok(data) => view.data = Some(data),
                        Err(error) => view.error = Some(format!("{error:#}")),
                    }
                }
                cx.notify()
            })
        })
        .detach_and_log_err(cx)
    }

    fn structure_view(&self, view: &StructureView, cx: &mut Context<Self>) -> impl IntoElement {
        let title = format!("{}.{}", view.object.0, view.object.1);
        let object = view.object.clone();
        let tab = view.tab;
        let mut panel = v_flex()
            .size_full()
            .track_focus(&self.focus)
            .overflow_hidden()
            .child(
                h_flex()
                    .gap_1()
                    .p_1()
                    .child(
                        IconButton::new("back-to-data", IconName::ChevronLeft)
                            .tooltip(Tooltip::text(settings::UiLanguage::label(
                                cx,
                                "Back to Database",
                            )))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.structure = None;
                                cx.notify()
                            })),
                    )
                    .child(div().flex_1().min_w_0().child(Label::new(title).truncate()))
                    .child(
                        IconButton::new("reload-object", IconName::RefreshTitle)
                            .disabled(self.busy)
                            .tooltip(Tooltip::text(settings::UiLanguage::label(
                                cx,
                                "Refresh structure",
                            )))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.inspect(object.clone(), tab, cx)
                            })),
                    ),
            )
            .child(
                div().px_2().child(
                    Label::new(
                        self.active
                            .as_ref()
                            .map(|source| source.target.clone())
                            .unwrap_or_default(),
                    )
                    .size(LabelSize::Small)
                    .color(Color::Muted)
                    .truncate(),
                ),
            );
        let Some(data) = &view.data else {
            return panel.child(
                div().p_2().child(
                    Label::new(view.error.clone().unwrap_or_else(|| {
                        settings::UiLanguage::label(cx, "Loading structure…").into()
                    }))
                    .color(if view.error.is_some() {
                        Color::Error
                    } else {
                        Color::Muted
                    }),
                ),
            );
        };
        let tabs = [
            "DDL",
            "Columns",
            "Constraints",
            "Indexes",
            "Relations",
            "ER",
        ];
        panel = panel.child(
            h_flex()
                .id("object-tabs")
                .overflow_x_scroll()
                .px_1()
                .py_2()
                .children(tabs.into_iter().enumerate().map(|(index, name)| {
                    Button::new(("object-tab", index), name)
                        .toggle_state(index == tab)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(view) = &mut this.structure {
                                view.tab = index;
                            }
                            cx.notify()
                        }))
                })),
        );
        if tab == 5 {
            return panel.child(self.diagram(view, data, cx));
        }
        let entries = match tab {
            1 => data.columns.clone(),
            2 => data.constraints.clone(),
            3 => data.indexes.clone(),
            4 => data
                .links
                .iter()
                .map(|(_, _, description)| description.clone())
                .collect(),
            _ => vec![data.ddl.clone()],
        };
        let copy = entries.join("\n\n");
        let caption = if tab == 0 {
            if self
                .active
                .as_ref()
                .is_some_and(|source| source.engine == "postgres")
            {
                format!("{} · reconstructed DDL", data.kind)
            } else {
                format!("{} · sqlite_schema", data.kind)
            }
        } else {
            format!("{} · {}", data.kind, entries.len())
        };
        panel = panel.child(
            h_flex()
                .px_2()
                .pb_1()
                .child(
                    Label::new(caption)
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
                .child(div().flex_1())
                .child(
                    IconButton::new("copy-section", IconName::Copy)
                        .disabled(copy.is_empty())
                        .tooltip(Tooltip::text(settings::UiLanguage::label(
                            cx,
                            "Copy section",
                        )))
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))
                        }),
                ),
        );
        let mut body = v_flex()
            .id(("structure-content", tab))
            .flex_1()
            .min_h_0()
            .overflow_y_scroll();
        if entries.is_empty() {
            body = body.child(div().p_2().child(
                Label::new(settings::UiLanguage::label(cx, "No entries")).color(Color::Muted),
            ))
        }
        for (index, entry) in entries.into_iter().enumerate() {
            let mut item = v_flex()
                .flex_none()
                .gap_1()
                .p_2()
                .border_t_1()
                .border_color(cx.theme().colors().border)
                .child(Label::new(entry).size(LabelSize::Small));
            if tab == 4
                && let Some((schema, name, _)) = data.links.get(index)
            {
                let target = (schema.clone(), name.clone());
                item = item.child(
                    h_flex().child(
                        Button::new(("inspect-link", index), format!("Open {schema}.{name}"))
                            .start_icon(Icon::new(IconName::ListTree))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.inspect(target.clone(), 4, cx)
                            })),
                    ),
                );
            }
            body = body.child(item)
        }
        panel.child(body)
    }

    fn execute(
        &mut self,
        mode: &'static str,
        query: String,
        page: Option<Page>,
        cx: &mut Context<Self>,
    ) {
        let Some(source) = self.active.as_ref() else {
            return;
        };
        if self.busy
            || (!self.drafts.is_empty()
                && !matches!(mode, "preview" | "edit" | "commit" | "rollback"))
        {
            return;
        }
        let mut submitted = None;
        let (child, input) = if let Some(child) = self.pending.take() {
            if !matches!(mode, "commit" | "rollback") {
                self.pending = Some(child);
                return;
            }
            self.rollback_timer.take();
            (child, mode.to_owned())
        } else {
            if !matches!(mode, "read" | "write" | "schema" | "edit" | "preview") {
                return;
            }
            let child = match worker(cx) {
                Ok(child) => child,
                Err(error) => {
                    self.error = true;
                    self.status = DatabaseStatus::Failure(format!("{error:#}"));
                    cx.notify();
                    return;
                }
            };
            if matches!(mode, "read" | "write") && page.is_none() {
                self.console.history.retain(|entry| entry != &query);
                self.console.history.insert(0, query.clone());
                self.console.history.truncate(20);
                self.show_history = false;
            }
            if mode == "preview" {
                match self.changes(cx) {
                    Ok(changes) => submitted = Some(changes),
                    Err(error) => {
                        self.error = true;
                        self.status = DatabaseStatus::Failure(error.to_string());
                        cx.notify();
                        return;
                    }
                }
            } else if mode == "edit" {
                let Some((changes, _)) = self.review.take() else {
                    return;
                };
                submitted = Some(changes);
            }
            if matches!(mode, "schema" | "write") {
                self.table = None;
            }
            let request = serde_json::json!({
                "table":self.table,
                "change":submitted,
                "page":page,
                "engine":source.engine,
                "target":source.target,
                "mode":mode,
                "query":query,
                "confirmed":matches!(mode,"write"|"edit")
            });
            (child, request.to_string())
        };
        if mode == "schema" {
            self.schemas.clear()
        }
        self.busy = true;
        self.error = false;
        self.status = DatabaseStatus::Message("Running…".into());
        if page.is_none() && self.drafts.is_empty() {
            self.result = Reply::default();
            self.result_query.clear();
        }
        cx.notify();
        let start = Instant::now();
        let task = Self::worker_task(child, input, cx);
        cx.spawn(async move |this, cx| {
            let response = task.await;
            this.update(cx, |this, cx| {
                this.busy = false;
                match response {
                    Err(error) => {
                        if matches!(mode, "commit" | "rollback") && !this.drafts.is_empty() {
                            this.drafts.clear();
                            this.result = Reply::default();
                            this.result_query.clear();
                        }
                        this.status = if mode == "commit" {
                            DatabaseStatus::Unconfirmed(format!("{error:#}"))
                        } else {
                            DatabaseStatus::Failure(format!("{error:#}"))
                        };
                        this.error = true;
                    }
                    Ok((reply, pending)) => {
                        this.pending = pending;
                        let truncated = reply.truncated;
                        this.status = if mode == "preview" {
                            let count = reply.preview.len();
                            this.review = submitted.map(|changes| (changes, reply.preview));
                            DatabaseStatus::Preview(count)
                        } else if mode == "schema" {
                            let count = reply.rows.len();
                            this.schemas = catalog(reply);
                            DatabaseStatus::Columns(count, truncated)
                        } else if reply.pending {
                            let timer = cx
                                .background_executor()
                                .timer(std::time::Duration::from_secs(120));
                            this.rollback_timer = Some(cx.spawn(async move |this, cx| {
                                timer.await;
                                this.update(cx, |this, cx| {
                                    if this.pending.is_some() {
                                        this.run("rollback", String::new(), cx)
                                    }
                                })
                                .log_err();
                            }));
                            DatabaseStatus::Pending(reply.changed)
                        } else if !reply.message.is_empty() && !this.drafts.is_empty() {
                            let last_deleted = reply.message == "Committed"
                                && !this.result.rows.is_empty()
                                && this.drafts.values().filter(|draft| draft.delete).count()
                                    == this.result.rows.len();
                            this.drafts.clear();
                            this.change_page(
                                |page| {
                                    if last_deleted {
                                        page.offset = page.offset.saturating_sub(PAGE_SIZE);
                                    }
                                },
                                cx,
                            );
                            return;
                        } else if !reply.message.is_empty() {
                            DatabaseStatus::Message(reply.message)
                        } else {
                            let count = reply.rows.len();
                            let mut reply = reply;
                            if page.is_some() && reply.keys.is_empty() {
                                reply.columns = std::mem::take(&mut this.result.columns);
                            }
                            this.result_query = query;
                            let horizontal = if page.is_some() {
                                this.grid_scroll.offset().x
                            } else {
                                px(0.)
                            };
                            this.grid_scroll.set_offset(gpui::point(horizontal, px(0.)));
                            this.page = page.unwrap_or_default();
                            this.result = reply;
                            DatabaseStatus::Rows(count, start.elapsed().as_millis())
                        };
                    }
                }
                cx.notify();
            })
        })
        .detach_and_log_err(cx);
    }
}
impl EventEmitter<PanelEvent> for DatabasePanel {}
impl Focusable for DatabasePanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}
impl Panel for DatabasePanel {
    fn persistent_name() -> &'static str {
        "Database"
    }
    fn panel_key() -> &'static str {
        "FerronDatabase"
    }
    fn position(&self, _: &Window, _: &App) -> DockPosition {
        self.position
    }
    fn position_is_valid(&self, p: DockPosition) -> bool {
        matches!(p, DockPosition::Left | DockPosition::Right)
    }
    fn set_position(&mut self, position: DockPosition, _: &mut Window, cx: &mut Context<Self>) {
        self.position = position;
        cx.notify()
    }
    fn default_size(&self, _: &Window, _: &App) -> Pixels {
        px(440.)
    }
    fn icon(&self, _: &Window, _: &App) -> Option<IconName> {
        Some(IconName::Table)
    }
    fn icon_tooltip(&self, _: &Window, cx: &App) -> Option<&'static str> {
        Some(settings::UiLanguage::label(cx, "Database"))
    }
    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(ToggleFocus)
    }
    fn activation_priority(&self) -> u32 {
        8
    }
}
impl DatabasePanel {
    fn toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let disabled = self.locked() || self.active.is_none();
        h_flex()
            .p_1()
            .gap_1()
            .child(Label::new(settings::UiLanguage::label(cx, "Database")))
            .child(div().flex_1())
            .child(
                IconButton::new("add", IconName::Plus)
                    .tooltip(Tooltip::text(settings::UiLanguage::label(
                        cx,
                        "Add data source",
                    )))
                    .disabled(self.locked())
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.adding = !this.adding;
                        this.target
                            .update(cx, |editor, cx| editor.set_text("", window, cx));
                        cx.notify()
                    })),
            )
            .child(
                IconButton::new("refresh", IconName::RefreshTitle)
                    .tooltip(Tooltip::text(settings::UiLanguage::label(
                        cx,
                        "Refresh schema",
                    )))
                    .disabled(disabled)
                    .on_click(cx.listener(|this, _, _, cx| this.run("schema", String::new(), cx))),
            )
            .child(
                IconButton::new("remove", IconName::Trash)
                    .tooltip(Tooltip::text(settings::UiLanguage::label(
                        cx,
                        "Forget selected source",
                    )))
                    .disabled(disabled)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.sources
                            .retain(|source| Some(source) != this.active.as_ref());
                        this.save(cx);
                        this.select(None, window, cx)
                    })),
            )
    }
    fn form(&self, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .p_2()
            .gap_1()
            .child(
                h_flex()
                    .gap_1()
                    .children(["SQLite", "PostgreSQL"].into_iter().enumerate().map(
                        |(index, name)| {
                            Button::new(name, name)
                                .toggle_state(self.postgres == (index == 1))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.postgres = index == 1;
                                    this.target
                                        .update(cx, |editor, cx| editor.set_text("", window, cx));
                                    cx.notify()
                                }))
                        },
                    )),
            )
            .child(
                Label::new(if self.postgres {
                    settings::UiLanguage::label(cx, "Service name from pg_service.conf")
                } else {
                    settings::UiLanguage::label(cx, "SQLite file · absolute path")
                })
                .color(Color::Muted)
                .size(LabelSize::Small),
            )
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .p_1()
                            .bg(cx.theme().colors().editor_background)
                            .child(self.target.clone()),
                    )
                    .when(!self.postgres, |row| {
                        row.child(IconButton::new("browse", IconName::FolderOpen).on_click(
                            cx.listener(|_, _, window, cx| {
                                let paths = cx.prompt_for_paths(gpui::PathPromptOptions {
                                    files: true,
                                    directories: false,
                                    multiple: false,
                                    prompt: Some(
                                        settings::UiLanguage::label(cx, "Open SQLite").into(),
                                    ),
                                });
                                cx.spawn_in(window, async move |this, cx| {
                                    if let Some(path) =
                                        paths.await??.and_then(|mut paths| paths.pop())
                                    {
                                        this.update_in(cx, |this, window, cx| {
                                            this.target.update(cx, |editor, cx| {
                                                editor.set_text(
                                                    path.to_string_lossy().into_owned(),
                                                    window,
                                                    cx,
                                                )
                                            })
                                        })?;
                                    }
                                    anyhow::Ok(())
                                })
                                .detach_and_log_err(cx)
                            }),
                        ))
                    })
                    .child(
                        Button::new("connect", settings::UiLanguage::label(cx, "Connect"))
                            .disabled(self.locked())
                            .on_click(cx.listener(|this, _, window, cx| this.connect(window, cx))),
                    ),
            )
    }

    fn tree(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut tree = v_flex()
            .id("catalog")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll();
        let filter = self.filter.read(cx).text(cx).to_lowercase();
        let mut index = 0usize;
        for (number, source) in self.sources.iter().cloned().enumerate() {
            let active = Some(&source) == self.active.as_ref();
            let postgres = source.engine == "postgres";
            let title = if source.engine == "sqlite" {
                Path::new(&source.target)
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned()
            } else {
                source.target.clone()
            };
            tree = tree.child(
                Button::new(("source", number), format!("{title}  ·  {}", source.engine))
                    .start_icon(Icon::new(IconName::Server))
                    .toggle_state(active)
                    .tooltip(Tooltip::text(source.target.clone()))
                    .disabled(self.locked())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.select((!active).then(|| source.clone()), window, cx)
                    })),
            );
            if !active {
                continue;
            }
            for (schema, tables) in &self.schemas {
                index += 1;
                let closed = self.collapsed.contains(schema) && filter.is_empty();
                let key = schema.clone();
                tree = tree.child(
                    div().pl_3().child(
                        Button::new(("schema", index), schema.clone())
                            .start_icon(Icon::new(if closed {
                                IconName::ChevronRight
                            } else {
                                IconName::ChevronDown
                            }))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if !this.collapsed.remove(&key) {
                                    this.collapsed.insert(key.clone());
                                }
                                cx.notify()
                            })),
                    ),
                );
                if closed {
                    continue;
                }
                for (name, table) in tables {
                    let matches = name.to_lowercase().contains(&filter);
                    if !matches
                        && !table
                            .columns
                            .iter()
                            .any(|(column, _)| column.to_lowercase().contains(&filter))
                    {
                        continue;
                    }
                    index += 1;
                    let key = (schema.clone(), name.clone());
                    let structure = key.clone();
                    let preview = key.clone();
                    let expanded = self.expanded.contains(&key) || !matches;
                    let order = if postgres {
                        "CAST(preview AS TEXT)".to_owned()
                    } else {
                        table
                            .columns
                            .iter()
                            .map(|(name, _)| quote(name))
                            .collect::<Vec<_>>()
                            .join(", ")
                    };
                    let query = format!(
                        "SELECT * FROM {}.{} AS preview ORDER BY {order}",
                        quote(schema),
                        quote(name)
                    );
                    tree = tree.child(
                        h_flex()
                            .pl_6()
                            .pr_2()
                            .gap_1()
                            .child(
                                Button::new(("table", index), name.clone())
                                    .start_icon(Icon::new(if expanded {
                                        IconName::ChevronDown
                                    } else {
                                        IconName::ChevronRight
                                    }))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if !this.expanded.remove(&key) {
                                            this.expanded.insert(key.clone());
                                        }
                                        cx.notify()
                                    })),
                            )
                            .child(
                                Label::new(table.kind.to_lowercase())
                                    .color(Color::Muted)
                                    .size(LabelSize::Small),
                            )
                            .child(div().flex_1())
                            .child(
                                IconButton::new(("structure", index), IconName::ListTree)
                                    .tooltip(Tooltip::text(settings::UiLanguage::label(
                                        cx,
                                        "View structure and relations",
                                    )))
                                    .disabled(self.locked())
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.inspect(structure.clone(), 0, cx)
                                    })),
                            )
                            .child(
                                IconButton::new(("preview", index), IconName::PlayFilled)
                                    .tooltip(Tooltip::text(settings::UiLanguage::label(
                                        cx,
                                        "Preview rows",
                                    )))
                                    .disabled(self.locked())
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.table = Some(preview.clone());
                                        this.read_query(query.clone(), window, cx)
                                    })),
                            ),
                    );
                    if expanded {
                        for (column, datatype) in &table.columns {
                            tree = tree.child(
                                h_flex()
                                    .pl_12()
                                    .gap_2()
                                    .child(Label::new(column.clone()).size(LabelSize::Small))
                                    .child(
                                        Label::new(datatype.clone())
                                            .color(Color::Muted)
                                            .size(LabelSize::Small),
                                    ),
                            );
                        }
                    }
                }
            }
        }
        tree
    }

    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(source) = self.active.clone() else {
            return;
        };
        let query = self.console.editor.read(cx).text(cx);
        let prompt = window.prompt(
            gpui::PromptLevel::Warning,
            &settings::UiLanguage::label(cx, "Execute a write on {target}?")
                .replace("{target}", &source.target),
            Some(&query),
            &[
                settings::UiLanguage::label(cx, "Cancel"),
                settings::UiLanguage::label(cx, "Execute in transaction"),
            ],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if prompt.await? == 1 {
                this.update(cx, |this, cx| {
                    if this.active.as_ref() == Some(&source) && !this.locked() {
                        this.run("write", query, cx)
                    }
                })?;
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx)
    }

    fn controls(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let disabled = self.active.is_none() || self.locked();
        h_flex()
            .gap_1()
            .p_1()
            .child(
                Button::new("read", settings::UiLanguage::label(cx, "Run"))
                    .start_icon(Icon::new(IconName::PlayFilled))
                    .disabled(disabled)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.table = None;
                        this.read_query(this.console.editor.read(cx).text(cx), window, cx)
                    })),
            )
            .child(
                Button::new("write", settings::UiLanguage::label(cx, "Write…"))
                    .disabled(disabled)
                    .on_click(cx.listener(|this, _, window, cx| this.confirm(window, cx))),
            )
            .child(div().flex_1())
            .child(
                IconButton::new("editor", IconName::FileCode)
                    .tooltip(Tooltip::text(settings::UiLanguage::label(
                        cx,
                        "Load selection or active file into console",
                    )))
                    .on_click(cx.listener(|this, _, window, cx| {
                        if let Some(editor) = this
                            .workspace
                            .upgrade()
                            .and_then(|workspace| workspace.read(cx).active_item_as::<Editor>(cx))
                        {
                            let query = editor.update(cx, |editor, cx| {
                                let snapshot = editor.display_snapshot(cx);
                                let range = editor
                                    .selections
                                    .newest::<editor::MultiBufferOffset>(&snapshot)
                                    .range();
                                if range.is_empty() {
                                    editor.text(cx)
                                } else {
                                    snapshot.buffer_snapshot().text_for_range(range).collect()
                                }
                            });
                            this.console
                                .editor
                                .update(cx, |editor, cx| editor.set_text(query, window, cx));
                        }
                    })),
            )
            .child(
                IconButton::new("history", IconName::Clock)
                    .disabled(self.locked())
                    .tooltip(Tooltip::text(settings::UiLanguage::label(
                        cx,
                        "Query history",
                    )))
                    .toggle_state(self.show_history)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_history = !this.show_history;
                        cx.notify()
                    })),
            )
    }

    fn suggestions(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut row = h_flex().id("suggestions").overflow_x_scroll().px_1();
        if self.schemas.is_empty() || self.locked() {
            return row;
        }
        let editor = self.console.editor.read(cx);
        use editor::ToOffset as _;
        let snapshot = editor.buffer().read(cx).snapshot(cx);
        let selection = editor.selections.newest_anchor();
        if selection.start.to_offset(&snapshot) != selection.end.to_offset(&snapshot) {
            return row;
        }
        let end = selection.head().to_offset(&snapshot);
        let text = editor.text(cx);
        let Some(before) = text.get(..end.0) else {
            return row;
        };
        let prefix = before
            .rsplit(|c: char| !c.is_alphanumeric() && c != '_')
            .next()
            .unwrap_or_default();
        if prefix.is_empty() {
            return row;
        }
        let start = editor::MultiBufferOffset(end.0 - prefix.len());
        let prefix = prefix.to_lowercase();
        let mut names = BTreeSet::new();
        for (schema, tables) in &self.schemas {
            for (name, table) in tables {
                if name.to_lowercase().starts_with(&prefix) {
                    names.insert((
                        format!("{schema}.{name}"),
                        format!("{}.{}", quote(schema), quote(name)),
                    ));
                }
                for (column, _) in &table.columns {
                    if column.to_lowercase().starts_with(&prefix) {
                        names.insert((column.clone(), quote(column)));
                    }
                }
            }
        }
        for (index, (name, value)) in names.into_iter().take(8).enumerate() {
            row = row.child(Button::new(("suggest", index), name).on_click(cx.listener(
                move |this, _, window, cx| {
                    this.console.editor.update(cx, |editor, cx| {
                        editor.change_selections(
                            editor::SelectionEffects::no_scroll(),
                            window,
                            cx,
                            |selections| selections.select_ranges([start..end]),
                        );
                        editor.insert(&value, window, cx);
                        window.focus(&editor.focus_handle(cx), cx);
                    });
                },
            )));
        }
        row
    }

    fn read_query(&mut self, query: String, window: &mut Window, cx: &mut Context<Self>) {
        self.row_filter
            .update(cx, |editor, cx| editor.set_text("", window, cx));
        self.run("read", query, cx)
    }

    fn change_page(&mut self, change: impl FnOnce(&mut Page), cx: &mut Context<Self>) {
        if self.locked() || self.result.columns.is_empty() {
            return;
        }
        let mut page = self.page.clone();
        change(&mut page);
        page.width = self.result.columns.len();
        self.execute("read", self.result_query.clone(), Some(page), cx)
    }

    fn apply_filter(&mut self, cx: &mut Context<Self>) {
        let filter = self.row_filter.read(cx).text(cx);
        self.change_page(
            |page| {
                page.filter = filter;
                page.offset = 0;
            },
            cx,
        )
    }

    fn pager(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let offset = self.page.offset;
        let range = if self.result.rows.is_empty() {
            settings::UiLanguage::label(cx, "0 rows").to_owned()
        } else {
            format!("{}–{}", offset + 1, offset + self.result.rows.len())
        };
        h_flex()
            .p_1()
            .gap_1()
            .child(
                IconButton::new("previous-page", IconName::ChevronLeft)
                    .disabled(self.locked() || offset == 0)
                    .tooltip(Tooltip::text(settings::UiLanguage::label(
                        cx,
                        "Previous page",
                    )))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.change_page(
                            |page| page.offset = page.offset.saturating_sub(PAGE_SIZE),
                            cx,
                        )
                    })),
            )
            .child(
                h_flex()
                    .min_w(px(70.))
                    .justify_center()
                    .child(Label::new(range).size(LabelSize::Small)),
            )
            .child(
                IconButton::new("next-page", IconName::ChevronRight)
                    .disabled(self.locked() || !self.result.truncated)
                    .tooltip(Tooltip::text(settings::UiLanguage::label(cx, "Next page")))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.change_page(|page| page.offset += PAGE_SIZE, cx)
                    })),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .p_1()
                    .bg(cx.theme().colors().editor_background)
                    .capture_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, _, cx| {
                        if event.keystroke.key == "enter" {
                            cx.stop_propagation();
                            this.apply_filter(cx);
                        }
                    }))
                    .child(self.row_filter.clone()),
            )
            .child(
                IconButton::new("filter-rows", IconName::Filter)
                    .toggle_state(!self.page.filter.is_empty())
                    .disabled(self.locked())
                    .tooltip(Tooltip::text(settings::UiLanguage::label(
                        cx,
                        "Apply text filter across all columns",
                    )))
                    .on_click(cx.listener(|this, _, _, cx| this.apply_filter(cx))),
            )
            .child(
                IconButton::new("reset-page", IconName::Close)
                    .disabled(self.locked())
                    .tooltip(Tooltip::text(settings::UiLanguage::label(
                        cx,
                        "Reset filter, sort and page",
                    )))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.row_filter
                            .update(cx, |editor, cx| editor.set_text("", window, cx));
                        this.change_page(|page| *page = Page::default(), cx)
                    })),
            )
    }

    fn can_edit_row(&self, row: usize) -> bool {
        !self.result.keys.is_empty()
            && self.result.keys.iter().all(|key| {
                self.result
                    .columns
                    .iter()
                    .position(|name| name == key)
                    .is_some_and(|index| {
                        self.result
                            .rows
                            .get(row)
                            .and_then(|values| values.get(index))
                            .is_some_and(Option::is_some)
                            && !self
                                .result
                                .protected
                                .get(row)
                                .is_some_and(|fields| fields.contains(key))
                    })
            })
    }

    fn changes(&self, cx: &App) -> Result<serde_json::Value> {
        let mut changes = Vec::new();
        for draft in self.drafts.values() {
            if let Some(change) = self.row_change(draft, cx)? {
                changes.push(change)
            }
        }
        ensure!(
            !changes.is_empty(),
            settings::UiLanguage::label(cx, "No changes to apply")
        );
        Ok(serde_json::Value::Array(changes))
    }

    fn row_change(&self, draft: &Draft, cx: &App) -> Result<Option<serde_json::Value>> {
        let mut identity = BTreeMap::new();
        let mut values = BTreeMap::new();
        let mut version = None;
        let action = if let Some(row) = draft.row {
            ensure!(
                self.can_edit_row(row),
                settings::UiLanguage::label(cx, "Missing key")
            );
            version = self.result.versions.get(row);
            for (index, name) in self.result.columns.iter().enumerate() {
                if self.result.keys.contains(name) {
                    identity.insert(
                        name,
                        self.result.rows.get(row).and_then(|cells| cells.get(index)),
                    );
                }
            }
            if draft.delete { "delete" } else { "update" }
        } else {
            "insert"
        };
        for (index, editor) in &draft.cells {
            let name = self
                .result
                .columns
                .get(*index)
                .context(settings::UiLanguage::label(cx, "Missing column"))?;
            let value = editor.as_ref().map(|editor| editor.read(cx).text(cx));
            if let Some(row) = draft.row
                && self
                    .result
                    .rows
                    .get(row)
                    .and_then(|cells| cells.get(*index))
                    == Some(&value)
            {
                continue;
            }
            values.insert(name, value);
        }
        if action == "update" && values.is_empty() {
            return Ok(None);
        }
        Ok(Some(
            serde_json::json!({"action":action,"identity":identity,"version":version,"values":values}),
        ))
    }

    fn edit_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let title = self
            .table
            .as_ref()
            .map(|(schema, name)| format!("{schema}.{name}"))
            .unwrap_or_default();
        let row = h_flex().p_1().gap_1().child(
            div()
                .flex_1()
                .min_w_0()
                .child(Label::new(title).size(LabelSize::Small).truncate()),
        );
        if self.result.keys.is_empty() {
            return row.child(
                Label::new(settings::UiLanguage::label(cx, "Read only")).color(Color::Muted),
            );
        }
        if self.busy || self.pending.is_some() {
            return row;
        }
        if self.review.is_some() {
            return row
                .child(
                    Button::new("back", settings::UiLanguage::label(cx, "Back")).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.review = None;
                            this.status = DatabaseStatus::Message("Editing rows".into());
                            cx.notify()
                        }),
                    ),
                )
                .child(
                    Button::new(
                        "execute-batch",
                        settings::UiLanguage::label(cx, "Execute in transaction"),
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.run("edit", String::new(), cx))),
                );
        }
        row.when(self.drafts.is_empty(), |row| {
            row.child(
                Label::new(settings::UiLanguage::label(cx, "Click a cell to edit"))
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
        })
        .when(!self.drafts.is_empty(), |row| {
            row.child(
                Button::new(
                    "review-batch",
                    format!("Review SQL ({})", self.drafts.len()),
                )
                .on_click(cx.listener(|this, _, _, cx| this.run("preview", String::new(), cx))),
            )
            .child(
                Button::new(
                    "discard-batch",
                    settings::UiLanguage::label(cx, "Discard all"),
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.drafts.clear();
                    this.error = false;
                    this.status = DatabaseStatus::Message("Edits discarded".into());
                    cx.notify()
                })),
            )
        })
        .child(
            IconButton::new("insert-row", IconName::Plus)
                .tooltip(Tooltip::text(settings::UiLanguage::label(cx, "Add row")))
                .on_click(cx.listener(|this, _, _, cx| {
                    let number = this
                        .drafts
                        .last_key_value()
                        .map_or(0, |(index, _)| index + 1)
                        .max(this.result.rows.len());
                    this.drafts.insert(number, Draft::default());
                    this.grid_scroll.set_offset(Default::default());
                    cx.notify()
                })),
        )
    }

    fn data_row(&self, number: usize, cx: &mut Context<Self>) -> impl IntoElement {
        let row = (number < self.result.rows.len()).then_some(number);
        let draft = self.drafts.get(&number);
        let deleting = draft.is_some_and(|draft| draft.delete);
        let editable = !self.busy
            && self.pending.is_none()
            && !deleting
            && row.is_none_or(|index| self.can_edit_row(index));
        let mut line = h_flex()
            .w(px(136. * self.result.columns.len() as f32 + 26.))
            .flex_none()
            .when(number.is_multiple_of(2), |line| {
                line.bg(cx.theme().colors().element_background)
            })
            .when(deleting, |line| {
                line.bg(cx.theme().status().deleted_background)
            });
        for (index, name) in self.result.columns.iter().enumerate() {
            let id = number * self.result.columns.len() + index;
            let value = row
                .and_then(|number| self.result.rows.get(number))
                .and_then(|cells| cells.get(index))
                .and_then(Option::as_ref);
            let writable = editable
                && !self.result.generated.contains(name)
                && (row.is_none() || !self.result.keys.contains(name))
                && !row
                    .and_then(|number| self.result.protected.get(number))
                    .is_some_and(|fields| fields.contains(name));
            let field = draft.and_then(|draft| draft.cells.get(&index));
            let cell = h_flex()
                .w(px(136.))
                .flex_none()
                .px_1()
                .py_1()
                .border_r_1()
                .border_color(cx.theme().colors().border)
                .when(field.is_some(), |cell| {
                    cell.bg(cx.theme().status().modified_background)
                });
            if let Some(Some(editor)) = field
                && writable
            {
                line = line.child(
                    cell.child(div().flex_1().min_w_0().child(editor.clone()))
                        .child(
                            Button::new(("set-null", id), "∅")
                                .tooltip(Tooltip::text(settings::UiLanguage::label(
                                    cx,
                                    "Set SQL NULL",
                                )))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Some(draft) = this.drafts.get_mut(&number) {
                                        draft.cells.insert(index, None);
                                    }
                                    cx.notify()
                                })),
                        ),
                );
                continue;
            }
            let display = match field {
                Some(editor) => editor
                    .as_ref()
                    .map(|editor| editor.read(cx).text(cx))
                    .unwrap_or_else(|| "NULL".into()),
                None => value
                    .cloned()
                    .unwrap_or_else(|| if row.is_none() { "DEFAULT" } else { "NULL" }.into()),
            };
            let cell = cell.id(("cell", id)).child(
                Label::new(display)
                    .size(LabelSize::Small)
                    .color(if value.is_none() {
                        Color::Muted
                    } else {
                        Color::Default
                    })
                    .truncate(),
            );
            line = line.child(cell.when(writable, |cell| {
                cell.cursor_pointer()
                    .hover(|cell| cell.bg(cx.theme().colors().element_hover))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let editor = cx.new(|cx| Editor::single_line(window, cx));
                        let value = row
                            .and_then(|number| this.result.rows.get(number))
                            .and_then(|cells| cells.get(index))
                            .cloned()
                            .flatten()
                            .unwrap_or_default();
                        editor.update(cx, |editor, cx| editor.set_text(value, window, cx));
                        window.focus(&editor.focus_handle(cx), cx);
                        this.drafts
                            .entry(number)
                            .or_insert_with(|| Draft {
                                row,
                                ..Default::default()
                            })
                            .cells
                            .insert(index, Some(editor));
                        cx.notify()
                    }))
            }));
        }
        if self.busy || self.pending.is_some() {
            return line;
        }
        if draft.is_some() {
            line.child(
                IconButton::new(("undo-row", number), IconName::Undo)
                    .tooltip(Tooltip::text(settings::UiLanguage::label(
                        cx,
                        "Discard this row's changes",
                    )))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.drafts.remove(&number);
                        this.error = false;
                        this.status = DatabaseStatus::Message("Row edits discarded".into());
                        cx.notify()
                    })),
            )
        } else if editable {
            line.child(
                IconButton::new(("delete-row", number), IconName::Trash)
                    .tooltip(Tooltip::text(settings::UiLanguage::label(
                        cx,
                        "Mark row for deletion",
                    )))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.drafts.insert(
                            number,
                            Draft {
                                row,
                                delete: true,
                                ..Default::default()
                            },
                        );
                        cx.notify()
                    })),
            )
        } else {
            line
        }
    }

    fn grid(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let grid = v_flex().flex_1().min_h_0();
        if let Some((_, statements)) = &self.review {
            let source = self
                .active
                .as_ref()
                .map(|source| source.target.clone())
                .unwrap_or_default();
            return grid
                .id("batch-preview")
                .overflow_scroll()
                .p_2()
                .child(
                    Label::new(source)
                        .color(Color::Accent)
                        .size(LabelSize::Small),
                )
                .gap_2()
                .children(statements.iter().map(|statement| {
                    div()
                        .flex_none()
                        .child(Label::new(statement.clone()).size(LabelSize::Small))
                }));
        }
        let mut grid = grid
            .id("results")
            .overflow_scroll()
            .track_scroll(&self.grid_scroll);
        if self.show_history {
            for (index, query) in self.console.history.iter().cloned().enumerate() {
                grid = grid.child(
                    Button::new(("query", index), query.replace('\n', " ")).on_click(cx.listener(
                        move |this, _, window, cx| {
                            this.console.editor.update(cx, |editor, cx| {
                                editor.set_text(query.clone(), window, cx)
                            });
                            this.show_history = false;
                            cx.notify()
                        },
                    )),
                );
            }
            return grid;
        }
        let mut headers = h_flex()
            .w(px(136. * self.result.columns.len() as f32))
            .flex_none();
        for (index, column) in self.result.columns.iter().enumerate() {
            let arrow = if self.page.sort != Some(index) {
                ""
            } else if self.page.descending {
                "↓ "
            } else {
                "↑ "
            };
            headers = headers.child(
                div().w(px(136.)).flex_none().overflow_hidden().child(
                    Button::new(("sort-column", index), format!("{arrow}{column}"))
                        .disabled(self.locked())
                        .tooltip(Tooltip::text(settings::UiLanguage::label(
                            cx,
                            "Sort ascending, descending or restore query order",
                        )))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.change_page(
                                |page| {
                                    page.offset = 0;
                                    if page.sort != Some(index) {
                                        page.sort = Some(index);
                                        page.descending = false
                                    } else if !page.descending {
                                        page.descending = true
                                    } else {
                                        page.sort = None;
                                        page.descending = false
                                    }
                                },
                                cx,
                            )
                        })),
                ),
            );
        }
        grid = grid.child(headers);
        for (&number, _) in self.drafts.range(self.result.rows.len()..).rev() {
            grid = grid.child(self.data_row(number, cx));
        }
        for index in 0..self.result.rows.len() {
            grid = grid.child(self.data_row(index, cx));
        }
        grid
    }
}

impl Render for DatabasePanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(view) = &self.structure {
            return self.structure_view(view, cx).into_any_element();
        }
        v_flex()
            .size_full()
            .track_focus(&self.focus)
            .overflow_hidden()
            .child(self.toolbar(cx))
            .when(self.adding, |panel| panel.child(self.form(cx)))
            .when(self.active.is_some(), |panel| {
                panel.child(div().p_2().child(self.filter.clone()))
            })
            .child(self.tree(cx))
            .child(
                div()
                    .border_t_1()
                    .border_color(cx.theme().colors().border)
                    .child(self.controls(cx)),
            )
            .child(
                div()
                    .p_2()
                    .bg(cx.theme().colors().editor_background)
                    .child(self.console.editor.clone()),
            )
            .child(self.suggestions(cx))
            .child(
                h_flex()
                    .p_1()
                    .gap_1()
                    .child(
                        div().flex_1().min_w_0().child(
                            Label::new(self.status.display(cx))
                                .size(LabelSize::Small)
                                .color(if self.error {
                                    Color::Error
                                } else {
                                    Color::Muted
                                }),
                        ),
                    )
                    .when(self.pending.is_some(), |row| {
                        row.child(
                            Button::new("commit", settings::UiLanguage::label(cx, "Commit"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.run("commit", String::new(), cx)
                                })),
                        )
                        .child(
                            Button::new("rollback", settings::UiLanguage::label(cx, "Rollback"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.run("rollback", String::new(), cx)
                                })),
                        )
                    })
                    .when(!self.result.columns.is_empty(), |row| {
                        row.child(
                            IconButton::new("copy", IconName::Copy)
                                .tooltip(Tooltip::text(if self.review.is_some() {
                                    "Copy SQL and parameters"
                                } else {
                                    "Copy results as TSV"
                                }))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some((_, statements)) = &this.review {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            statements.join("\n\n"),
                                        ));
                                        return;
                                    }
                                    let mut lines = vec![this.result.columns.join("\t")];
                                    lines.extend(this.result.rows.iter().map(|row| {
                                        row.iter()
                                            .map(|value| value.as_deref().unwrap_or("NULL"))
                                            .collect::<Vec<_>>()
                                            .join("\t")
                                    }));
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        lines.join("\n"),
                                    ))
                                })),
                        )
                    }),
            )
            .when(
                self.review.is_none() && !self.show_history && !self.result.columns.is_empty(),
                |panel| panel.child(self.pager(cx)),
            )
            .when(
                !self.show_history && self.table.is_some() && !self.result.columns.is_empty(),
                |panel| panel.child(self.edit_bar(cx)),
            )
            .child(self.grid(cx))
            .into_any_element()
    }
}
