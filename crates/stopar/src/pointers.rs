//! Pointer paths: a guide on the left that leads from the scan over restarts of the game to a path that
//! lasts, and the paths on the right.

use crate::{
    dialogs::Modal,
    form,
    list::ListView,
    results::{Which, region, short},
    scan::{boxed, small_row},
    theme::*,
    widgets::*,
    window::{Main, MenuOf, View, ask},
};
use gpui_kit::{
    component::input::{Input, InputEvent, InputState},
    prelude::*,
    *,
};
use std::{
    ops::Range,
    time::{Duration, Instant},
};
use stopar_app::{
    Access, Command, Details, JobState, Key, Narrowing, PathModules, PathOptions, PathRow, PathStage, PathsInfo, Reply,
    Suggestion, ValueKind, Watching,
    core::{Compare, FloatMatch, Limited, MAX_DEPTH, Value},
};

/// How often Stopar looks whether the game runs again.
const LOOK: Duration = Duration::from_secs(1);
/// "Up to 3 offsets"
const SHORT: usize = 3;
/// After so many restarts a path can be trusted.
const TRUSTED: usize = 2;
/// More paths than anybody can choose from.
const MANY: u64 = 1000;

const OFFSETS: [u32; 7] = [0x100, 0x400, 0x800, 0x1000, 0x2000, 0x4000, 0x1_0000];

/// What to find paths to.
#[derive(Debug, Clone, PartialEq)]
pub struct Wanted {
    pub addr: u64,
    pub kind: ValueKind,
    pub name: String,
    /// `None` leaves the choice to Stopar.
    pub options: Option<PathOptions>,
    /// The last offset, from an instruction that works with the value, and that instruction.
    pub last: Option<i32>,
    pub source: Option<String>,
}

/// Which address after a restart the buttons are about.
#[derive(Debug, Default)]
pub struct Pick {
    /// The results it belongs to.
    results: u64,
    /// The user has moved to a row; it stays theirs until there are other results.
    by_user: bool,
    /// The suggestion whose row was selected already.
    followed: Option<Suggestion>,
}

impl Pick {
    pub fn by_user(&mut self) {
        self.by_user = true;
    }

    /// The row to select, if there is a new suggestion and the user has not chosen anything.
    fn follow(&mut self, results: u64, suggestion: Option<Suggestion>) -> Option<usize> {
        if self.results != results {
            *self = Self { results, ..Self::default() };
        }
        if self.by_user || self.followed == suggestion {
            return None;
        }
        self.followed = suggestion;
        suggestion?.row.map(|row| row as usize)
    }

    /// The address the main button uses and how many paths lead there. `selected` is that row, `None` while it is
    /// not loaded.
    fn chosen(&self, suggestion: Suggestion, selected: Option<(u64, u64)>) -> Option<(u64, u64)> {
        if self.by_user { selected } else { Some((suggestion.addr, suggestion.paths)) }
    }
}

pub struct Paths {
    pub info: Option<PathsInfo>,
    pub rows: (usize, Vec<PathRow>),
    pub list: ListView,
    pub filter: Entity<InputState>,
    /// The value the game shows after a restart.
    value: Entity<InputState>,
    short: bool,
    removed: bool,
    /// The address that was selected in the other view.
    wanted: Option<Wanted>,
    /// The form with the settings of a new scan is open although there are paths.
    form: bool,
    options: PathOptions,
    custom: bool,
    modules: Vec<String>,
    /// The user said that the game will be restarted.
    restarting: bool,
    /// The game that runs again.
    again: Option<Details>,
    looked: Option<Instant>,
    /// The message about an address without paths was read.
    missed_read: Option<u64>,
    pub pick: Pick,
    /// The next step gets the focus once it is known.
    pub focus_next: bool,
    _changes: Subscription,
}

/// Names of buttons under the main one.
const ALTERNATIVES: [&str; 5] = ["alternative-1", "alternative-2", "alternative-3", "alternative-4", "alternative-5"];

/// What a button does.
type Act = fn(&mut Main, &mut Window, &mut Context<Main>);

/// What the user should do now.
#[derive(Debug, Clone, PartialEq)]
enum Step {
    Choose,
    Searching,
    Nothing,
    /// More paths than Stopar keeps, and what would make the search smaller.
    Narrow(Vec<(Narrowing, PathOptions)>),
    Restart,
    Quit,
    Start,
    Attach(Box<Details>),
    /// Find the value again; the number of addresses that are left.
    Find(Option<u64>),
    Use(Suggestion),
    Missed(u64),
}

impl Paths {
    pub fn new(window: &mut Window, cx: &mut Context<Main>) -> Self {
        let mut input = |placeholder: &'static str| cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let (filter, value) = (input("Filter by module or offset"), input("Value now"));
        let changes = cx.subscribe(&filter, |this, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                this.filter_paths(cx);
            }
        });
        Self {
            info: None,
            rows: (0, Vec::new()),
            list: ListView::new(ROW, cx),
            filter,
            value,
            short: false,
            removed: false,
            wanted: None,
            form: false,
            options: PathOptions::default(),
            custom: false,
            modules: Vec::new(),
            restarting: false,
            again: None,
            looked: None,
            missed_read: None,
            pick: Pick::default(),
            focus_next: false,
            _changes: changes,
        }
    }

    pub fn wants(&self, around: usize) -> (usize, usize) {
        let visible = self.list.visible();
        let start = visible.start.saturating_sub(around);
        (start, (visible.end + around).min(self.list.count).saturating_sub(start))
    }

    /// Another process is attached.
    pub fn attached(&mut self) {
        self.restarting = false;
        self.again = None;
        self.missed_read = None;
        self.pick = Pick::default();
        self.wanted = None;
        self.form = false;
    }

    fn row(&self, index: usize) -> Option<&PathRow> {
        self.rows.1.get(index.checked_sub(self.rows.0)?)
    }

    fn restarts(&self) -> usize {
        self.info.as_ref().map_or(0, |p| p.rounds.len() - 1)
    }

    fn trusted(&self) -> bool {
        self.restarts() >= TRUSTED
    }
}

impl Main {
    fn path_step(&self) -> Step {
        let Some(info) = self.paths.info.as_ref().filter(|_| !self.paths.form) else {
            return if self.finding_paths() { Step::Searching } else { Step::Choose };
        };
        let count = self.info.as_ref().filter(|i| !i.steps.is_empty()).map(|i| i.results);
        match info.stage {
            _ if self.finding_paths() => Step::Searching,
            _ if info.found == 0 => Step::Nothing,
            PathStage::Checked if self.paths.restarting => Step::Quit,
            PathStage::Checked => match info.narrower() {
                ways if !ways.is_empty() && info.rounds.len() == 1 => Step::Narrow(ways),
                _ => Step::Restart,
            },
            PathStage::Waiting => match &self.paths.again {
                Some(details) => Step::Attach(Box::new(details.clone())),
                None => Step::Start,
            },
            PathStage::FindAgain => match (info.missed, info.suggestion) {
                (Some(addr), _) if self.paths.missed_read != Some(addr) => Step::Missed(addr),
                (_, Some(suggestion)) if info.missed != Some(suggestion.addr) => Step::Use(suggestion),
                _ => Step::Find(count),
            },
        }
    }

    /// The running job works on paths, not on values.
    fn finding_paths(&self) -> bool {
        self.busy() && self.paths_job
    }

    /// The list shows addresses to choose from instead of paths.
    pub fn path_candidates(&self) -> bool {
        let again = self.paths.info.as_ref().is_some_and(|p| p.stage == PathStage::FindAgain && p.found > 0);
        self.view == View::Pointers && again && !self.paths.form && !self.first()
    }

    // Actions

