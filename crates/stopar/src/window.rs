//! State of the window, the exchange with the session, and the layout.

use crate::{
    actions::*,
    agents::AgentPane,
    dialogs::Modal,
    form::{self, How, Mode},
    list::ListView,
    lua::LuaPane,
    memory::{MemoryView, Step},
    pointers::Paths,
    script::ScriptPane,
    theme::*,
    widgets::*,
};
use futures::{FutureExt, StreamExt, channel::mpsc, channel::oneshot, future::select};
use gpui_kit::{
    component::input::{InputEvent, InputState},
    prelude::*,
    *,
};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};
use stopar_app::{
    AgentInfo, BytesView, CodeView, Command, Config, Details, EntryKind, EntryValue, Error, Group, Inspected, JobState,
    Key, LuaInfo, Origin, PathRow, PathsInfo, Reply, ResultRow, ScanInfo, Settings, SpeedInfo, Status, TableInfo,
    Undone, ValueKind, WatchInfo, Watching, Worker,
    core::{Kind, Relation, ValueType},
};

/// How often visible values are read.
const REFRESH: Duration = Duration::from_millis(200);
/// The same while something runs, so that its end shows at once.
const REFRESH_BUSY: Duration = Duration::from_millis(100);
/// The same while the user is in the game.
const REFRESH_INACTIVE: Duration = Duration::from_millis(500);
const PROCESSES: Duration = Duration::from_secs(2);
const FOCUS_LOST: Duration = Duration::from_millis(250);
const NOTICE: Duration = Duration::from_secs(6);
/// Rows read around the visible ones, so that scrolling does not show empty rows.
const AROUND: usize = 40;
/// Most results added to the table at once.
const MAX_ADDED: usize = 1000;

/// What the detail on the right shows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Subject {
    Entry(Key),
    Address(u64, ValueKind),
}

pub struct Notice {
    pub text: SharedString,
    pub error: bool,
    pub action: Option<(&'static str, Command)>,
    until: Option<Instant>,
}

/// One of the menus under a button.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuOf {
    How,
    Type,
    Relation,
    Columns,
    EntryType,
    EntryGroup,
    PathSearch,
    PathDepth,
    PathOffset,
    PathModules,
    HexColumns,
    Watches,
    LuaItems,
}

/// What fills the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    Scan,
    Memory,
    Pointers,
}

pub struct Menu {
    pub of: MenuOf,
    pub cursor: usize,
    pub focus: FocusHandle,
    before: Option<FocusHandle>,
}

pub struct Main {
    pub worker: Rc<Worker>,
    pub settings: Settings,
    settings_path: Option<PathBuf>,
    pub focus: FocusHandle,

    pub status: Option<Status>,
    pub info: Option<ScanInfo>,
    pub job: JobState,
    pub table: Option<TableInfo>,
    pub speed: SpeedInfo,
    pub lua: LuaPane,
    pub agents: AgentPane,
    pub rows: (usize, Vec<ResultRow>),
    pub values: HashMap<Key, EntryValue>,
    pub detail: Option<Inspected>,
    /// Values in snapshots for the loaded rows.
    pub snapshot_values: Vec<Vec<Option<String>>>,
    snapshot_rows: Option<(u64, usize, usize)>,
    pub processes: Option<Vec<Details>>,
    processes_asked: Option<Instant>,
    /// What is missing for the helper with a password.
    pub password_missing: Option<SharedString>,

    pub view: View,
    pub memory: MemoryView,
    pub script: ScriptPane,
    pub paths: Paths,
    /// The job that runs or ran last works on paths.
    pub paths_job: bool,
    pub mode: Mode,
    pub how: How,
    pub type_name: &'static str,
    pub pattern_name: &'static str,
    pub relation: Relation,
    pub value: Entity<InputState>,
    pub upto: Entity<InputState>,
    pub filter: Entity<InputState>,
    pub static_only: bool,
    pub watching: bool,

    pub results: ListView,
    pub entries: ListView,
    pub collapsed: HashSet<Key>,
    pub known: HashSet<Key>,
    /// Value being typed into the table.
    pub editing: Option<(Key, Entity<InputState>)>,
    pub subject: Option<Subject>,
    /// The start screen has two lists side by side.
    pub recent: ListView,
    pub games: ListView,

