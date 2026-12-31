//! What writes to an address or accesses it, the registers of the last hit, and the way from there to a
//! pointer scan.

use crate::{
    code::{place_text, short_text},
    list::ListView,
    pointers::{Wanted, signed},
    results::Which,
    theme::*,
    widgets::*,
    window::{Main, MenuOf},
};
use gpui_kit::{prelude::*, *};
use std::collections::HashMap;
use stopar_app::{Command, ValueKind, WatchInfo, WatchRow, WatchState, Watching, core::Kind};

pub struct Hits {
    pub list: ListView,
    pub all: Vec<WatchInfo>,
    /// Types of the values, by search.
    kinds: HashMap<u32, ValueKind>,
    /// The search that is shown.
    shown: Option<u32>,
    /// The selected instruction. Rows change places when their counts do.
    selected: Option<(Option<u64>, u64)>,
    /// The first instruction that is found is shown at once.
    follow: bool,
}

fn identity(row: &WatchRow) -> (Option<u64>, u64) {
    (row.addr, if row.addr.is_some() { 0 } else { row.next })
}

impl Hits {
    pub fn new(cx: &mut App) -> Self {
        Self {
            list: ListView::new(ROW, cx),
            all: Vec::new(),
            kinds: HashMap::new(),
            shown: None,
            selected: None,
            follow: false,
        }
    }

    pub fn reset(&mut self) {
        self.all.clear();
        self.kinds.clear();
        (self.shown, self.selected, self.follow) = (None, None, false);
        self.list.set_count(0);
        self.list.reset();
    }

    pub fn started(&mut self, id: u32, kind: ValueKind) {
        self.kinds.insert(id, kind);
        (self.shown, self.selected, self.follow) = (Some(id), None, true);
        self.list.reset();
    }

    pub fn show(&mut self, index: usize) {
        self.shown = self.all.get(index).map(|w| w.id);
        self.selected = None;
        self.list.reset();
        self.place();
    }

    pub fn current(&self) -> Option<&WatchInfo> {
        self.all.iter().find(|w| Some(w.id) == self.shown).or(self.all.last())
    }

    pub fn position(&self) -> usize {
        let shown = self.current().map(|w| w.id);
        self.all.iter().position(|w| Some(w.id) == shown).unwrap_or(0)
    }

    /// Finds the selected instruction again.
    fn place(&mut self) {
        let Some(info) = self.current() else {
            self.list.set_count(0);
            return;
        };
        let count = info.rows.len();
        let at = info.rows.iter().position(|r| Some(identity(r)) == self.selected);
        let first = info.rows.first().map(identity);
        self.list.set_count(count);
        match at {
            Some(at) if at != self.list.cursor => self.list.select(at, false),
            Some(_) => {}
            None => {
                self.selected = first;
                self.list.select(0, false);
            }
        }
    }

    /// Returns whether anything changed, and the first instruction of a new search.
    pub fn accept(&mut self, all: Vec<WatchInfo>) -> (bool, Option<u64>) {
        if self.all == all {
            return (false, None);
        }
        self.all = all;
        self.place();
        let first = self.current().filter(|_| self.follow).and_then(|w| Some(w.rows.first()?.line.addr));
        self.follow &= first.is_none();
        (true, first)
    }

    /// The cursor of the list was moved.
    pub fn moved(&mut self) {
        self.follow = false;
        self.selected = self.current().and_then(|w| w.rows.get(self.list.cursor)).map(identity);
    }
}

pub fn title(info: &WatchInfo) -> String {
    format!("{} {}", if info.access == Watching::Write { "Writes to" } else { "Accesses to" }, info.name)
}

impl Main {
    pub fn current_hit(&self) -> Option<&WatchRow> {
        let info = self.memory.hits.current()?;
        info.rows.get(self.memory.hits.list.cursor)
    }