    pub fn show_pointers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.view != View::Pointers {
            self.paths.wanted = if self.view == View::Memory {
                self.wanted_from_hit().or_else(|| self.selected_address())
            } else {
                self.selected_address()
            };
            // What was said about the other view would only cover this one.
            self.notice = self.notice.take().filter(|n| n.error);
        }
        self.view = View::Pointers;
        if self.paths.modules.is_empty() || self.paths.info.is_none() {
            self.ask_modules(cx);
        }
        self.focus_paths(window, cx);
        self.refresh();
        cx.notify();
    }

    fn selected_address(&self) -> Option<Wanted> {
        let (addr, kind) = self.subject_address()?;
        let name = match self.subject? {
            crate::window::Subject::Entry(key) => self.entry_name(key),
            crate::window::Subject::Address(..) => {
                self.rows.1.iter().find(|r| r.addr == addr).and_then(|r| self.entry_at(r))
            }
        };
        let name = name.filter(|n| !n.is_empty() && n != crate::results::NO_DESCRIPTION);
        Some(Wanted {
            addr,
            kind,
            name: name.unwrap_or_else(|| "Value".into()),
            options: None,
            last: None,
            source: None,
        })
    }

    fn entry_name(&self, key: Key) -> Option<String> {
        self.table.as_ref()?.entries.iter().find(|e| e.key == key).map(|e| e.description.clone())
    }

    /// Modules a path may start in, for the menu.
    fn ask_modules(&mut self, cx: &mut Context<Self>) {
        let reply = ask(&self.worker, Command::ListModules);
        cx.spawn(async move |this, cx| {
            if let Ok(Reply::Modules(all)) = reply.await {
                let _ = this.update(cx, |this, _| {
                    let mut names: Vec<String> = all.into_iter().map(|m| m.name).collect();
                    names.sort_by_key(|n| n.to_lowercase());
                    names.dedup();
                    this.paths.modules = names;
                });
            }
        })
        .detach();
    }

    /// One command from an address to its paths. After a restart, the address is the one paths are checked with.
    pub fn find_paths(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal.is_some() || self.busy() || !self.status.as_ref().is_some_and(|s| s.running) {
            return;
        }
        if self.view == View::Pointers {
            self.continue_paths(window, cx);
            return;
        }
        if self.view == View::Memory {
            self.paths_from_hit(window, cx);
            return;
        }
        let Some(wanted) = self.selected_address() else {
            self.warn("Select a result or an entry of the table first.", cx);
            return;
        };
        self.paths_to(wanted, window, cx);
    }

    /// Goes to the guide and starts there with a value.
    pub fn paths_to(&mut self, wanted: Wanted, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal.is_some() || self.busy() || !self.status.as_ref().is_some_and(|s| s.running) {
            return;
        }
        self.show_pointers(window, cx);
        if self.paths.info.as_ref().is_some_and(|p| p.stage == PathStage::FindAgain && p.kind == wanted.kind) {
            self.compare_paths(wanted.addr, window, cx);
        } else {
            self.start_paths(wanted, window, cx);
        }
    }

    fn start_paths(&mut self, wanted: Wanted, window: &mut Window, cx: &mut Context<Self>) {
        // Only restarts of the game take work to repeat.
        if self.paths.restarts() > 0 {
            let modal = Modal::DropPaths { focus: cx.focus_handle(), first: cx.focus_handle(), then: Some(wanted) };
            self.open_modal(modal, window, cx);
        } else {
            self.search_paths(wanted, window, cx);
        }
    }

    fn search_paths(&mut self, wanted: Wanted, window: &mut Window, cx: &mut Context<Self>) {
        let Wanted { addr, kind, name, options, last, .. } = wanted.clone();
        self.paths.restarting = false;
        self.paths.wanted = Some(wanted);
        self.focus.focus(window, cx);
        self.run(Command::FindPaths { addr, kind, name, options, last }, window, cx, |this, _, _, cx| {
            this.paths_job = true;
            this.paths.form = false;
            this.reset_path_filter(cx);
        });
    }

    /// Deletes the paths and, if there is one, goes on to another address.
    pub fn drop_paths(&mut self, then: Option<Wanted>, window: &mut Window, cx: &mut Context<Self>) {
        self.run(Command::ForgetPaths, window, cx, |this, _, window, cx| {
            let info = this.paths.info.take();
            this.paths.attached();
            // The same address can be searched again with other settings.
            this.paths.wanted = info.filter(|p| p.stage == PathStage::Checked).and_then(|p| {
                let addr = p.rounds.last()?.address;
                Some(Wanted { addr, kind: p.kind, name: p.name, options: None, last: p.options.last, source: None })
            });
            match then {
                Some(wanted) => this.search_paths(wanted, window, cx),
                None => this.focus_paths(window, cx),
            }
        });
    }

    fn start_over(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.paths.restarts() > 0 {
            let modal = Modal::DropPaths { focus: cx.focus_handle(), first: cx.focus_handle(), then: None };
            self.open_modal(modal, window, cx);
        } else {
            self.drop_paths(None, window, cx);
        }
    }

    fn compare_paths(&mut self, addr: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.paths.missed_read = None;
        self.focus.focus(window, cx);
        self.run(Command::ComparePaths { addr }, window, cx, |this, _, _, cx| {
            this.paths_job = true;
            this.reset_path_filter(cx);
        });
    }

    pub fn undo_paths(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.run_simple(Command::UndoComparePaths, window, cx);
    }

    /// Looks for the value after a restart, as in the scan form but with the type already known.
    fn scan_again(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(kind) = self.paths.info.as_ref().map(|p| p.kind) else { return };
        let text = self.paths.value.read(cx).value().trim().to_owned();
        if text.is_empty() {
            self.warn("Enter the value the game shows now.", cx);
            return;
        }
        let (compare, float_match) = (Compare::Exact(text), FloatMatch::Rounded);
        let command = if self.first() {
            Command::FirstScan {
                value_type: form::type_of(kind),
                compare,
                float_match,
                step: form::step(&self.settings),
                selection: form::selection(&self.settings),
            }
        } else {
            Command::NextScan { compare, float_match }
        };
        self.notice = None;
        self.results.reset();
        self.run(command, window, cx, |this, _, _, _| this.paths_job = false);
    }

    /// The main button of the guide, also reached with Enter.
    fn continue_paths(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.path_step() {
            Step::Choose => match self.paths.wanted.clone() {
                Some(wanted) => {
                    let options = PathOptions { last: wanted.last, ..self.paths.options.clone() };
                    let options = self.paths.custom.then_some(options);
                    self.start_paths(Wanted { options, ..wanted }, window, cx);
                }
                None => self.show_scan(window, cx),
            },
            Step::Nothing => self.search_deeper(None, window, cx),
            Step::Narrow(ways) => self.narrow(ways[0].0, window, cx),
            Step::Restart if self.paths.trusted() => self.use_best_path(window, cx),
            Step::Restart => self.will_restart(cx),
            Step::Attach(details) => self.attach(*details, window, cx),
            Step::Find(Some(0)) => self.run(Command::ClearScan, window, cx, |this, _, window, cx| {
                this.focus_paths(window, cx);
            }),
            Step::Find(_) => self.scan_again(window, cx),
            Step::Use(suggestion) => {
                if let Some((addr, _)) = self.chosen(suggestion) {
                    self.compare_paths(addr, window, cx);
                }
            }
            Step::Missed(addr) => {
                self.paths.missed_read = Some(addr);
                self.paths.pick = Pick::default();
                self.focus_paths(window, cx);
            }
            Step::Searching | Step::Quit | Step::Start => {}
        }
        cx.notify();
    }

    fn will_restart(&mut self, cx: &mut Context<Self>) {
        self.paths.restarting = true;
        cx.notify();
    }

    /// Longer paths and offsets than last time, to the same address or to one where no path leads.
    fn search_deeper(&mut self, addr: Option<u64>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(info) = &self.paths.info else { return };
        let Some(addr) = addr.or(info.rounds.last().map(|r| r.address)) else { return };
        let options = info.options.deeper();
        self.search_with(addr, options, window, cx);
    }

    /// The same search with one thing less.
    fn narrow(&mut self, way: Narrowing, window: &mut Window, cx: &mut Context<Self>) {
        let Some(info) = &self.paths.info else { return };
        let Some(addr) = info.rounds.last().map(|r| r.address) else { return };
        let Some((_, options)) = info.narrower().into_iter().find(|(w, _)| *w == way) else { return };
        self.search_with(addr, options, window, cx);
    }

    fn search_with(&mut self, addr: u64, options: PathOptions, window: &mut Window, cx: &mut Context<Self>) {
        let Some(info) = &self.paths.info else { return };
        (self.paths.options, self.paths.custom) = (options.clone(), true);
        let wanted = Wanted {
            addr,
            kind: info.kind,
            name: info.name.clone(),
            last: options.last,
            options: Some(options),
            source: None,
        };
        self.start_paths(wanted, window, cx);
    }

    /// Looks for the instruction that writes the value, because it knows the last offset.
    fn find_last_offset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(info) = &self.paths.info else { return };
        let Some(addr) = info.rounds.last().map(|r| r.address) else { return };
        let (kind, name) = (info.kind, info.name.clone());
        self.watch(addr, kind, name, Watching::Write, window, cx);
    }

    fn change_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(info) = &self.paths.info {
            let addr = info.rounds.last().map_or(0, |r| r.address);
            self.paths.wanted = Some(Wanted {
                addr,
                kind: info.kind,
                name: info.name.clone(),
                options: None,
                last: info.options.last,
                source: None,
            });
            (self.paths.options, self.paths.custom) = (info.options.clone(), true);
        }
        self.paths.form = true;
        self.focus_paths(window, cx);
        cx.notify();
    }

    pub fn use_best_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (parent, replace) = (self.current_group(), self.outdated_entry());
        self.run(Command::AddBestPath { parent, replace }, window, cx, move |this, reply, window, cx| {
            this.path_added(reply, window, cx);
            if replace.is_some() {
                this.say("The path replaced the old address in the table. Ctrl Z brings it back.", cx);
            }
        });
    }

    /// The entry the search began with, if it still has the bare address that a restart made useless.
    fn outdated_entry(&self) -> Option<Key> {
        let info = self.paths.info.as_ref()?;
        let bare =
            |text: &str| u64::from_str_radix(text.trim(), 16).is_ok_and(|a| info.rounds.iter().any(|r| r.address == a));
        let fits = |e: &&stopar_app::Entry| {
            e.description == info.name
                && e.offsets.is_empty()
                && matches!(e.kind, stopar_app::EntryKind::Value(kind) if kind == info.kind)
                && bare(&e.address)
        };
        self.table.as_ref()?.entries.iter().find(fits).map(|e| e.key)
    }

    fn path_added(&mut self, reply: Reply, window: &mut Window, cx: &mut Context<Self>) {
        let Reply::Added(keys) = reply else { return };
        self.reveal_entry(keys.first().copied());
        self.view = View::Scan;
        self.entries.focus.focus(window, cx);
        self.say(
            match keys.len() {
                1 => "The path is in the table. Ctrl S saves it, Space freezes the value.".to_owned(),
                n => format!("{n} paths are in the table."),
            },
            cx,
        );
    }

    /// Adds selected paths to the table.
    pub fn add_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        const MOST: usize = 1000;
        let selected = self.paths.list.selected();
        if selected.is_empty() || self.path_candidates() {
            return;
        }
        let (parent, limit) = (self.current_group(), selected.len().min(MOST));
        self.run(Command::AddPaths { parent, offset: selected.start as u64, limit }, window, cx, Self::path_added);
    }

    fn filter_paths(&mut self, cx: &mut Context<Self>) {
        let text = self.paths.filter.read(cx).value().to_string();
        let up_to = self.paths.short.then_some(SHORT);
        self.paths.list.reset();
        drop(ask(&self.worker, Command::FilterPaths { text, up_to, removed: self.paths.removed }));
        self.refresh();
        cx.notify();
    }

    /// Other paths are shown from the start and without a filter.
    fn reset_path_filter(&mut self, _: &mut Context<Self>) {
        (self.paths.short, self.paths.removed) = (false, false);
        self.paths.list.reset();
    }

    pub fn confirm_paths(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.paths.list.focus.is_focused(window) {
            self.add_path(window, cx);
        } else if self.results.focus.is_focused(window) {
            if let Some(row) = self.row_at(self.results.cursor) {
                self.compare_paths(row.addr, window, cx);
            }
        } else if self.paths.value.read(cx).focus_handle(cx).is_focused(window) {
            self.scan_again(window, cx);
        } else if !self.paths.filter.read(cx).focus_handle(cx).is_focused(window) {
            self.continue_paths(window, cx);
        }
    }

    /// Escape. Returns whether there was something to leave.
    pub fn cancel_in_paths(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.view != View::Pointers {
            return false;
        }
        let filter = self.paths.filter.clone();
        if filter.read(cx).focus_handle(cx).is_focused(window) && !filter.read(cx).value().is_empty() {
            filter.update(cx, |input, cx| input.set_value("", window, cx));
            self.filter_paths(cx);
            return true;
        }
        std::mem::take(&mut self.paths.restarting) || self.paths.info.is_some() && std::mem::take(&mut self.paths.form)
    }

    /// Enter then does the next step.
    pub fn focus_paths(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.path_step(), Step::Find(None | Some(1..))) {
            crate::dialogs::focus_all(&self.paths.value, window, cx);
        } else {
            self.focus.focus(window, cx);
        }
    }

    pub fn settle_path_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.paths.focus_next && !self.busy() && self.modal.is_none() {
            self.paths.focus_next = false;
            if self.view == View::Pointers {
                self.focus_paths(window, cx);
            }
        }
    }

    /// The suggested address is the one that is selected, until the user selects another.
    pub fn follow_suggestion(&mut self) -> bool {
        if !self.path_candidates() || self.busy() {
            return false;
        }
        let results = self.info.as_ref().map_or(0, |i| i.version);
        let suggestion = if let Step::Use(s) = self.path_step() { Some(s) } else { None };
        let row = self.paths.pick.follow(results, suggestion);
        if let Some(row) = row {
            self.results.select(row, false);
            self.refresh();
        }
        row.is_some()
    }

    fn chosen(&self, suggestion: Suggestion) -> Option<(u64, u64)> {
        let selected = self.row_at(self.results.cursor).map(|r| (r.addr, r.paths.unwrap_or(0)));
        self.paths.pick.chosen(suggestion, selected)
    }

    pub fn accept_paths(&mut self, info: Option<PathsInfo>, rows: (usize, Vec<PathRow>)) {
        let version = |p: &Option<PathsInfo>| p.as_ref().map(|p| p.version);
        let suggested = |p: &Option<PathsInfo>| p.as_ref().and_then(|p| p.suggestion);
        // It may come a moment after the end of the scan.
        if suggested(&self.paths.info).is_none() && suggested(&info).is_some() {
            self.paths.focus_next = true;
        }
        if version(&self.paths.info) != version(&info) {
            self.refresh();
        }
        if info.as_ref().is_none_or(|p| p.stage != PathStage::Waiting) {
            self.paths.again = None;
        }
        self.paths.list.set_count(info.as_ref().map_or(0, |p| p.shown as usize));
        self.paths.info = info;
        self.paths.rows = rows;
        if let JobState::Finished(summary) = &self.job {
            self.paths_job = summary.paths;
        }
    }

    /// Looks for the game that was ended, in case it runs again.
    pub fn ask_again(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(info) = self.paths.info.as_ref().filter(|p| p.stage == PathStage::Waiting) else { return };
        if self.view != View::Pointers || self.paths.looked.is_some_and(|at| at.elapsed() < LOOK) {
            return;
        }
        self.paths.looked = Some(Instant::now());
        let reply = ask(&self.worker, Command::FindProgram { program: info.program.clone(), file: info.file.clone() });
        let ended = self.status.as_ref().map(|s| s.process.pid);
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Reply::Descriptions(all)) = reply.await else { return };
            let _ = this.update_in(cx, |this, window, cx| {
                let usable = |d: &Details| d.access != Access::OtherUser && Some(d.pid) != ended;
                let found = all.into_iter().find(usable);
                if found.as_ref().map(|d| d.pid) != this.paths.again.as_ref().map(|d| d.pid) {
                    this.paths.again = found;
                    if this.modal.is_none() {
                        this.focus_paths(window, cx);
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    // Menus

    pub fn path_menu(&self, of: MenuOf) -> (Vec<SharedString>, usize) {
        let options = &self.paths.options;
        match of {
            MenuOf::PathSearch => {
                (vec!["Automatic, longer and longer".into(), "With my settings".into()], usize::from(self.paths.custom))
            }
            MenuOf::PathDepth => ((1..=MAX_DEPTH).map(|n| n.to_string().into()).collect(), options.depth - 1),
            MenuOf::PathOffset => {
                let now = OFFSETS.iter().position(|o| *o >= options.max_offset).unwrap_or(OFFSETS.len() - 1);
                (OFFSETS.iter().map(|o| format!("{o:X}").into()).collect(), now)
            }
            _ => {
                let now = match &options.modules {
                    PathModules::Main => 0,
                    PathModules::Game => 1,
                    PathModules::All => 2,
                    PathModules::Named(name) => self.paths.modules.iter().position(|m| m == name).map_or(0, |i| i + 3),
                };
                let fixed =
                    ["The program itself", "All modules of the game", "System libraries too"].map(SharedString::from);
                (fixed.into_iter().chain(self.paths.modules.iter().map(|m| m.clone().into())).collect(), now)
            }
        }
    }

    pub fn choose_path_option(&mut self, of: MenuOf, index: usize) {
        let options = &mut self.paths.options;
        match of {
            MenuOf::PathSearch => self.paths.custom = index == 1,
            MenuOf::PathDepth => options.depth = index + 1,
            MenuOf::PathOffset => options.max_offset = OFFSETS[index],
            _ => {
                options.modules = match index {
                    0 => PathModules::Main,
                    1 => PathModules::Game,
                    2 => PathModules::All,
                    n => self.paths.modules.get(n - 3).map_or(PathModules::Main, |m| PathModules::Named(m.clone())),
                }
            }
        }
    }

    // Drawing

    pub fn path_keys(&self, window: &Window) -> &'static [(&'static str, &'static str)] {
        if self.paths.list.focus.is_focused(window) {
            &[("Enter", "Add path to table"), ("Shift ↓", "Select more"), ("Ctrl F", "Filter"), ("Alt 1", "Scan")]
        } else if self.path_candidates() {
            &[("Enter", "Continue"), ("Alt 2", "Addresses"), ("Alt 1", "Scan")]
        } else if self.paths.list.count > 0 {
            &[("Enter", "Continue"), ("Alt 2", "Paths"), ("Ctrl T", "Add path to table"), ("Alt 1", "Scan")]
        } else {
            &[("Enter", "Continue"), ("Alt 1", "Scan"), ("Ctrl K", "Commands")]
        }
    }

    pub fn path_summary(&self) -> String {
        match (&self.job, &self.paths.info) {
            (JobState::Running { progress, .. }, _) => format!("Reading memory, {:.0} %", progress * 100.),
            (_, Some(info)) if info.pointers > 0 => {
                format!("{} pointers mapped in {}", rounded(info.pointers), seconds(info.elapsed))
            }
            _ => String::new(),
        }
    }

    pub fn pointers_view(&mut self, narrow: bool, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let step = self.path_step();
        let left = self.guide(&step, window, cx).w(px(if narrow { 280. } else { 300. })).flex_shrink_0();
        let right = column().flex_1().min_w_0().gap(px(6.));
        let right = if self.path_candidates() {
            right.child(self.candidates_panel(&step, window, cx).flex_1())
        } else {
            right
                .child(self.paths_panel(&step, narrow, window, cx).flex_1())
                .when(self.paths.list.count > 0, |this| this.child(self.chain_panel(narrow, cx)))
        };
        div().flex().flex_1().min_h_0().gap(px(6.)).px(px(6.)).child(left).child(right)
    }

    fn guide(&mut self, step: &Step, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let tab = self.tab();
        let info = self.paths.info.clone().filter(|_| !self.paths.form);
        let head = panel_head("Find pointer paths").child(space()).child(
            Button::new("start-over", "Start over")
                .ghost()
                .small()
                .enabled(info.is_some() && !self.busy())
                .tab(tab)
                .build(cx.listener(|this, _, window, cx| this.start_over(window, cx))),
        );
        let target = match (&info, &self.paths.wanted) {
            (Some(info), _) => {
                // Known again only after it is found.
                let addr = (info.stage == PathStage::Checked).then(|| info.rounds.last().map(|r| r.address)).flatten();
                Some((info.name.clone(), addr))
            }
            (None, Some(wanted)) => Some((wanted.name.clone(), Some(wanted.addr))),
            _ => None,
        };
        let target = target.map(|(name, addr)| {
            row()
                .flex_shrink_0()
                .h(px(40.))
                .px(px(12.))
                .gap(px(8.))
                .border_b_1()
                .border_color(rgb(LINE))
                .child(line(name).flex_1().font_weight(FontWeight::MEDIUM))
                .children(addr.map(|a| mono(format!("{a:X}")).flex_shrink_0().text_color(rgb(TEXT_2))))
        });
        // What an instruction has told about the way.
        let last = match (&info, &self.paths.wanted) {
            (Some(info), _) => info.options.last.map(|last| (last, None)),
            (None, Some(wanted)) => wanted.last.map(|last| (last, wanted.source.clone())),
            _ => None,
        };
        let ending = last.map(|(last, source)| {
            let text = match source {
                Some(source) => format!("Paths end with {}, from {source}", signed(last)),
                None => format!("Paths end with the known offset {}", signed(last)),
            };
            let removable = info.is_none();
            row()
                .flex_shrink_0()
                .min_h(px(36.))
                .py(px(8.))
                .px(px(12.))
                .gap(px(8.))
                .border_b_1()
                .border_color(rgb(LINE))
                .child(div().flex_1().min_w_0().text_size(px(12.)).text_color(rgb(TEXT_2)).child(text))
                .when(removable, |this| {
                    this.child(Button::new("any-offset", "Any").ghost().small().tab(tab).build(cx.listener(
                        |this, _, window, cx| {
                            if let Some(wanted) = &mut this.paths.wanted {
                                wanted.last = None;
                            }
                            this.focus_paths(window, cx);
                            cx.notify();
                        },
                    )))
                })
        });
        let body = match &info {
            None if *step == Step::Choose => self.settings_form(cx),
            _ => self.steps_list(step, info.as_ref()),
        };
        let foot = self.guide_foot(step, info.as_ref(), window, cx);
        panel()
            .child(head)
            .children(target)
            .children(ending)
            .child(body.id("guide").flex_1().min_h_0().overflow_y_scroll())
            .child(foot)
    }

    fn settings_form(&mut self, cx: &mut Context<Self>) -> Div {
        let (tab, custom) = (self.tab(), self.paths.custom);
        let search = self.select(MenuOf::PathSearch, "Settings", true, cx);
        let depth = self.select(MenuOf::PathDepth, "Most offsets", true, cx);
        let offset = self.select(MenuOf::PathOffset, "Largest offset", true, cx);
        let modules = self.select(MenuOf::PathModules, "Paths start in", true, cx);
        let half = |this: Div| this.flex_1().flex_basis(px(0.));
        column().p(px(12.)).gap(px(12.)).child(field("Settings", search)).when(custom, |this| {
            this.child(
                div()
                    .flex()
                    .gap(px(8.))
                    .child(half(field("Most offsets", depth)))
                    .child(half(field("Largest offset", offset))),
            )
            .child(field("Paths start in", modules))
            .child(
                checkbox(
                    "negative",
                    "Negative offsets too",
                    self.paths.options.negative,
                    true,
                    tab,
                    cx.listener(|this, _, _, cx| {
                        this.paths.options.negative = !this.paths.options.negative;
                        cx.notify();
                    }),
                )
                .py(px(2.)),
            )
            .child(note(
                "More offsets and larger ones find more paths, also more that will not last. Offsets are \
                 hexadecimal.",
            ))
        })
    }

    fn steps_list(&self, step: &Step, info: Option<&PathsInfo>) -> Div {
        let name = info.map_or("the value", |i| &i.name);
        let rounds = info.map_or(0, |i| i.rounds.len());
        let last = info.and_then(|i| i.rounds.last());
        // How many of the four steps are behind.
        let done = match step {
            Step::Choose | Step::Nothing | Step::Narrow(_) => 0,
            Step::Searching if info.is_some_and(|i| i.stage == PathStage::FindAgain) => 3,
            Step::Searching => 0,
            Step::Restart if rounds > 1 => 4,
            Step::Restart | Step::Quit | Step::Start | Step::Attach(_) => 1,
            Step::Find(_) | Step::Use(_) | Step::Missed(_) => 2,
        };
        let progress = match &self.job {
            JobState::Running { progress, .. } => format!("{:.0} %", progress * 100.),
            _ => String::new(),
        };
        let attached = self.status.as_ref().map(|s| format!("process {}", s.process.pid)).unwrap_or_default();
        let notes = [
            match (step, info) {
                (Step::Searching, _) if done == 0 => progress.clone(),
                (Step::Nothing, _) => "none found".into(),
                (_, Some(i)) => format!("{} found", thousands(i.found)),
                _ => String::new(),
            },
            match step {
                Step::Quit | Step::Start => "waiting".into(),
                Step::Attach(d) => format!("process {}", d.pid),
                _ if done >= 2 => attached,
                _ => String::new(),
            },
            match (done, last) {
                (4, Some(round)) => format!("{:X}", round.address),
                _ => String::new(),
            },
            match (done, info) {
                (4, Some(i)) => format!("{} left", thousands(i.left)),
                (3, _) => progress,
                _ => String::new(),
            },
        ];
        let labels = [
            "Scan for paths".to_owned(),
            "Restart the game".into(),
            format!("Find {name} again"),
            "Remove broken paths".into(),
        ];
        let rows = labels.into_iter().zip(notes).enumerate().map(|(i, (label, note))| {
            let mark = div()
                .flex()
                .flex_shrink_0()
                .items_center()
                .justify_center()
                .size(px(18.))
                .rounded(px(9.))
                .border_1()
                .text_size(px(11.))
                .line_height(px(16.))
                .map(|this| match i {
                    i if i < done => this.border_color(rgb(OK)).child(icon("check").size(px(10.)).text_color(rgb(OK))),
                    i if i == done => this.border_color(rgb(ACCENT)).text_color(rgb(ACCENT)).child((i + 1).to_string()),
                    _ => this.border_color(rgb(BOX_LINE)).text_color(rgb(TEXT_3)).child((i + 1).to_string()),
                });
            row()
                .h(px(36.))
                .px(px(12.))
                .gap(px(10.))
                .text_color(rgb(if i <= done { TEXT } else { TEXT_3 }))
                .child(mark)
                .child(line(label).flex_1())
                .child(line(note).flex_shrink_0().text_color(rgb(TEXT_2)))
        });
        let past = info.filter(|i| i.rounds.len() > 1).map(|i| {
            let count = i.rounds.len() - 1;
            const SHOWN: usize = 6;
            let rows = i.rounds.iter().enumerate().skip(1.max(count.saturating_sub(SHOWN - 1))).map(|(n, round)| {
                small_row(false, n < count)
                    .child(line(format!("Restart {n}")).flex_1().pl(px(17.)))
                    .child(div().text_color(rgb(TEXT_2)).child(format!("{} left", thousands(round.left))))
            });
            div().px(px(12.)).py(px(8.)).child(boxed().children(rows))
        });
        let limit = info.and_then(|i| i.limit).filter(|_| *step != Step::Nothing).map(|l| {
            let complete = match l.complete {
                0 => "Some paths are missing.".to_owned(),
                1 => "Only paths with 1 offset are all here.".into(),
                n => format!("Only paths with up to {n} offsets are all here."),
            };
            let why = match l.what {
                Limited::Paths => "There are more paths than Stopar keeps",
                Limited::Memory => "Longer paths would need more memory than Stopar may take",
                Limited::Disk => "The space for temporary files is full",
            };
            format!("{why}. {complete}")
        });
        let unsaved = info
            .and_then(|i| i.not_saved.as_ref())
            .map(|e| format!("The paths could not be saved and will be gone when Stopar ends: {e}."));
        let warnings = limit.into_iter().chain(unsaved);
        column().children(rows).children(past).children(
            warnings.map(|w| div().px(px(12.)).py(px(4.)).text_size(px(12.)).text_color(rgb(CHANGED)).child(w)),
        )
    }

    /// What to do now, why, and the buttons for it.
    fn guide_foot(
        &mut self,
        step: &Step,
        info: Option<&PathsInfo>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let tab = self.tab();
        let name = info.map_or_else(String::new, |i| i.name.clone());
        let file = info.map_or_else(String::new, |i| i.file.clone());
        let running = self.status.as_ref().is_some_and(|s| s.running);
        let trusted = self.paths.trusted();
        let restarts = self.paths.restarts();
        let mut text: Vec<String> = Vec::new();
        let mut value = false;
        // Label, icon of the key, and whether it can be pressed.
        let mut main: Option<(String, bool)> = None;
        let mut other: Option<(&'static str, Act)> = None;
        // Other ways to go on, before the last one.
        let mut ways: Vec<(String, Act)> = Vec::new();
        let best: Act = |t, w, cx| t.use_best_path(w, cx);
        match step {
            Step::Choose if self.paths.wanted.is_none() => {
                text.push(
                    "First find the value in Scan and select its address, or select an entry of the table.".into(),
                );
                main = Some(("Go to Scan".into(), true));
            }
            Step::Choose => {
                text.push(
                    "Stopar looks for ways from the program to this address. The address changes when the game is \
                     restarted, a good path does not."
                        .into(),
                );
                if self.paths.wanted.as_ref().is_some_and(|w| w.last.is_none()) {
                    text.push(
                        "With too many paths, find what accesses the value first (F5). The instruction knows the last \
                         offset."
                            .into(),
                    );
                }
                main = Some(("Find paths".into(), running));
                if self.paths.form && self.paths.info.is_some() {
                    other = Some(("Back", |t, w, cx| {
                        t.paths.form = false;
                        t.focus_paths(w, cx);
                    }));
                }
            }
            Step::Searching => {}
            Step::Nothing => {
                let o = info.map(|i| i.options.clone()).unwrap_or_default();
                let place = match &o.modules {
                    PathModules::Main => format!("that start in {file}"),
                    PathModules::Game => "that start in any module of the game".into(),
                    PathModules::All => "that start in any module".into(),
                    PathModules::Named(name) => format!("that start in {name}"),
                };
                text.push(format!(
                    "No path leads to this address, among those {place} and have at most {} up to {:X}.",
                    plural(o.depth as u64, "offset"),
                    o.max_offset
                ));
                text.push(match self.paths.info.as_ref().is_some_and(|i| i.automatic) {
                    true => "Longer paths may help. The value may also be a copy that the game makes only to show it: \
                             look for another address with the same value."
                        .into(),
                    false => "Try more or larger offsets, negative ones, or other modules.".into(),
                });
                main = Some(("Search deeper".into(), running));
                other = Some(("Change settings", |t, w, cx| t.change_settings(w, cx)));
            }
            Step::Narrow(all) => {
                let o = info.map(|i| i.options.clone()).unwrap_or_default();
                text.push(too_wide(&o, info.map_or(0, |i| i.found), &file));
                text.push(match o.last {
                    None => "Make the search smaller. An instruction that writes the value helps most, because it \
                             knows the last offset."
                        .into(),
                    Some(_) => "Make the search smaller:".into(),
                });
                ways = all
                    .iter()
                    .map(|(way, options)| -> (String, Act) {
                        match way {
                            Narrowing::NotNegative => {
                                ("Without negative offsets".into(), |t, w, cx| t.narrow(Narrowing::NotNegative, w, cx))
                            }
                            Narrowing::GameModules => {
                                ("Only modules of the game".into(), |t, w, cx| t.narrow(Narrowing::GameModules, w, cx))
                            }
                            Narrowing::MainModule => {
                                (format!("Only {file}"), |t, w, cx| t.narrow(Narrowing::MainModule, w, cx))
                            }
                            Narrowing::FewerOffsets => {
                                (format!("At most {}", plural(options.depth as u64, "offset")), |t, w, cx| {
                                    t.narrow(Narrowing::FewerOffsets, w, cx)
                                })
                            }
                        }
                    })
                    .collect();
                main = Some((ways.remove(0).0, running));
                if o.last.is_none() {
                    ways.push(("Find what writes the value".into(), |t, w, cx| t.find_last_offset(w, cx)));
                }
                other = Some(("Keep these, I will restart", |t, _, cx| t.will_restart(cx)));
            }
            Step::Restart => {
                let left = info.map_or(0, |i| i.left);
                text.push(match restarts {
                    0 if left == 1 => format!(
                        "This path leads to {name} now, but maybe only by chance. Restart the game to see whether it \
                         lasts. Stopar notices the new process and asks for the new address."
                    ),
                    0 => format!(
                        "These paths lead to {name} now, but many only by chance. Restart the game to see which last. \
                         Stopar notices the new process and asks for the new address."
                    ),
                    _ if self.same_place() => format!(
                        "The game put {name} at the same address again, so this restart proves little. Restart once \
                         more, and load another save or level if you can."
                    ),
                    _ if left > MANY => "Still too many to choose from. Each restart removes more of them; so does a \
                                         new search with fewer or smaller offsets."
                        .into(),
                    _ if trusted => format!(
                        "{} led to {name} after {} restarts. The first one is the shortest and the best choice.",
                        plural(left, "path"),
                        if restarts == 2 { "both".to_owned() } else { format!("all {restarts}") }
                    ),
                    _ => "Restart once more to drop unstable paths. Stopar notices the new process and asks for the \
                          new address."
                        .into(),
                });
                if trusted {
                    main = Some(("Use the best path".into(), true));
                    other = Some(("I will restart the game again", |t, _, cx| t.will_restart(cx)));
                } else {
                    main = Some(("I will restart the game".into(), running));
                    other = Some(("Use the best path", best));
                }
            }
            Step::Quit => {
                text.push(format!(
                    "Quit the game completely and start it again. Stopar can stay open, it waits for {file}."
                ));
                main = Some(("Waiting for the game to quit".into(), false));
                other = Some(("Not now", |t, w, cx| {
                    t.paths.restarting = false;
                    t.focus_paths(w, cx);
                }));
            }
            Step::Start => {
                text.push(format!("The game has ended. Start it again; Stopar looks for {file}."));
                main = Some(("Waiting for the game to start".into(), false));
                other = Some(("Choose the process myself", |t, w, cx| t.open_picker(w, cx)));
            }
            Step::Attach(details) => {
                text.push(format!("{} runs again. Load the game first, so that {name} exists.", details.file));
                main = Some((format!("Attach to process {}", details.pid), true));
                other = Some(("Choose another process", |t, w, cx| t.open_picker(w, cx)));
            }
            Step::Find(count) => {
                value = *count != Some(0);
                match count {
                    None => {
                        text.push(format!("Enter the value {name} has in the game now."));
                        main = Some(("Search".into(), true));
                    }
                    Some(0) => {
                        text.push("No address holds that value. It may have changed meanwhile.".into());
                        main = Some(("Start this search again".into(), true));
                    }
                    Some(1) => {
                        text.push("One address is left. Select it on the right and press Enter.".into());
                        main = Some(("Search again".into(), true));
                        other = Some(("Use the selected address", |t, w, cx| t.use_selected_address(w, cx)));
                    }
                    Some(n) if *n <= 20 && self.none_reached() => {
                        text.push(format!(
                            "No path leads to any of these {n} addresses, so probably none lasted. Select the right \
                             one and use it; Stopar then offers a deeper search."
                        ));
                        main = Some(("Search again".into(), true));
                        other = Some(("Use the selected address", |t, w, cx| t.use_selected_address(w, cx)));
                    }
                    Some(n) => {
                        text.push(format!(
                            "{} addresses hold it. Change {name} in the game, for example by taking damage, and enter \
                             the new value.",
                            thousands(*n)
                        ));
                        main = Some(("Search again".into(), true));
                        other = Some(("Use the selected address", |t, w, cx| t.use_selected_address(w, cx)));
                    }
                }
            }
            Step::Use(s) => {
                value = true;
                let lead = |n: u64| match n {
                    0 => "No path leads".to_owned(),
                    1 => "1 path leads".into(),
                    n => format!("{} paths lead", thousands(n)),
                };
                let chosen = self.chosen(*s);
                text.push(match chosen {
                    Some((addr, paths)) if addr != s.addr => format!(
                        "You have selected {addr:X}. {} there, but {} to {:X}, which is more likely {name}.",
                        lead(paths),
                        lead(s.paths),
                        s.addr
                    ),
                    _ => format!(
                        "{} to {:X}, which holds this value. That is most likely {name}.",
                        lead(s.paths),
                        s.addr
                    ),
                });
                text.push("If you are not sure, change it in the game and search for the new value.".into());
                main = Some(match chosen {
                    Some((addr, _)) => (format!("Use {addr:X}"), true),
                    None => ("Use the selected address".into(), false),
                });
                other = Some(("Search again", |t, w, cx| t.scan_again(w, cx)));
            }
            Step::Missed(addr) => {
                let left = info.map_or(0, |i| i.left);
                text.push(match left {
                    1 => format!("The path does not lead to {addr:X}. Nothing was removed."),
                    n => format!("None of the {} paths leads to {addr:X}. Nothing was removed.", thousands(n)),
                });
                text.push(format!(
                    "It may be another copy of {name}: choose an address that some paths lead to. If you are sure of \
                     it, no path lasted, and a deeper search has to start from here."
                ));
                main = Some(("Choose another address".into(), true));
                other = Some(("Search deeper from here", |t, w, cx| {
                    if let Step::Missed(addr) = t.path_step() {
                        t.search_deeper(Some(addr), w, cx);
                    }
                }));
            }
        }
        let field = value.then(|| {
            let state = &self.paths.value;
            let focused = state.read(cx).focus_handle(cx).is_focused(window);
            let input = Input::new(state).appearance(false).aria_label("Value now").font_family(MONO);
            column()
                .key_context("Form")
                .gap(px(5.))
                .child(
                    row()
                        .gap(px(8.))
                        .text_size(px(12.))
                        .text_color(rgb(TEXT_2))
                        .child(line(format!("{name} now")).flex_1())
                        .children(info.map(|i| div().text_color(rgb(TEXT_3)).child(i.kind.to_string()))),
                )
                .child(input_frame(focused).child(input.text_size(px(12.)).p_0()))
        });
        let main = if let JobState::Running { progress, .. } = &self.job {
            let label = match (step, done_step(info)) {
                (Step::Searching, true) => "Checking paths",
                (Step::Searching, false) => "Looking for paths",
                _ => "Searching",
            };
            div()
                .relative()
                .flex()
                .rounded(px(5.))
                .overflow_hidden()
                .child(div().absolute().left_0().top_0().bottom_0().w(relative(*progress)).bg(rgb(0x2c4a5e)))
                .child(
                    Button::new("cancel-paths", label)
                        .keys("Esc")
                        .tab(tab)
                        .build(cx.listener(|this, _, window, cx| this.run_simple(Command::CancelJob, window, cx)))
                        .flex_1()
                        .bg(transparent()),
                )
        } else {
            div().flex().children(main.map(|(label, enabled)| {
                let button = Button::new("continue", label).primary().enabled(enabled).tab(tab);
                let button = if enabled { button.keys("Enter") } else { button };
                // The label may contain a long name.
                button
                    .build(cx.listener(|this, _, window, cx| {
                        this.continue_paths(window, cx);
                    }))
                    .flex_1()
                    .overflow_hidden()
            }))
        };
        let others = ways.into_iter().chain(other.map(|(label, act)| (label.to_owned(), act)));
        let others: Vec<Div> = others
            .filter(|_| !self.busy())
            .enumerate()
            .map(|(i, (label, act))| {
                div().flex().child(
                    Button::new(ALTERNATIVES[i], label)
                        .tab(tab)
                        .build(cx.listener(move |this, _, window, cx| {
                            act(this, window, cx);
                            cx.notify();
                        }))
                        .flex_1()
                        .overflow_hidden(),
                )
            })
            .collect();
        column()
            .flex_shrink_0()
            .p(px(12.))
            .gap(px(10.))
            .border_t_1()
            .border_color(rgb(LINE))
            .children(text.into_iter().map(|t| div().text_color(rgb(TEXT_2)).child(t)))
            .children(field)
            .child(column().gap(px(8.)).child(main).children(others))
    }

    /// All results are loaded, and none of them is at the end of a path.
    fn none_reached(&self) -> bool {
        self.rows.1.len() == self.results.count && self.rows.1.iter().all(|r| r.paths == Some(0))
    }

    /// The last restart put the value where it was before.
    fn same_place(&self) -> bool {
        let Some(info) = &self.paths.info else { return false };
        let [.., before, last] = &info.rounds[..] else { return false };
        before.address == last.address
    }

    fn use_selected_address(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.row_at(self.results.cursor).map(|r| r.addr) {
            Some(addr) => self.compare_paths(addr, window, cx),
            None => self.warn("Select an address on the right first.", cx),
        }
    }

    /// Results of the scan after a restart, to choose the right address from.
    fn candidates_panel(&mut self, step: &Step, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let count = self.results.count;
        let name = self.paths.info.as_ref().map(|i| i.name.clone()).unwrap_or_default();
        let head = panel_head("Addresses")
            .child(div().text_color(rgb(TEXT_2)).child(thousands(count as u64)))
            .when(count > 0, |this| this.child(line("choose the one that is right").text_color(rgb(TEXT_3))))
            .child(space())
            .child(
                Button::new("use-address", format!("This is {name}"))
                    .small()
                    .enabled(count > 0 && !self.busy())
                    .tab(self.tab())
                    .build(cx.listener(|this, _, window, cx| this.use_selected_address(window, cx))),
            );
        if count == 0 {
            return panel().child(head).child(explain(["Nothing holds this value.".into(), String::new()]));
        }
        let suggested = if let Step::Use(s) = step { Some(s.addr) } else { None };
        let has_previous = self.info.as_ref().is_some_and(|i| i.steps.len() > 1);
        let right = |width: f32| div().w(px(width)).flex_shrink_0().text_right();
        let header = table_head()
            .child(div().w(px(132.)).flex_shrink_0().child("Address"))
            .child(right(100.).child("Value"))
            .when(has_previous, |this| this.child(right(100.).child("Previous")))
            .child(right(90.).child("Paths lead here"))
            .child(div().flex_1().pl(px(12.)).child("Region"));
        let focused = self.results.focus.is_focused(window);
        let rows = self
            .results
            .visible()
            .map(|index| {
                let selected = self.results.selected().contains(&index);
                let frame = table_row(("candidate", index), selected, index == self.results.cursor, focused);
                let Some(row) = self.row_at(index) else { return frame.into_any_element() };
                let now = row.current.as_ref().map(|v| short(&v.to_string()));
                let paths = row.paths.unwrap_or(0);
                let color = match () {
                    _ if suggested == Some(row.addr) => OK,
                    _ if paths > 0 => TEXT,
                    _ => TEXT_3,
                };
                let value = |text: String, width: f32| mono(text).w(px(width)).flex_shrink_0().text_right();
                frame
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        this.results.focus.focus(window, cx);
                        this.results.select(index, false);
                        this.paths.pick.by_user();
                        if event.click_count() == 2 {
                            this.use_selected_address(window, cx);
                        }
                        this.refresh();
                        cx.notify();
                    }))
                    .child(
                        match &row.place.module {
                            Some((module, offset)) => static_address(module, *offset),
                            None => address(row.addr),
                        }
                        .w(px(132.))
                        .flex_shrink_0()
                        .overflow_hidden(),
                    )
                    .child(value(now.unwrap_or("??".into()), 100.))
                    .when(has_previous, |this| {
                        let previous = row.previous.as_ref().map(Value::to_string).unwrap_or_default();
                        this.child(value(short(&previous), 100.).text_color(rgb(TEXT_2)))
                    })
                    .child(value(thousands(paths), 90.).text_color(rgb(color)))
                    .child(line(region(row)).flex_1().pl(px(12.)).text_color(rgb(TEXT_3)))
                    .into_any_element()
            })
            .collect();
        let list = self.list_body(Which::Results, rows, cx);
        panel().child(head).child(header).child(list)
    }

    fn paths_panel(&mut self, step: &Step, narrow: bool, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let info = self.paths.info.clone().filter(|_| !self.paths.form);
        let has = info.as_ref().is_some_and(|i| i.found > 0);
        let tab = self.tab();
        let head = panel_head("Paths")
            .children(info.as_ref().filter(|_| has).map(|i| div().text_color(rgb(TEXT_2)).child(thousands(i.left))))
            .when(has, |this| {
                let order = if self.paths.restarts() > 0 { "most stable first" } else { "shortest first" };
                this.child(div().text_color(rgb(TEXT_3)).child(order))
            })
            .child(space())
            .child(
                Button::new("add-path", "Add to table")
                    .small()
                    .enabled(self.paths.list.count > 0)
                    .tab(tab)
                    .build(cx.listener(|this, _, window, cx| this.add_path(window, cx))),
            );
        let Some(info) = info.filter(|_| has) else {
            let lines = match step {
                Step::Searching => ["Looking for pointers.", "The game keeps running."],
                Step::Nothing => ["Nothing was found.", "The panel on the left says what to change."],
                _ => [
                    "A pointer path finds a value after every restart.",
                    "Games put values at a new address each time they start. A path begins at a place in the program \
                     that never moves and follows pointers from there: game.exe+10 → +38 → +1A0. A table with such a \
                     path works tomorrow and on other computers.",
                ],
            };
            return panel().child(head).child(explain(lines.map(str::to_owned)));
        };
        let bar = self.path_filter_bar(&info, window, cx);
        // As many columns as the longest path in sight, but at least those of the design.
        let longest = self.paths.rows.1.iter().map(|r| r.offsets.len()).max().unwrap_or(0);
        let columns = longest.clamp(if narrow { 4 } else { 5 }, MAX_DEPTH);
        let width = if columns > 6 || narrow && columns > 4 { 44. } else { 52. };
        let base = if narrow { 128. } else { 140. };
        let cell = |width: f32| div().w(px(width)).flex_shrink_0();
        let header = table_head()
            .child(cell(base).child("Base"))
            .children(
                (1..=columns)
                    .map(|n| cell(width).child(if width < 50. { n.to_string() } else { format!("Offset {n}") })),
            )
            .child(cell(60.).text_right().child("Stable"))
            .child(cell(110.).pl(px(12.)).child("Points to"))
            .child(div().flex_1().child("Value"));
        let focused = self.paths.list.focus.is_focused(window);
        let target = info.rounds.last().map(|r| r.address).filter(|_| info.stage == PathStage::Checked);
        let rows = self
            .paths
            .list
            .visible()
            .map(|index| self.path_row(index, columns, (base, width), target, focused, cx))
            .collect();
        let body = if self.paths.list.count == 0 {
            let filtering = info.filter.is_some_and(|f| f.running);
            explain([if filtering { String::new() } else { "No path matches the filter.".into() }, String::new()])
                .into_any_element()
        } else {
            self.list_body(Which::Paths, rows, cx)
        };
        panel().child(head).child(bar).child(header).child(body)
    }

    fn path_row(
        &self,
        index: usize,
        columns: usize,
        (base, width): (f32, f32),
        target: Option<u64>,
        focused: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let list = &self.paths.list;
        let selected = list.selected().contains(&index);
        let frame = table_row(("path", index), selected, index == list.cursor, focused);
        let Some(row) = self.paths.row(index) else { return frame.into_any_element() };
        let running = self.status.as_ref().is_some_and(|s| s.running);
        let (stable, color) = match (row.restarts, row.survived) {
            (0, _) => ("–".to_owned(), TEXT_3),
            (all, n) if all == n => ("100 %".into(), TEXT),
            (all, n) => (format!("{} %", n * 100 / all), TEXT_2),
        };
        let (place, value, value_color) = match (row.end(), &row.value) {
            _ if !running => (mono(""), String::new(), TEXT_3),
            (Some(addr), Some(value)) => {
                // It leads somewhere else than right after the last check.
                let strayed = target.is_some_and(|t| t != addr);
                (address(addr), short(value), if strayed { CHANGED } else { TEXT })
            }
            (Some(addr), None) => (address(addr), "Unreadable".into(), ERROR),
            _ => (mono("broken").text_color(rgb(ERROR)), String::new(), TEXT_3),
        };
        let offsets = (0..columns).map(|n| {
            let text = row.offsets.get(n).map(|o| signed(*o)).unwrap_or_default();
            mono(text).w(px(width)).flex_shrink_0()
        });
        frame
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                this.paths.list.focus.focus(window, cx);
                this.paths.list.select(index, event.modifiers().shift);
                if event.click_count() == 2 {
                    this.add_path(window, cx);
                }
                this.refresh();
                cx.notify();
            }))
            .child(static_address(&row.module, row.offset).w(px(base)).flex_shrink_0().overflow_hidden())
            .children(offsets)
            .child(mono(stable).w(px(60.)).flex_shrink_0().text_right().text_color(rgb(color)))
            .child(div().w(px(110.)).pl(px(12.)).flex_shrink_0().overflow_hidden().child(place))
            .child(mono(value).flex_1().text_color(rgb(value_color)))
            .into_any_element()
    }

    fn path_filter_bar(&mut self, info: &PathsInfo, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let tab = self.tab();
        let focused = self.paths.filter.read(cx).focus_handle(cx).is_focused(window);
        let note = match info.filter {
            Some(f) if f.running => Some("Filtering".to_owned()),
            Some(f) if f.limited => Some(format!("First {} shown", thousands(f.found))),
            _ => None,
        };
        let number = |n: u64| div().text_color(rgb(TEXT_3)).child(thousands(n));
        let removed = info.found - info.left;
        row()
            .flex_shrink_0()
            .h(px(36.))
            .gap(px(14.))
            .pl(px(8.))
            .pr(px(12.))
            .border_b_1()
            .border_color(rgb(LINE))
            .whitespace_nowrap()
            .child(
                input_frame(focused)
                    .h(px(24.))
                    .flex_1()
                    .max_w(px(300.))
                    .text_size(px(12.))
                    .child(icon("list-filter").text_color(rgb(TEXT_3)))
                    .child(
                        Input::new(&self.paths.filter).appearance(false).aria_label("Filter").text_size(px(12.)).p_0(),
                    ),
            )
            .child(
                row()
                    .gap(px(7.))
                    .child(checkbox(
                        "short-paths",
                        "Up to 3 offsets",
                        self.paths.short,
                        true,
                        tab,
                        cx.listener(|this, _, _, cx| {
                            this.paths.short = !this.paths.short;
                            this.filter_paths(cx);
                        }),
                    ))
                    .child(number(info.up_to.get(SHORT).copied().unwrap_or(0))),
            )
            .child(
                row()
                    .gap(px(7.))
                    .child(checkbox(
                        "removed-paths",
                        "Show removed",
                        self.paths.removed && removed > 0,
                        removed > 0,
                        tab,
                        cx.listener(|this, _, _, cx| {
                            this.paths.removed = !this.paths.removed;
                            this.filter_paths(cx);
                        }),
                    ))
                    .child(number(removed)),
            )
            .children(note.map(|text| line(text).text_color(rgb(TEXT_3))))
    }

    /// The selected path step by step.
    fn chain_panel(&self, narrow: bool, _: &mut Context<Self>) -> Div {
        let row_now = self.paths.row(self.paths.list.cursor);
        let name = self.paths.info.as_ref().map(|i| i.name.clone()).unwrap_or_default();
        let head = panel_head("Selected path").child(space()).children(row_now.map(|r| {
            line(match (r.survived, r.restarts) {
                (_, 0) => "Not tested by a restart yet".to_owned(),
                (n, all) => format!("Led to {name} after {n} of {}", plural(all as u64, "restart")),
            })
            .text_color(rgb(TEXT_2))
        }));
        let running = self.status.as_ref().is_some_and(|s| s.running);
        let nodes = row_now.map(|r| {
            let last = r.offsets.len();
            let pad = if narrow { 7. } else { 10. };
            let node = |i: usize| {
                let at = r.through.get(i).filter(|_| running);
                let top = match i {
                    0 => format!("{}+{:X}", short_module(&r.module), r.offset),
                    _ => at.map_or("?".into(), |a| format!("{a:X}")),
                };
                let bottom = match r.through.get(i + 1).filter(|_| running) {
                    _ if i == last => format!("= {}", r.value.as_deref().filter(|_| running).map_or("?".into(), short)),
                    // What the pointer holds, before the offset is added.
                    Some(next) => format!("{:X}", next.wrapping_sub(r.offsets[i] as i64 as u64)),
                    None => "?".into(),
                };
                column()
                    .flex_shrink_0()
                    .px(px(pad))
                    .py(px(6.))
                    .border_1()
                    .border_color(rgb(if i == last { ACCENT } else { LINE_STRONG }))
                    .rounded(px(5.))
                    .bg(rgb(RAISED))
                    .child(mono(top).text_color(rgb(TEXT_2)))
                    .child(mono(bottom))
            };
            let hop = |i: usize| {
                let offset = signed(r.offsets[i]);
                let offset = if offset.starts_with('-') { offset } else { format!("+{offset}") };
                row()
                    .flex_shrink_0()
                    .gap(px(6.))
                    .child(mono(offset).text_color(rgb(TEXT_2)))
                    .child(icon("arrow-right").text_color(rgb(TEXT_3)))
            };
            let parts: Range<usize> = 0..last;
            let mut out: Vec<Div> = parts.flat_map(|i| [node(i), hop(i)]).collect();
            out.push(node(last));
            out
        });
        panel().flex_shrink_0().h(px(108.)).child(head).child(
            row()
                .id("chain")
                .flex_1()
                .px(px(12.))
                .gap(px(if narrow { 6. } else { 10. }))
                .overflow_x_scroll()
                .children(nodes.into_iter().flatten()),
        )
    }
}