    pub modal: Option<Modal>,
    pub menu: Option<Menu>,
    pub notice: Option<Notice>,
    pub closing: bool,
    /// What had the focus before a dialog.
    pub before_modal: Option<FocusHandle>,
    /// Entry to select once it is in the table that was read.
    pub reveal: Option<Key>,
    /// The scan form gets the focus once the new process is shown.
    pub focus_after: bool,
    /// What has the focus without being drawn, and since when.
    focus_lost: Option<(Option<FocusHandle>, Instant)>,
    scale: f32,
    poke: mpsc::Sender<()>,
    save_settings: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

/// What the visible part of the window needs.
struct Wants {
    rows: (usize, usize),
    keys: Vec<Key>,
    detail: Option<(u64, ValueKind)>,
    paths: (usize, usize),
    code: Option<(u64, usize, usize)>,
    bytes: Option<(u64, usize)>,
}

struct Got {
    status: Option<Status>,
    info: Option<ScanInfo>,
    job: JobState,
    table: Option<TableInfo>,
    rows: (usize, Vec<ResultRow>),
    values: HashMap<Key, EntryValue>,
    detail: Option<Inspected>,
    paths: Option<PathsInfo>,
    path_rows: (usize, Vec<PathRow>),
    code: Option<CodeView>,
    bytes: Option<BytesView>,
    watches: Vec<WatchInfo>,
    speed: SpeedInfo,
    lua: LuaInfo,
    agents: AgentInfo,
}

pub fn ask(worker: &Worker, command: Command) -> impl Future<Output = Result<Reply, Error>> + use<> {
    let (sender, receiver) = oneshot::channel();
    worker.send(Origin::User, command, move |reply| drop(sender.send(reply)));
    receiver.map(|reply| reply.unwrap_or(Err(Error::Internal)))
}

async fn read(worker: &Worker, wants: Wants) -> Got {
    macro_rules! get {
        ($command:expr, $pattern:pat => $value:expr, $otherwise:expr) => {
            match ask(worker, $command).await {
                Ok($pattern) => $value,
                _ => $otherwise,
            }
        };
    }
    let status = get!(Command::Status, Reply::Status(s) => s, None);
    let (offset, limit) = wants.rows;
    let rows = if limit > 0 && status.is_some() {
        get!(Command::Results { offset: offset as u64, limit }, Reply::Results(rows) => rows, Vec::new())
    } else {
        Vec::new()
    };
    let values = if wants.keys.is_empty() {
        Vec::new()
    } else {
        get!(Command::EntryValues { keys: wants.keys }, Reply::Values(values) => values, Vec::new())
    };
    let detail = match wants.detail {
        Some((addr, kind)) => get!(Command::Inspect { addr, kind }, Reply::Inspected(d) => Some(d), None),
        None => None,
    };
    let (first, limit) = wants.paths;
    let path_rows = if limit > 0 {
        let command = Command::Paths { offset: first as u64, limit };
        get!(command, Reply::PathRows(rows) => rows, Vec::new())
    } else {
        Vec::new()
    };
    let code = match wants.code {
        Some((addr, before, after)) => {
            get!(Command::Disassemble { addr, before, after }, Reply::Code(view) => Some(view), None)
        }
        None => None,
    };
    let bytes = match wants.bytes {
        Some((addr, len)) => get!(Command::ViewMemory { addr, len }, Reply::Memory(view) => Some(view), None),
        None => None,
    };
    Got {
        code,
        bytes,
        speed: get!(Command::SpeedInfo, Reply::Speed(speed) => speed, SpeedInfo::off()),
        lua: get!(Command::LuaInfo, Reply::Lua(lua) => lua, LuaInfo::default()),
        agents: get!(Command::AgentInfo, Reply::Agents(agents) => agents, AgentInfo::default()),
        watches: get!(Command::Watches, Reply::Watches(all) => all, Vec::new()),
        // The state comes last, so that rows never belong to a newer version than it says.
        table: get!(Command::TableInfo, Reply::Table(t) => Some(t), None),
        job: get!(Command::JobStatus, Reply::Job(j) => j, JobState::Idle),
        info: get!(Command::ScanInfo, Reply::Scan(i) => Some(i), None),
        paths: get!(Command::PathsInfo, Reply::Paths(p) => p.map(|p| *p), None),
        path_rows: (first, path_rows),
        rows: (offset, rows),
        values: values.into_iter().map(|v| (v.key, v)).collect(),
        status,
        detail,
    }
}

impl Main {
    pub fn new(
        settings: Settings,
        settings_path: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut lua = LuaPane::default();
        let wayland = cx.compositor_name().eq_ignore_ascii_case("wayland");
        let config = Config {
            keyboard: lua.keyboard(wayland),
            helper: beside("stopar-helper", Config::default().helper),
            lua: beside("stopar-lua", Config::default().lua),
            disk_limit: settings.disk_limit_gb << 30,
            freeze_interval: Duration::from_millis(settings.freeze_interval_ms),
            ..Config::default()
        };
        let mut input = |placeholder: &'static str| cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let (value, upto) = (input("Value, or 0x1F4"), input("and"));
        let filter = input("Filter by address, value or module");
        let subscriptions = vec![
            cx.observe_window_activation(window, |this, window, cx| {
                this.tell_if_free(window);
                // The time to read a question counts only while the window is active, and from its start.
                this.lua.look_again();
                this.agents.look_again();
                cx.notify();
            }),
            cx.subscribe_in(&filter, window, |this, _, event, _, cx| {
                if matches!(event, InputEvent::Change) {
                    this.apply_filter(cx);
                }
            }),
            cx.observe_window_bounds(window, |this, window, cx| {
                this.settings.window.maximized = window.is_maximized();
                if !window.is_maximized() {
                    // With the shadow, because that is also the size a window is opened with.
                    let size = window.viewport_size();
                    this.settings.window.width = size.width.into();
                    this.settings.window.height = size.height.into();
                }
                this.settings_changed(cx);
            }),
        ];
        let weak = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            weak.update(cx, |this, cx| this.may_close(window, cx)).unwrap_or(true)
        });
        let (poke, poked) = mpsc::channel(1);
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let type_name = form::NUMBERS.into_iter().find(|n| *n == settings.scan.value_type).unwrap_or("4 Bytes");
        let mut this = Self {
            worker: Rc::new(Worker::start(config)),
            settings,
            settings_path,
            focus,
            status: None,
            info: None,
            job: JobState::Idle,
            table: None,
            speed: SpeedInfo::off(),
            lua,
            agents: AgentPane::default(),
            rows: (0, Vec::new()),
            values: HashMap::new(),
            detail: None,
            snapshot_values: Vec::new(),
            snapshot_rows: None,
            processes: None,
            processes_asked: None,
            password_missing: stopar_app::password_available().err().map(|e| e.to_string().into()),
            view: View::Scan,
            memory: MemoryView::new(window, cx),
            script: ScriptPane::new(window, cx),
            paths: Paths::new(window, cx),
            paths_job: false,
            mode: Mode::Value,
            how: How::Exact,
            type_name,
            pattern_name: form::PATTERNS[0],
            relation: Relation::Different,
            value,
            upto,
            filter,
            static_only: false,
            watching: false,
            results: ListView::new(ROW, cx),
            entries: ListView::new(ROW, cx),
            collapsed: HashSet::new(),
            known: HashSet::new(),
            editing: None,
            subject: None,
            recent: ListView::new(52., cx),
            games: ListView::new(52., cx),
            modal: None,
            menu: None,
            notice: None,
            closing: false,
            before_modal: None,
            reveal: None,
            focus_after: false,
            focus_lost: None,
            scale: 0.,
            poke,
            save_settings: None,
            _subscriptions: subscriptions,
        };
        this.recent.set_count(this.settings.recent.len());
        this.games.focus.focus(window, cx);
        this.keep_reading(poked, window, cx);
        this
    }

    /// Reads what is visible again and again, one round at a time, and at once after a change.
    fn keep_reading(&self, mut poked: mpsc::Receiver<()>, window: &mut Window, cx: &mut Context<Self>) {
        let worker = self.worker.clone();
        cx.spawn_in(window, async move |this, cx| {
            while let Ok(wants) = this.update_in(cx, |this, window, cx| {
                this.ask_processes(window, cx);
                this.ask_again(window, cx);
                this.wants()
            }) {
                let got = read(&worker, wants).await;
                let accepted = this.update_in(cx, |this, window, cx| {
                    this.accept(got, window, cx);
                    match window.is_window_active() {
                        _ if this.busy() || this.agents.info.guided.is_some() => REFRESH_BUSY,
                        true => REFRESH,
                        false => REFRESH_INACTIVE,
                    }
                });
                let Ok(pause) = accepted else { break };
                select(poked.next(), Box::pin(cx.background_executor().timer(pause))).await;
            }
        })
        .detach();
    }

    /// Reads visible values now.
    pub fn refresh(&mut self) {
        // When it is full, a round is already waiting.
        let _ = self.poke.try_send(());
    }

    fn wants(&self) -> Wants {
        let visible = self.results.visible();
        let start = visible.start.saturating_sub(AROUND);
        let end = (visible.end + AROUND).min(self.results.count);
        let entries = self.visible_entries();
        let shown = self.entries.visible();
        let from = shown.start.saturating_sub(AROUND).min(entries.len());
        let mut keys: Vec<Key> =
            entries[from..(shown.end + AROUND).min(entries.len())].iter().map(|(_, e)| e.key).collect();
        if let Some(Subject::Entry(key)) = self.subject
            && !keys.contains(&key)
        {
            keys.push(key);
        }
        // Only what the view shows has to be read.
        if self.view == View::Pointers {
            let rows = if self.path_candidates() { (start, end - start) } else { (0, 0) };
            let paths = self.paths.wants(AROUND);
            return Wants { rows, keys: Vec::new(), detail: None, paths, code: None, bytes: None };
        }
        if self.view == View::Memory {
            let (code, bytes) = (self.memory.code.wants(), self.memory.hex.wants());
            keys.extend(self.script.key.filter(|key| !keys.contains(key)));
            // The entries give names to addresses.
            return Wants { rows: (0, 0), keys, detail: None, paths: (0, 0), code, bytes };
        }
        let detail = self.subject_address();
        Wants { rows: (start, end - start), keys, detail, paths: (0, 0), code: None, bytes: None }
    }

    fn accept(&mut self, got: Got, window: &mut Window, cx: &mut Context<Self>) {
        let mut changed = self.info != got.info
            || self.status != got.status
            || self.rows != got.rows
            || self.values != got.values
            || self.detail != got.detail
            || self.paths.info != got.paths
            || self.paths.rows != got.path_rows;
        let running = matches!(self.job, JobState::Running { .. });
        changed |= running || matches!(got.job, JobState::Running { .. });
        if self.status.as_ref().is_some_and(|s| s.running) && got.status.as_ref().is_some_and(|s| !s.running) {
            // The guide for pointers says it itself.
            if self.view == View::Scan {
                self.say("The game has ended. Frozen values are released.", cx);
            }
        }
        let version = |t: &Option<TableInfo>| t.as_ref().map(|t| (t.version, t.modified, t.path.clone()));
        let table_changed = version(&self.table) != version(&got.table);
        let first_results = self.info.as_ref().is_none_or(|i| i.steps.is_empty());
        self.status = got.status;
        self.rows = got.rows;
        self.values = got.values;
        self.detail = got.detail;
        self.table = got.table;
        if self.info.as_ref().map(|i| i.version) != got.info.as_ref().map(|i| i.version) {
            self.snapshot_rows = None;
        }
        self.info = got.info;
        self.job = got.job;
        self.accept_paths(got.paths, got.path_rows);
        changed |= self.accept_speed(got.speed, cx);
        changed |= self.accept_lua(got.lua, window, cx);
        changed |= self.accept_agents(got.agents, window, cx);
        changed |= self.accept_memory(got.code, got.bytes, got.watches, window, cx);
        if table_changed {
            self.table_changed();
            changed = true;
        }
        self.follow_script(window, cx);
        self.reveal_now();
        if self.focus_after && self.status.as_ref().is_some_and(|s| s.running) {
            self.focus_after = false;
            if self.modal.is_none() {
                self.focus_form(window, cx);
            }
        }
        let count = self.info.as_ref().map_or(0, shown_results);
        if count != self.results.count {
            self.results.set_count(count);
            self.refresh();
            changed = true;
        }
        if running && !matches!(self.job, JobState::Running { .. }) {
            self.job_ended(first_results, window, cx);
        }
        if self.notice.as_ref().is_some_and(|n| n.until.is_some_and(|t| t < Instant::now())) {
            self.notice = None;
            changed = true;
        }
        self.settle_path_focus(window, cx);
        changed |= self.follow_suggestion();
        self.ask_snapshot_values(cx);
        self.keep_focus(window, cx);
        // Wayland tells it only after the window is open, and it changes between monitors.
        if self.scale != window.scale_factor() {
            self.scale = window.scale_factor();
            eprintln!("stopar: scale {}", self.scale);
        }
        if changed {
            cx.notify();
        }
    }

    fn accept_memory(
        &mut self,
        code: Option<CodeView>,
        bytes: Option<BytesView>,
        watches: Vec<WatchInfo>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let (hits, first) = self.memory.hits.accept(watches);
        let code = self.memory.code.accept(code);
        let bytes = self.memory.hex.accept(bytes);
        if let Some(addr) = first.filter(|_| self.view == View::Memory) {
            self.show_code(addr, window, cx);
        }
        self.show_addresses(window, cx);
        self.view == View::Memory && (hits || code || bytes)
    }

    /// When the focused element disappears, shortcuts would stop working.
    fn keep_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.focus.contains_focused(window, cx) {
            self.focus_lost = None;
            return;
        }
        // What was focused a moment ago may not be drawn yet.
        let focused = window.focused(cx);
        match &self.focus_lost {
            Some((lost, since)) if *lost == focused && since.elapsed() > FOCUS_LOST => {}
            Some((lost, _)) if *lost == focused => return,
            _ => {
                self.focus_lost = Some((focused, Instant::now()));
                return;
            }
        }
        match &self.modal {
            Some(modal) => modal.focus().clone().focus(window, cx),
            None => self.focus.focus(window, cx),
        }
    }

    fn job_ended(&mut self, first_results: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.watching = false;
        let first = self.first();
        if !How::all(first, self.mode).contains(&self.how) {
            self.how = How::Exact;
        }
        self.paths.focus_next = self.view == View::Pointers;
        match &self.job {
            JobState::Failed(e) => {
                let text = sentence(&e.to_string());
                self.warn(text, cx);
            }
            JobState::Finished(_) => {
                if first_results {
                    self.results.reset();
                }
                self.refresh();
                // Ready for the next value.
                let value = self.value.read(cx).focus_handle(cx);
                if value.is_focused(window) {
                    window.dispatch_action(Box::new(component::input::SelectAll), cx);
                }
            }
            _ => {}
        }
    }

    fn ask_snapshot_values(&mut self, cx: &mut Context<Self>) {
        let Some(info) = self.info.as_ref().filter(|i| i.comparison && !i.snapshots.is_empty()) else {
            self.snapshot_values.clear();
            self.snapshot_rows = None;
            return;
        };
        let wanted = Some((info.version, self.rows.0, self.rows.1.len()));
        if self.snapshot_rows == wanted {
            return;
        }
        self.snapshot_rows = wanted;
        let addresses = self.rows.1.iter().map(|r| (r.addr, r.kind.unwrap_or(Kind::Byte))).collect();
        let reply = ask(&self.worker, Command::SnapshotValues { addresses });
        cx.spawn(async move |this, cx| {
            if let Ok(Reply::SnapshotValues(values)) = reply.await {
                let _ = this.update(cx, |this, cx| {
                    if this.snapshot_rows == wanted {
                        this.snapshot_values = values;
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    /// The list of processes is only needed where it is visible.
    fn ask_processes(&mut self, window: &Window, cx: &mut Context<Self>) {
        let visible = self.at_start() || matches!(self.modal, Some(Modal::Picker(_))) || self.lua_wants_a_game();
        if !visible || self.processes_asked.is_some_and(|at| at.elapsed() < PROCESSES) {
            return;
        }
        self.processes_asked = Some(Instant::now());
        let reply = ask(&self.worker, Command::DescribeProcesses);
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Reply::Descriptions(mut all)) = reply.await {
                all.retain(|d| d.pid != std::process::id() as i32);
                all.sort_by_key(|d| (!d.is_game, std::cmp::Reverse(d.memory)));
                let _ = this.update_in(cx, |this, window, cx| {
                    let none = this.games.count == 0;
                    this.processes = Some(all);
                    this.processes_changed(cx);
                    if none && this.games.count > 0 && this.at_start() && this.focus.is_focused(window) {
                        this.games.focus.focus(window, cx);
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub fn ask_processes_now(&mut self) {
        self.processes_asked = None;
        self.refresh();
    }

    /// Runs a command and passes its result on.
    pub fn attempt(
        &mut self,
        command: Command,
        window: &Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, Result<Reply, Error>, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let reply = ask(&self.worker, command);
        cx.spawn_in(window, async move |this, cx| {
            let reply = reply.await;
            let _ = this.update_in(cx, |this, window, cx| {
                then(this, reply, window, cx);
                this.refresh();
                cx.notify();
            });
        })
        .detach();
    }

    /// Runs a command, shows an error if it fails, and goes on if it does not.
    pub fn run(
        &mut self,
        command: Command,
        window: &Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, Reply, &mut Window, &mut Context<Self>) + 'static,
    ) {
        self.attempt(command, window, cx, |this, reply, window, cx| match reply {
            Ok(reply) => then(this, reply, window, cx),
            Err(e) => this.fail(&e, cx),
        });
    }

    pub fn say(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        let until = Some(Instant::now() + NOTICE);
        self.notice = Some(Notice { text: text.into(), error: false, action: None, until });
        cx.notify();
    }

    pub fn warn(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.notice = Some(Notice { text: text.into(), error: true, action: None, until: None });
        cx.notify();
    }

    pub fn fail(&mut self, e: &Error, cx: &mut Context<Self>) {
        self.warn(sentence(&e.to_string()), cx);
        if let (Error::Changed { .. }, Some(notice)) = (e, &mut self.notice) {
            notice.text = "The game has changed this value since. Write the old one anyway?".into();
            notice.action = Some(("Undo anyway", Command::UndoAnyway));
        }
    }

    pub fn settings_changed(&mut self, cx: &mut Context<Self>) {
        // Moving the window changes them many times a second.
        self.save_settings = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(500)).await;
            let _ = this.update(cx, |this, cx| this.write_settings(cx));
        }));
    }

    fn write_settings(&mut self, cx: &mut Context<Self>) {
        self.save_settings = None;
        let Some(path) = &self.settings_path else { return };
        if let Err(e) = self.settings.save(path) {
            self.settings_path = None;
            self.warn(format!("Settings cannot be saved: {e}"), cx);
        }
    }

    pub fn first(&self) -> bool {
        self.info.as_ref().is_none_or(|i| i.steps.is_empty())
    }

    pub fn busy(&self) -> bool {
        matches!(self.job, JobState::Running { .. })
    }

    /// Without a process and a table, there is nothing else to show.
    pub fn at_start(&self) -> bool {
        self.status.is_none() && self.table.as_ref().is_none_or(|t| t.path.is_none() && t.entries.is_empty())
    }

    /// Controls behind a dialog cannot be reached with Tab.
    pub fn tab(&self) -> bool {
        self.modal.is_none()
    }

    fn may_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        // What was typed in the last moment is not in the table that was read.
        let typed = self.script_is_typed(cx);
        self.save_script_text(window, cx);
        if self.closing || !typed && !self.table.as_ref().is_some_and(|t| t.modified) {
            self.write_settings(cx);
            return true;
        }
        self.ask_about_changes(crate::dialogs::After::Quit, window, cx);
        false
    }

    pub fn quit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.may_close(window, cx) {
            window.remove_window();
        }
    }

    pub fn apply_filter(&mut self, cx: &mut Context<Self>) {
        let text = self.filter.read(cx).value().to_string();
        self.results.reset();
        drop(ask(&self.worker, Command::FilterResults { text, static_only: self.static_only }));
        self.refresh();
        cx.notify();
    }

    pub fn subject_address(&self) -> Option<(u64, ValueKind)> {
        match self.subject? {
            Subject::Address(addr, kind) => Some((addr, kind)),
            Subject::Entry(key) => {
                let table = self.table.as_ref()?;
                let entry = table.entries.iter().find(|e| e.key == key)?;
                let EntryKind::Value(kind) = entry.kind else { return None };
                Some((self.values.get(&key)?.address?, kind))
            }
        }
    }

    /// Adds selected results to the table, into the group that is selected there.
    pub fn add_results(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let selected = self.results.selected();
        if selected.is_empty() {
            return;
        }
        let limit = selected.len().min(MAX_ADDED);
        let command = Command::Results { offset: selected.start as u64, limit };
        let kind = result_kind(self.info.as_ref().and_then(|i| i.value_type));
        self.run(command, window, cx, move |this, reply, window, cx| {
            let Reply::Results(rows) = reply else { return };
            let addresses = rows.iter().map(|r| (r.addr, kind(r))).collect();
            this.add_addresses(addresses, window, cx);
            if selected.len() > MAX_ADDED {
                this.say(format!("Only the first {MAX_ADDED} addresses were added."), cx);
            }
        });
    }

    pub fn add_addresses(&mut self, addresses: Vec<(u64, ValueKind)>, window: &mut Window, cx: &mut Context<Self>) {
        let parent = self.current_group();
        self.run(Command::AddAddresses { parent, addresses }, window, cx, |this, reply, _, cx| {
            if let Reply::Added(keys) = reply {
                this.reveal_entry(keys.first().copied());
                this.say(
                    match keys.len() {
                        1 => "Added to the table. Alt 3 goes there.".to_owned(),
                        n => format!("{n} addresses added to the table. Alt 3 goes there."),
                    },
                    cx,
                );
            }
        });
    }

    fn undo_last(&mut self, _: &UndoLast, window: &mut Window, cx: &mut Context<Self>) {
        self.run(Command::UndoLast, window, cx, |this, reply, _, cx| match reply {
            Reply::Undone(Undone::Freeze { .. }) => {
                this.say("What the agent did with the frozen value is taken back.", cx)
            }
            Reply::Undone(Undone::Nothing { .. }) => {
                this.say("Nothing was taken back. The value is no longer kept as the agent left it.", cx)
            }
            Reply::Undone(Undone::NotWritten { frozen: true, .. }) => this.warn(
                "The value from before is frozen again, but it cannot be written to the game now. The table says why.",
                cx,
            ),
            Reply::Undone(Undone::NotWritten { frozen: false, .. }) => this.warn(
                "The value is no longer frozen, but the one from before is not back, because the entry leads elsewhere \
                 now or nothing can be written there.",
                cx,
            ),
            Reply::Undone(Undone::Write { addr }) => this.say(format!("The value at {addr:X} is back."), cx),
            _ => this.say("The last change of the table is undone.", cx),
        });
    }

    fn show_snapshots(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.mode = Mode::Snapshots;
        // The text fields go away.
        if [&self.value, &self.upto].iter().any(|input| input.read(cx).focus_handle(cx).is_focused(window)) {
            self.focus.focus(window, cx);
        }
    }

    pub fn snapshot(&mut self, group: Group, window: &mut Window, cx: &mut Context<Self>) {
        if self.status.is_none() || self.busy() {
            return;
        }
        self.show_snapshots(window, cx);
        let selection = form::selection(&self.settings);
        self.run(Command::TakeSnapshot { group, selection }, window, cx, |_, _, _, _| {});
    }

    /// Keys meant for a list go to the one that has the focus, or to that of an open dialog.
    pub fn active_list(&mut self, window: &Window) -> Option<&mut ListView> {
        match &mut self.modal {
            Some(Modal::Picker(picker)) => return Some(&mut picker.list),
            Some(Modal::Palette(palette)) => return Some(&mut palette.list),
            Some(_) => return None,
            None => {}
        }
        [
            &mut self.results,
            &mut self.entries,
            &mut self.recent,
            &mut self.games,
            &mut self.paths.list,
            &mut self.memory.hits.list,
        ]
        .into_iter()
        .find(|list| list.focus.is_focused(window))
    }

    fn move_cursor(&mut self, window: &mut Window, cx: &mut Context<Self>, step: impl FnOnce(&mut ListView)) {
        if let Some(list) = self.active_list(window) {
            step(list);
            self.cursor_moved(window);
            self.picker_moved(cx);
            self.refresh();
            cx.notify();
        }
    }

    /// The detail follows the cursor.
    pub fn cursor_moved(&mut self, window: &Window) {
        if self.modal.is_none() && self.view == View::Memory {
            self.memory.hits.moved();
        }
        if self.path_candidates() && self.results.focus.is_focused(window) {
            self.paths.pick.by_user();
        }
        if self.modal.is_some() || self.view != View::Scan {
            return;
        }
        if self.results.focus.is_focused(window) {
            self.subject = self.row_at(self.results.cursor).map(|row| {
                let kind = result_kind(self.info.as_ref().and_then(|i| i.value_type))(row);
                Subject::Address(row.addr, kind)
            });
        } else if self.entries.focus.is_focused(window) {
            self.subject = self.current_entry().map(|e| Subject::Entry(e.key));
        }
    }

    pub fn row_at(&self, index: usize) -> Option<&ResultRow> {
        self.rows.1.get(index.checked_sub(self.rows.0)?)
    }

    fn next(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let step = |window: &mut Window, cx: &mut Context<Self>| {
            if forward { window.focus_next(cx) } else { window.focus_prev(cx) }
        };
        step(window, cx);
        let Some(modal) = self.modal.as_ref().map(|m| m.focus().clone()) else { return };
        // Text fields of the window behind stay in the order, so they are skipped here.
        for _ in 0..200 {
            if modal.contains_focused(window, cx) {
                return;
            }
            step(window, cx);
        }
        modal.focus(window, cx);
    }

    fn cancel(&mut self, _: &Cancel, window: &mut Window, cx: &mut Context<Self>) {
        if self.menu.is_some() {
            self.close_menu(window, cx);
        } else if matches!(self.modal, Some(Modal::Change(_))) {
            self.answer_change(false, window, cx);
        } else if self.stop_choosing_key(cx) {
        } else if self.modal.is_some() {
            self.close_modal(window, cx);
        } else if self.editing.take().is_some() {
            self.entries.focus.focus(window, cx);
        } else if self.busy() {
            self.run(Command::CancelJob, window, cx, |_, _, _, _| {});
        } else if self.notice.take().is_none() {
            if self.filter.read(cx).focus_handle(cx).is_focused(window) && !self.filter.read(cx).value().is_empty() {
                self.filter.update(cx, |input, cx| input.set_value("", window, cx));
                self.apply_filter(cx);
            } else if !self.cancel_in_paths(window, cx) {
                self.focus_form(window, cx);
            }
        }
        cx.notify();
    }

    /// The part of the view where the user says what to do next.
    pub fn focus_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.view {
            View::Scan => self.focus_scan(window, cx),
            View::Memory => self.focus_memory(window, cx),
            View::Pointers => self.focus_paths(window, cx),
        }
    }

    pub fn show_scan(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.view = View::Scan;
        self.focus_scan(window, cx);
        self.refresh();
        cx.notify();
    }

    pub fn focus_scan(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.at_start() {
            self.games.focus.focus(window, cx);
        } else if self.mode == Mode::Snapshots || self.how.values() == 0 {
            // Enter then starts the scan.
            self.focus.focus(window, cx);
        } else {
            self.value.update(cx, |input, cx| input.focus(window, cx));
        }
    }

    pub fn toggle_menu(&mut self, of: MenuOf, window: &mut Window, cx: &mut Context<Self>) {
        if self.menu.as_ref().is_some_and(|m| m.of == of) {
            self.close_menu(window, cx);
            return;
        }
        let before = window.focused(cx);
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        self.menu = Some(Menu { of, cursor: self.menu_current(of), focus, before });
        cx.notify();
    }

    pub fn close_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(before) = self.menu.take().and_then(|m| m.before) {
            before.focus(window, cx);
        }
        cx.notify();
    }

    fn confirm(&mut self, _: &Confirm, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal.is_some() {
            self.confirm_modal(window, cx);
        } else if self.editing.is_some() {
            self.finish_editing(window, cx);
        } else if self.view == View::Pointers && !self.at_start() {
            self.confirm_paths(window, cx);
        } else if self.view == View::Memory && !self.at_start() {
            self.confirm_memory(window, cx);
        } else if self.results.focus.is_focused(window) {
            self.add_results(window, cx);
        } else if self.entries.focus.is_focused(window) {
            self.activate_entry(window, cx);
        } else if self.recent.focus.is_focused(window) {
            self.open_recent(self.recent.cursor, window, cx);
        } else if self.games.focus.is_focused(window) {
            self.attach_to_game(self.games.cursor, window, cx);
        } else {
            self.start_scan(window, cx);
        }
    }

    pub fn open_table(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let path = std::path::absolute(&path).unwrap_or(path);
        self.run(Command::OpenTable { path: path.clone() }, window, cx, move |this, reply, window, cx| {
            let Reply::Table(info) = reply else { return };
            this.collapsed.clear();
            this.known.clear();
            this.entries.reset();
            this.subject = None;
            this.remember(&path, info.entries.len(), cx);
            this.say(opened(&info), cx);
            // Shown at once, so that the list is there to get the focus.
            let has_lua = info.has_lua;
            this.table = Some(info);
            this.table_changed();
            this.entries.focus.focus(window, cx);
            if has_lua {
                this.ask_lua(None, window, cx);
            }
        });
    }

    pub fn remember(&mut self, path: &Path, entries: usize, cx: &mut Context<Self>) {
        self.settings.add_recent(path, entries);
        self.recent.set_count(self.settings.recent.len());
        self.settings_changed(cx);
    }

    fn body(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if self.at_start() {
            return self.start_screen(window, cx).into_any_element();
        }
        let size = window.viewport_size() - window_shadow(window);
        let narrow = size.width < NARROW;
        if self.view == View::Pointers {
            return self.pointers_view(narrow, window, cx).into_any_element();
        }
        if self.view == View::Memory {
            return self.memory_view(narrow, window, cx).into_any_element();
        }
        let low = size.height < LOW;
        // Proportions of the grid in the design.
        let top = match (narrow, low, self.mode) {
            (_, true, Mode::Snapshots) => 1.9,
            (true, ..) => 1.25,
            _ => 1.32,
        };
        let part =
            |grow: f32| div().flex().flex_grow(grow).flex_shrink_1().flex_basis(px(0.)).min_w_0().min_h_0().gap(px(6.));
        let left = column()
            .flex_1()
            .min_w_0()
            .gap(px(6.))
            .child(
                part(top)
                    .child(self.scan_panel(low, window, cx).w(px(if narrow { 272. } else { 300. })).flex_shrink_0())
                    .child(self.results_panel(narrow, window, cx).flex_1()),
            )
            .child(part(1.).child(self.table_panel(narrow, window, cx).flex_1()));
        div()
            .flex()
            .flex_1()
            .min_h_0()
            .gap(px(6.))
            .px(px(6.))
            .child(left)
            .when(!narrow, |this| this.child(self.detail_panel(cx).w(px(312.)).flex_shrink_0()))
            .into_any_element()
    }
}

/// Another program of Stopar: the one built together with this one, or the installed one.
fn beside(name: &str, installed: PathBuf) -> PathBuf {
    let own = std::env::current_exe().ok().map(|path| path.with_file_name(name));
    own.filter(|path| path.is_file()).unwrap_or(installed)
}

/// Space around the frame that some desktops use for a shadow.
fn window_shadow(window: &Window) -> Size<Pixels> {
    let edges = component::window_paddings(window);
    size(edges.left + edges.right, edges.top + edges.bottom)
}

fn opened(info: &TableInfo) -> String {
    let all = info.entries.iter().filter(|e| e.kind != EntryKind::Group).count();
    let entries = |n: usize| if n == 1 { "1 entry".to_owned() } else { format!("{n} entries") };
    match info.unsupported {
        0 => format!("{} opened.", entries(all)),
        n => format!("{} of {} can be used, the others are kept as they are.", all - n, entries(all)),
    }
}

/// Rows of results after hiding and filtering.
fn shown_results(info: &ScanInfo) -> usize {
    let hidden = if info.hide_self_changing { info.self_changing } else { 0 };
    info.filter.map_or(info.results - hidden, |f| f.found) as usize
}

/// Type for the table from a row of results.
pub fn result_kind(value_type: Option<ValueType>) -> impl Fn(&ResultRow) -> ValueKind {
    use stopar_app::core::{Encoding, Value};
    move |row| match (row.kind, &row.value, value_type) {
        (Some(kind), ..) => ValueKind::Number(kind),
        (None, Value::Text(text), Some(ValueType::Text { encoding: Encoding::Utf16, .. })) => {
            ValueKind::Text { len: text.encode_utf16().count().max(1), wide: true }
        }
        (None, Value::Text(text), _) => ValueKind::Text { len: text.len().max(1), wide: false },
        (None, Value::Bytes(bytes), _) => ValueKind::Bytes(bytes.len().max(1)),
        _ => ValueKind::Number(Kind::Bytes4),
    }
}

/// Starts with a capital letter and ends with a full stop.
pub fn sentence(text: &str) -> String {
    let mut chars = text.chars();
    let mut out: String = chars.next().map(|c| c.to_uppercase().chain(chars).collect()).unwrap_or_default();
    if !out.ends_with(['.', '?', '!']) {
        out.push('.');
    }
    out
}

impl Render for Main {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.tell_if_free(window);
        let title = self.title_bar(window, cx);
        let body = self.body(window, cx);
        let status = self.status_bar(window, cx);
        let modal = self.modal_layer(window, cx);
        let script = self.lua_message(window, cx);
        column()
            .key_context("Stopar")
            .track_focus(&self.focus)
            .relative()
            .size_full()
            .bg(rgb(BACKGROUND))
            .text_color(rgb(TEXT))
            .font_family(SANS)
            .text_size(px(13.))
            .line_height(px(18.))
            // Not a shortcut, because it would take Enter from focused buttons.
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.lua_key(&event.keystroke, window);
                this.scroll_change(&event.keystroke.key, cx);
                this.agent_key(&event.keystroke, cx);
                if event.keystroke.key == "enter" && this.focus.is_focused(window) {
                    this.confirm(&Confirm, window, cx);
                }
            }))
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::undo_last))
            .on_action(cx.listener(|this, _: &Next, window, cx| this.next(true, window, cx)))
            .on_action(cx.listener(|this, _: &Previous, window, cx| this.next(false, window, cx)))
            .on_action(cx.listener(|this, _: &Up, window, cx| {
                if !this.move_in_memory(Step::Rows(-1), false, window, cx) {
                    this.move_cursor(window, cx, |l| l.step(-1, false));
                }
            }))
            .on_action(cx.listener(|this, _: &Down, window, cx| {
                if !this.move_in_memory(Step::Rows(1), false, window, cx) {
                    this.move_cursor(window, cx, |l| l.step(1, false));
                }
            }))
            .on_action(cx.listener(|this, _: &ExtendUp, window, cx| {
                if !this.move_in_memory(Step::Rows(-1), true, window, cx) {
                    this.move_cursor(window, cx, |l| l.step(-1, true));
                }
            }))
            .on_action(cx.listener(|this, _: &ExtendDown, window, cx| {
                if !this.move_in_memory(Step::Rows(1), true, window, cx) {
                    this.move_cursor(window, cx, |l| l.step(1, true));
                }
            }))
            .on_action(cx.listener(|this, _: &PageUp, window, cx| {
                if !this.move_in_memory(Step::Pages(-1), false, window, cx) {
                    this.move_cursor(window, cx, |l| l.step(-l.page_rows(), false));
                }
            }))
            .on_action(cx.listener(|this, _: &PageDown, window, cx| {
                if !this.move_in_memory(Step::Pages(1), false, window, cx) {
                    this.move_cursor(window, cx, |l| l.step(l.page_rows(), false));
                }
            }))
            .on_action(cx.listener(|this, _: &First, window, cx| this.move_cursor(window, cx, |l| l.select(0, false))))
            .on_action(cx.listener(|this, _: &Last, window, cx| {
                this.move_cursor(window, cx, |l| l.select(usize::MAX, false));
            }))
            .on_action(cx.listener(|this, _: &Palette, window, cx| this.open_palette(window, cx)))
            .on_action(cx.listener(|this, _: &Processes, window, cx| this.open_picker(window, cx)))
            .on_action(cx.listener(|this, _: &OpenTable, window, cx| this.choose_table(window, cx)))
            .on_action(cx.listener(|this, _: &SaveTable, window, cx| this.save_table(false, window, cx)))
            .on_action(cx.listener(|this, _: &SaveTableAs, window, cx| this.save_table(true, window, cx)))
            .on_action(cx.listener(|this, _: &NewScan, window, cx| this.new_scan(window, cx)))
            .on_action(cx.listener(|this, _: &UndoScan, window, cx| this.undo_scan(window, cx)))
            .on_action(cx.listener(|this, _: &SnapshotBefore, window, cx| this.snapshot(Group::Before, window, cx)))
            .on_action(cx.listener(|this, _: &SnapshotAfter, window, cx| this.snapshot(Group::After, window, cx)))
            .on_action(cx.listener(|this, _: &Quit, window, cx| this.quit(window, cx)))
            .on_action(cx.listener(|this, _: &AddEntry, window, cx| {
                if this.view == View::Pointers && this.tab() {
                    this.add_path(window, cx);
                } else {
                    this.add_entry(window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &FindPaths, window, cx| this.find_paths(window, cx)))
            .on_action(cx.listener(|this, _: &FocusPointers, window, cx| {
                if this.tab() && !this.at_start() {
                    this.show_pointers(window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &FocusMemory, window, cx| {
                if this.tab() {
                    this.show_memory(window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ShowMemory, window, cx| this.show_subject(window, cx)))
            .on_action(cx.listener(|this, _: &Back, _, cx| this.go_back(true, cx)))
            .on_action(cx.listener(|this, _: &Forward, _, cx| this.go_back(false, cx)))
            .on_action(cx.listener(|this, _: &GoTo, window, cx| this.focus_address(window, cx)))
            .on_action(cx.listener(|this, _: &EditBytes, window, cx| this.edit_bytes(false, window, cx)))
            .on_action(cx.listener(|this, _: &Assemble, window, cx| this.edit_bytes(true, window, cx)))
            .on_action(cx.listener(|this, _: &CreateScript, window, cx| this.create_script(window, cx)))
            .on_action(cx.listener(|this, _: &ToggleScript, window, cx| this.toggle_current_script(window, cx)))
            .on_action(cx.listener(|this, _: &Speed, window, cx| this.open_speed(window, cx)))
            .on_action(cx.listener(|this, _: &Faster, window, cx| this.step_speed(true, window, cx)))
            .on_action(cx.listener(|this, _: &Slower, window, cx| this.step_speed(false, window, cx)))
            .on_action(cx.listener(|this, _: &SpeedReal, window, cx| this.set_speed(1., window, cx)))
            .on_action(cx.listener(|this, _: &FindWrites, window, cx| {
                this.find_access(Watching::Write, window, cx);
            }))
            .on_action(cx.listener(|this, _: &FindAccesses, window, cx| {
                this.find_access(Watching::ReadWrite, window, cx);
            }))
            .on_action(cx.listener(|this, _: &AddGroup, window, cx| this.add_group(window, cx)))
            .on_action(cx.listener(|this, _: &ToggleFreeze, window, cx| this.toggle_freeze(window, cx)))
            .on_action(cx.listener(|this, _: &EditValue, window, cx| this.edit_value(window, cx)))
            .on_action(cx.listener(|this, _: &EditEntry, window, cx| this.edit_entry(window, cx)))
            .on_action(cx.listener(|this, _: &Remove, window, cx| this.remove_entry(window, cx)))
            .on_action(cx.listener(|this, _: &Collapse, window, cx| {
                if !this.move_in_memory(Step::Cells(-1), false, window, cx) {
                    this.fold(true, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &Expand, window, cx| {
                if !this.move_in_memory(Step::Cells(1), false, window, cx) {
                    this.fold(false, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &Copy, window, cx| {
                if !this.copy_memory(window, cx) {
                    this.copy_address(cx);
                }
            }))
            .on_action(cx.listener(|this, _: &FocusScan, window, cx| {
                if this.tab() {
                    this.show_scan(window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &FocusResults, window, cx| {
                if this.tab() && this.view == View::Pointers && !this.path_candidates() {
                    this.paths.list.focus.focus(window, cx);
                    cx.notify();
                } else if this.tab() {
                    this.results.focus.focus(window, cx);
                    this.cursor_moved(window);
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &FocusTable, window, cx| {
                if this.tab() {
                    this.view = View::Scan;
                    this.entries.focus.focus(window, cx);
                    this.cursor_moved(window);
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &Filter, window, cx| {
                if this.view == View::Memory && this.tab() {
                    this.focus_address(window, cx);
                } else if this.tab() && !this.at_start() {
                    let filter = if this.view == View::Pointers { &this.paths.filter } else { &this.filter };
                    filter.clone().update(cx, |input, cx| input.focus(window, cx));
                }
            }))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                if let Some(path) = paths.paths().first() {
                    this.leave_table(crate::dialogs::After::Open(path.clone()), window, cx);
                }
            }))
            .child(title)
            .child(body)
            .child(status)
            // Below any dialog of Stopar, so that a script cannot cover it.
            .children(script)
            .children(modal)
            .children(self.notice_layer(cx))
    }
}