    /// Shows the selected instruction in the disassembly.
    pub fn open_hit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(addr) = self.current_hit().map(|r| r.line.addr) {
            self.show_code(addr, window, cx);
        }
    }

    pub fn stop_watch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(info) = self.memory.hits.current() else { return };
        let (id, running) = (info.id, info.state == WatchState::Running);
        self.run_simple(if running { Command::StopWatch { id } } else { Command::ForgetWatch { id } }, window, cx);
    }

    /// The value of a search with the offset of the selected instruction.
    pub fn wanted_from_hit(&self) -> Option<Wanted> {
        let info = self.memory.hits.current()?;
        let last = self.current_hit()?.last.as_ref().ok()?.offset;
        let kind = self.memory.hits.kinds.get(&info.id).copied().unwrap_or(ValueKind::Number(Kind::Bytes4));
        let source = self.current_hit().map(|r| short_text(&r.line));
        // Without a name in the table it is called by its address, which a restart changes.
        let name = if info.name == format!("{:X}", info.addr) { "Value".to_owned() } else { info.name.clone() };
        Some(Wanted { addr: info.addr, kind, name, options: None, last: Some(last), source })
    }

    /// Finds pointer paths that end the way the instruction says.
    pub fn paths_from_hit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.wanted_from_hit() {
            Some(wanted) => self.paths_to(wanted, window, cx),
            None => {
                let reason = self.current_hit().and_then(|r| r.last.as_ref().err().copied());
                self.warn(reason.unwrap_or("Find what accesses the value first."), cx);
            }
        }
    }

    pub fn hits_panel(&mut self, narrow: bool, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let tab = self.tab();
        let Some(info) = self.memory.hits.current().cloned() else {
            let line = |keys: &'static str, text: &'static str| row().gap(px(8.)).child(kbd(keys)).child(text);
            // An open script leaves less room.
            let short = self.script.key.is_some();
            return panel().child(panel_head("What writes and accesses")).child(
                column()
                    .p(px(12.))
                    .gap(px(10.))
                    .text_color(rgb(TEXT_2))
                    .child(if short {
                        "Select a value or its bytes."
                    } else {
                        "Select a value in Scan, in the address table, or its bytes in the memory below."
                    })
                    .child(line("F6", "Find what writes to it"))
                    .child(line("F5", "Find what accesses it"))
                    .when(!short, |this| {
                        this.child(
                            "The game runs on. Stopar lists the instructions that work with the value, which lead to \
                             the code and to a pointer that lasts.",
                        )
                    }),
            );
        };
        let running = info.state == WatchState::Running;
        let title = match self.memory.hits.all.len() {
            1 => line(title(&info)).font_weight(FontWeight::SEMIBOLD).into_any_element(),
            _ => self.menu_button("watches", title(&info), MenuOf::Watches, cx).ml(px(-8.)).into_any_element(),
        };
        let hits = if info.hits == 1 { "1 hit".to_owned() } else { format!("{} hits", thousands(info.hits)) };
        let head = panel_bar()
            .child(title)
            .child(div().flex_shrink_0().text_color(rgb(TEXT_2)).child(hits))
            .child(space())
            .child(
                Button::new("stop-watch", if running { "Stop" } else { "Remove" })
                    .small()
                    .tab(tab)
                    .build(cx.listener(|this, _, window, cx| this.stop_watch(window, cx))),
            );
        let (place, count) = if narrow { (62., 40.) } else { (110., 58.) };
        let header = table_head()
            .when(narrow, |this| this.gap(px(8.)))
            .child(div().w(px(place)).flex_shrink_0().child("Address"))
            .child(div().flex_1().child("Instruction"))
            .child(div().w(px(count)).flex_shrink_0().text_right().child("Hits"));
        let focused = self.memory.hits.list.focus.is_focused(window);
        let cursor = self.memory.hits.list.cursor;
        let rows: Vec<AnyElement> = self
            .memory
            .hits
            .list
            .visible()
            .filter_map(|i| {
                let hit = info.rows.get(i)?;
                let selected = i == cursor;
                let place_ = match (&hit.line.module, narrow) {
                    (Some((_, offset)), true) => format!("+{offset:X}"),
                    (module, _) => place_text(hit.line.addr, module.as_ref()),
                };
                let text = match hit.addr {
                    Some(_) => mono(short_text(&hit.line)).when(hit.uncertain, |t| t.text_color(rgb(CHANGED))),
                    None => line("not known, just before this").text_color(rgb(CHANGED)),
                };
                let row = table_row(("hit", i), selected, selected, focused)
                    .when(narrow, |this| this.gap(px(8.)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.memory.hits.list.focus.focus(window, cx);
                        this.memory.hits.list.select(i, false);
                        this.memory.hits.moved();
                        this.open_hit(window, cx);
                        cx.notify();
                    }))
                    .child(mono(place_).w(px(place)).flex_shrink_0().text_color(rgb(TEXT_2)))
                    .child(text.flex_1())
                    .child(mono(thousands(hit.count)).w(px(count)).flex_shrink_0().text_right());
                Some(row.into_any_element())
            })
            .collect();
        let waiting = info.rows.is_empty().then(|| match info.state {
            WatchState::Running if info.access == Watching::Write => {
                format!("Nothing has written to {} yet. Make it change in the game.", info.name)
            }
            WatchState::Running => format!("Nothing has used {} yet. Go on in the game.", info.name),
            WatchState::Stopped => "Nothing was found before the search was stopped.".into(),
            WatchState::Ended => "The game ended before anything was found.".into(),
        });
        // The list is there even when it is empty, because it has the focus.
        let body =
            div().relative().flex().flex_1().min_h_0().child(self.list_body(Which::Hits, rows, cx)).children(
                waiting.map(|text| div().absolute().inset_0().p(px(12.)).text_color(rgb(TEXT_2)).child(text)),
            );
        let selected = self.current_hit();
        let mut notes: Vec<(u32, String)> = Vec::new();
        if info.state == WatchState::Ended && !info.rows.is_empty() {
            notes.push((TEXT_2, "The game has ended. The addresses are from its last run.".into()));
        }
        if info.incomplete {
            let share = info.share * 100.;
            let share = if share < 1. { "less than 1".to_owned() } else { format!("{share:.0}") };
            notes.push((
                CHANGED,
                format!(
                    "There are too many hits to count them all. Stopar watched {share}\u{a0}% of the time, so that the \
                     game keeps its speed."
                ),
            ));
        }
        if info.others > 0 {
            notes
                .push((CHANGED, format!("{} hits come from more instructions than fit here.", thousands(info.others))));
        }
        match selected {
            Some(hit) if hit.addr.is_none() => notes.push((
                CHANGED,
                format!(
                    "The processor reports only what comes after the access. No instruction before {:X} explains it, \
                     so it came from elsewhere, for example by a jump.",
                    hit.next
                ),
            )),
            Some(hit) if hit.uncertain => notes.push((
                CHANGED,
                "The selected instruction is the most likely one, but the bytes before the reported address can be \
                 read in other ways too."
                    .into(),
            )),
            _ => {}
        }
        let notes = (!notes.is_empty()).then(|| {
            column().flex_shrink_0().p(px(12.)).gap(px(6.)).border_t_1().border_color(rgb(LINE)).children(
                notes.into_iter().map(|(color, text)| div().text_size(px(12.)).text_color(rgb(color)).child(text)),
            )
        });
        panel().child(head).child(header).child(body).children(notes)
    }

    pub fn registers_panel(&mut self, narrow: bool, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let tab = self.tab();
        let _ = window;
        let Some(hit) = self.current_hit().cloned() else {
            let head = match self.script.key.is_some() {
                true => {
                    panel_bar().child(self.side_tab("Registers", false, cx)).child(self.side_tab("Script", true, cx))
                }
                false => panel_head("Registers"),
            };
            return panel().child(head).child(
                div().p(px(12.)).text_color(rgb(TEXT_2)).child("They are shown for the last hit of an instruction."),
            );
        };
        let open = self.script.key.is_some();
        let head = match open && narrow {
            true => panel_bar().child(self.side_tab("Registers", false, cx)).child(self.side_tab("Script", true, cx)),
            false => panel_head("Registers"),
        };
        let head = head
            .when(!narrow, |this| this.child(line("after the last hit").text_color(rgb(TEXT_3))))
            .child(space())
            .child(line(format!("thread {}", hit.thread)).flex_shrink_0().text_color(rgb(TEXT_3)));
        let base = hit.last.as_ref().ok().map(|l| l.register.clone());
        let cell = |(i, (name, value)): (usize, &(String, u64))| {
            let value = *value;
            let color = match () {
                _ if base.as_ref() == Some(name) => ACCENT,
                _ if value == 0 => TEXT_3,
                _ => TEXT,
            };
            row()
                .id(("register", i))
                .flex_1()
                .flex_basis(px(0.))
                .min_w_0()
                .gap(px(8.))
                .h(px(if narrow { 19. } else { 23. }))
                .rounded(px(3.))
                .hover(|s| s.bg(rgb(HOVER)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if value > 0xffff {
                        this.show_bytes(value, 1, cx);
                    }
                }))
                .child(mono(name.clone()).w(px(28.)).flex_shrink_0().text_color(rgb(TEXT_3)))
                .child(mono(format!("{value:X}")).text_color(rgb(color)))
        };
        let cells: Vec<_> = hit.registers.iter().enumerate().map(cell).collect();
        let mut rows: Vec<Div> = Vec::new();
        let columns = if narrow { 1 } else { 2 };
        let mut cells = cells.into_iter().peekable();
        while cells.peek().is_some() {
            let some: Vec<_> = cells.by_ref().take(columns).collect();
            let missing = columns - some.len();
            rows.push(row().gap(px(8.)).children(some).children((0..missing).map(|_| div().flex_1())));
        }
        let name = self.memory.hits.current().map(|w| w.name.clone()).unwrap_or_default();
        let foot = column().flex_shrink_0().p(px(12.)).gap(px(8.)).border_t_1().border_color(rgb(LINE));
        let foot = match &hit.last {
            Ok(last) => foot
                .child(div().text_color(rgb(TEXT_2)).child(match last.offset {
                    0 => format!("The address in {} is that of {name} itself.", last.register),
                    offset => format!(
                        "{name} lies {} behind the address in {}. A pointer path to it ends with this offset.",
                        signed(offset),
                        last.register
                    ),
                }))
                .child(
                    div().flex().child(
                        Button::new("paths-from-hit", format!("Find paths ending with {}", signed(last.offset)))
                            .primary()
                            .keys("Ctrl B")
                            .enabled(!self.busy() && self.status.as_ref().is_some_and(|s| s.running))
                            .tab(tab)
                            .build(cx.listener(|this, _, window, cx| this.paths_from_hit(window, cx)))
                            .flex_1(),
                    ),
                ),
            Err(reason) => foot.child(div().text_size(px(12.)).text_color(rgb(TEXT_2)).child(*reason)),
        };
        let list = column().id("registers").min_h_0().overflow_y_scroll().px(px(12.)).py(px(8.)).children(rows);
        // With a script open, there is no room for the way to pointers; the shortcut still works.
        panel().child(head).child(list).when(!open, |this| this.child(foot))
    }
}