/// Why a search found more paths than Stopar keeps.
fn too_wide(options: &PathOptions, found: u64, file: &str) -> String {
    let from = match &options.modules {
        PathModules::Main => file.to_owned(),
        PathModules::Game => "all modules of the game".into(),
        PathModules::All => "all modules, also those of the system".into(),
        PathModules::Named(name) => name.clone(),
    };
    let sign = if options.negative { "±" } else { "" };
    format!(
        "The settings are too wide, so Stopar stopped at {}: up to {} up to {sign}{:X}, from {from}. Most of them lead \
         here only by chance.",
        plural(found, "path"),
        plural(options.depth as u64, "offset"),
        options.max_offset
    )
}

fn done_step(info: Option<&PathsInfo>) -> bool {
    info.is_some_and(|i| i.stage == PathStage::FindAgain)
}

fn note(text: &'static str) -> Div {
    div().text_size(px(12.)).text_color(rgb(TEXT_3)).child(text)
}

/// Text in place of a list.
fn explain(lines: [String; 2]) -> Div {
    let [first, second] = lines;
    column()
        .flex_1()
        .min_h_0()
        .p(px(24.))
        .gap(px(6.))
        .child(div().font_weight(FontWeight::MEDIUM).child(first))
        .child(div().max_w(px(520.)).text_color(rgb(TEXT_2)).child(second))
}

pub fn signed(offset: i32) -> String {
    if offset < 0 { format!("-{:X}", offset.unsigned_abs()) } else { format!("{offset:X}") }
}

fn plural(count: u64, what: &str) -> String {
    format!("{} {what}{}", thousands(count), if count == 1 { "" } else { "s" })
}

fn rounded(number: u64) -> String {
    match number as f64 {
        n if n >= 1e6 => format!("{:.1} M", n / 1e6),
        _ => thousands(number),
    }
}

#[cfg(test)]
mod tests {
    use super::{PathModules, PathOptions, Pick, Suggestion, plural, rounded, signed, too_wide};

    #[test]
    fn the_suggested_address_is_selected_until_the_user_selects_another() {
        let first = Suggestion { addr: 0x1000, paths: 28, row: Some(2) };
        let mut pick = Pick::default();
        assert_eq!(pick.follow(1, None), None);
        // It comes later than the results, and is selected only once, so that the list can be scrolled.
        assert_eq!((pick.follow(1, Some(first)), pick.follow(1, Some(first))), (Some(2), None));
        assert_eq!(pick.chosen(first, Some((0x500, 0))), Some((0x1000, 28)));
        // Both buttons are about the row of the user, also while it is not loaded.
        pick.by_user();
        assert_eq!(pick.chosen(first, Some((0x500, 0))), Some((0x500, 0)));
        assert_eq!(pick.chosen(first, None), None);
        let better = Suggestion { addr: 0x2000, paths: 30, row: Some(4) };
        assert_eq!(pick.follow(1, Some(better)), None);
        // Other results start again, also when the user was first.
        assert_eq!(pick.follow(2, Some(better)), Some(4));
        assert_eq!(pick.chosen(better, None), Some((0x2000, 30)));
        let mut early = Pick::default();
        assert_eq!(early.follow(3, None), None);
        early.by_user();
        assert_eq!(early.follow(3, Some(first)), None);
        // A filter may leave it out.
        assert_eq!(Pick::default().follow(1, Some(Suggestion { row: None, ..first })), None);
    }

    #[test]
    fn the_guide_says_what_was_too_wide() {
        let options = PathOptions { negative: true, modules: PathModules::All, ..PathOptions::default() };
        let text = too_wide(&options, 5_000_000, "game.exe");
        assert!(text.contains("5,000,000 paths: up to 5 offsets up to ±1000, from all modules, also"), "{text}");
        let text = too_wide(&PathOptions::default(), 1, "game.exe");
        assert!(text.contains("1 path: up to 5 offsets up to 1000, from game.exe."), "{text}");
    }

    #[test]
    fn numbers_are_readable() {
        assert_eq!((signed(-0x30), signed(0x1a0), signed(0)), ("-30".into(), "1A0".into(), "0".into()));
        assert_eq!((plural(1, "path"), plural(1200, "path")), ("1 path".into(), "1,200 paths".into()));
        assert_eq!((rounded(9_812_345), rounded(81_234)), ("9.8 M".into(), "81,234".into()));
    }
}
