//! Results of a scan or of a comparison of snapshots.

use crate::{
    form::{self, Mode},
    list::ListView,
    theme::*,
    widgets::*,
    window::Main,
};
use gpui_kit::{component::input::Input, prelude::*, *};
use std::time::Duration;
use stopar_app::{
    Command, Group, Hint, JobState, ResultRow, Summary,
    core::{Compare, FloatMatch, Kind, Value, ValueType},
};

/// How long results are watched for values that change on their own.
const WATCH: Duration = Duration::from_secs(5);

/// What new entries are called, as in Cheat Engine.
pub const NO_DESCRIPTION: &str = "No description";

/// Which list an event belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Which {
    Results,
    Entries,
    Recent,
    Games,
    Paths,
    Hits,
    Modal,
}

/// Columns of results: label, width, and whether they are aligned to the right.
struct Column {
    label: SharedString,
    width: f32,
    shows: Shows,
}

#[derive(Clone, Copy)]
enum Shows {
    Value,
    Previous,
    Kind,
    Other(Kind),
    Snapshot(usize),
}

impl Main {
    pub fn list_of(&mut self, which: Which) -> Option<&mut ListView> {
        use crate::dialogs::Modal;
        match which {
            Which::Results => Some(&mut self.results),
            Which::Entries => Some(&mut self.entries),
            Which::Recent => Some(&mut self.recent),
            Which::Games => Some(&mut self.games),
            Which::Paths => Some(&mut self.paths.list),
            Which::Hits => Some(&mut self.memory.hits.list),
            Which::Modal => match &mut self.modal {
                Some(Modal::Picker(p)) => Some(&mut p.list),
                Some(Modal::Palette(p)) => Some(&mut p.list),
                _ => None,
            },
        }
    }

    /// Puts visible rows into a list that scrolls by itself.
    pub fn list_body(&mut self, which: Which, rows: Vec<AnyElement>, cx: &mut Context<Self>) -> AnyElement {
        let tab = self.tab();
        let Some(list) = self.list_of(which) else { return div().into_any_element() };
        let thumb = list.thumb();
        let grabbed = list.grabbed.is_some();
        div()
            .id(match which {
                Which::Results => "results",
                Which::Entries => "entries",
                Which::Recent => "recent",
                Which::Games => "games",
                Which::Paths => "paths",
                Which::Hits => "hits",
                Which::Modal => "choices",
            })
            .relative()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .child(list.measure())
            .when(which != Which::Modal, |this| {
                this.key_context("List").track_focus(&list.focus).when(tab, |this| this.tab_index(0))
            })
            .on_scroll(cx.listener(move |this, event: &ScrollEvent, _, cx| {
                if let Some(list) = this.list_of(which) {
                    list.scroll(event.delta.pixel_delta(px(3. * ROW)).y);
                }
                this.refresh();
                cx.notify();
            }))
            .child(div().absolute().left_0().right_0().top(list.shift()).children(rows))
            .children(thumb.map(|(start, length)| {
                div()
                    .id("scrollbar")
                    .absolute()
                    .right_0()
                    .top_0()
                    .bottom_0()
                    .w(px(10.))
                    .occlude()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                            if let Some(list) = this.list_of(which) {
                                list.grab(event.position.y);
                            }
                            this.refresh();
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    )
                    .child(
                        div()
                            .absolute()
                            .right(px(2.))
                            .top(px(start))
                            .w(px(5.))
                            .h(px(length))
                            .rounded(px(3.))
                            .bg(rgb(if grabbed { BOX_LINE } else { THUMB })),
                    )
            }))
            .when(grabbed, |this| {
                // The pointer may leave the list while it holds the thumb.
                this.child(deferred(
                    div()
                        .absolute()
                        .top(px(-4000.))
                        .left(px(-8000.))
                        .size(px(16000.))
                        .occlude()
                        .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
                            if let Some(list) = this.list_of(which) {
                                if event.pressed_button == Some(MouseButton::Left) {
                                    list.drag(event.position.y);
                                } else {
                                    list.grabbed = None;
                                }
                            }
                            this.refresh();
                            cx.notify();
                        }))
                        .on_mouse_up(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                if let Some(list) = this.list_of(which) {
                                    list.grabbed = None;
                                }
                                cx.notify();
                            }),
                        ),
                ))
            })
            .into_any_element()
    }

    fn columns(&self) -> Vec<Column> {
        let Some(info) = &self.info else { return Vec::new() };
        let right = |label: String, width, shows| Column { label: label.into(), width, shows };
        let main = info.value_type;
        let mut out = Vec::new();
        if info.comparison {
            // Ten digits, unless there are too many columns for that.
            let long = info.snapshots.len() <= 5 && !matches!(main, Some(ValueType::Number(Kind::Byte | Kind::Bytes2)));
            let width = if long { 76. } else { 62. };
            for group in [Group::Before, Group::After] {
                let own = info.snapshots.iter().enumerate().filter(|(_, s)| s.group == group);
                for (n, (at, _)) in own.enumerate() {
                    let label = if group == Group::Before { "Before" } else { "After" };
                    out.push(right(format!("{label} {}", n + 1), width, Shows::Snapshot(at)));
                }
            }
            out.push(right("Now".into(), width, Shows::Value));
        } else {
            let (label, width) = match main {
                Some(ValueType::Number(kind)) => (kind.to_string(), 72.),
                Some(ValueType::Text { .. } | ValueType::Bytes) => ("Value".into(), 220.),
                _ => ("Value".into(), 72.),
            };
            out.push(right(label, width, Shows::Value));
            if info.steps.len() > 1 {
                out.push(right("Previous".into(), width.max(64.), Shows::Previous));
            }
        }
        if main == Some(ValueType::All) {
            out.push(right("Type".into(), 56., Shows::Kind));
        }
        if !info.comparison && matches!(main, Some(ValueType::Number(_))) {
            for name in &self.settings.columns {
                let Some(kind) = form::kind(name).filter(|k| main != Some(ValueType::Number(*k))) else { continue };
                let width = match kind {
                    Kind::Byte => 40.,
                    Kind::Bytes2 => 60.,
                    Kind::Bytes8 => 150.,
                    _ => 88.,
                };
                out.push(right(name.clone(), width, Shows::Other(kind)));
            }
        }
        out
    }

    fn result_row(
        &self,
        index: usize,
        columns: &[Column],
        wide: bool,
        focused: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let list = &self.results;
        let selected = list.selected().contains(&index);
        let frame = table_row(("result", index), selected, index == list.cursor, focused);
        let Some(row) = self.row_at(index) else { return frame.into_any_element() };
        let dim = if selected { TEXT_2 } else { TEXT_3 };
        let place = match &row.place.module {
            Some((module, offset)) => static_address(module, *offset),
            None => address(row.addr),
        };
        let cells = columns.iter().map(|column| {
            let (text, color) = match column.shows {
                Shows::Value => match &row.current {
                    None => ("??".to_owned(), ERROR),
                    Some(now) if *now != row.value && self.info.as_ref().is_none_or(|i| !i.comparison) => {
                        (now.to_string(), CHANGED)
                    }
                    Some(now) => (now.to_string(), TEXT),
                },
                Shows::Previous => (row.previous.as_ref().map(Value::to_string).unwrap_or_default(), TEXT_2),
                Shows::Kind => (row.kind.map(|k| k.to_string()).unwrap_or_default(), TEXT_2),
                Shows::Other(kind) => {
                    (row.bytes.get(..kind.size()).map(|b| kind.decode(b).to_string()).unwrap_or_default(), dim)
                }
                Shows::Snapshot(at) => {
                    let values = self.snapshot_values.get(index - self.rows.0).and_then(|v| v.get(at));
                    let group = self.info.as_ref().and_then(|i| i.snapshots.get(at)).map(|s| s.group);
                    let color = if group == Some(Group::Before) { TEXT_2 } else { TEXT };
                    (values.cloned().flatten().unwrap_or_default(), color)
                }
            };
            mono(short(&text)).w(px(column.width)).flex_shrink_0().text_right().text_color(rgb(color))
        });
        let name = self.entry_at(row);
        frame
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                this.results.focus.focus(window, cx);
                this.results.select(index, event.modifiers().shift);
                this.cursor_moved(window);
                if event.click_count() == 2 {
                    this.add_results(window, cx);
                }
                this.refresh();
                cx.notify();
            }))
            .child(place.w(px(132.)).flex_shrink_0().overflow_hidden())
            .children(cells)
            .when(wide, |this| {
                this.child(
                    line(match name {
                        Some(name) => name,
                        None => region(row),
                    })
                    .flex_1()
                    .pl(px(12.))
                    .text_color(rgb(dim)),
                )
            })
            .into_any_element()
    }

    /// Name of the entry of the table with the same address.
    pub fn entry_at(&self, row: &ResultRow) -> Option<String> {
        let key = self.values.values().find(|v| v.address == Some(row.addr))?.key;
        self.table
            .as_ref()?
            .entries
            .iter()
            .find(|e| e.key == key)
            .map(|e| e.description.clone())
            .filter(|d| d != NO_DESCRIPTION)
    }

    pub fn results_panel(&mut self, narrow: bool, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let tab = self.tab();
        let info = self.info.clone();
        let count = self.results.count;
        let has = info.as_ref().is_some_and(|i| !i.steps.is_empty());
        let unstable = match (&self.job, &info) {
            (JobState::Finished(s), Some(i)) if i.comparison && s.unstable > 0 && !narrow => {
                Some(format!("{} changed within a group", thousands(s.unstable)))
            }
            _ => None,
        };
        let numbers = matches!(info.as_ref().and_then(|i| i.value_type), Some(ValueType::Number(_)));
        let types = has && numbers && info.as_ref().is_some_and(|i| !i.comparison);
        let head = panel_head("Results")
            .when(has, |this| this.child(div().text_color(rgb(TEXT_2)).child(thousands(count as u64))))
            .children(unstable.map(|text| div().text_color(rgb(TEXT_3)).child(text)))
            .child(space())
            .when(types, |this| this.child(self.columns_button(cx)))
            .child(
                Button::new("add-results", "Add to table")
                    .small()
                    .enabled(count > 0)
                    .tab(tab)
                    .build(cx.listener(|this, _, window, cx| this.add_results(window, cx))),
            );
        let bar = has.then(|| self.filter_bar(window, cx));
        let body = if has && count > 0 {
            let columns = self.columns();
            let used: f32 = columns.iter().map(|c| c.width + 12.).sum();
            // The region is the first to go when there is no room.
            let wide = !narrow || used < 330.;
            let header = table_head()
                .child(div().w(px(132.)).flex_shrink_0().child("Address"))
                .children(
                    columns
                        .iter()
                        .map(|c| div().w(px(c.width)).flex_shrink_0().text_right().truncate().child(c.label.clone())),
                )
                .when(wide, |this| this.child(div().flex_1().pl(px(12.)).child("Region")));
            let focused = self.results.focus.is_focused(window);
            let rows = self.results.visible().map(|i| self.result_row(i, &columns, wide, focused, cx)).collect();
            let list = self.list_body(Which::Results, rows, cx);
            column().flex_1().min_h_0().child(header).child(list).into_any_element()
        } else {
            self.explain(has, cx)
        };
        panel().child(head).children(bar).child(body)
    }

    fn filter_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let tab = self.tab();
        let focused = self.filter.read(cx).focus_handle(cx).is_focused(window);
        let info = self.info.clone();
        let info = info.as_ref();
        let (hidden, marked) = info.map_or((false, 0), |i| (i.hide_self_changing, i.self_changing));
        let filter = info.and_then(|i| i.filter);
        let note = match filter {
            Some(f) if f.running => Some("Filtering".to_owned()),
            Some(f) if f.limited => Some(format!("First {} shown", thousands(f.found))),
            _ => None,
        };
        let number = |n: u64| div().text_color(rgb(TEXT_3)).child(thousands(n));
        let results = info.map_or(0, |i| i.results);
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
                    .child(Input::new(&self.filter).appearance(false).aria_label("Filter").text_size(px(12.)).p_0()),
            )
            .child(
                row()
                    .gap(px(7.))
                    .child(checkbox(
                        "hide",
                        "Hide self-changing",
                        hidden && marked > 0,
                        !self.busy() && results > 0,
                        tab,
                        cx.listener(|this, _, window, cx| this.toggle_self_changing(window, cx)),
                    ))
                    .when(marked > 0, |this| this.child(number(marked))),
            )
            .child(
                row()
                    .gap(px(7.))
                    .child(checkbox(
                        "static",
                        "Static only",
                        self.static_only,
                        true,
                        tab,
                        cx.listener(|this, _, _, cx| {
                            this.static_only = !this.static_only;
                            this.apply_filter(cx);
                        }),
                    ))
                    .child(number(info.map_or(0, |i| i.in_modules))),
            )
            .children(note.map(|text| line(text).text_color(rgb(TEXT_3))))
    }

    pub fn toggle_self_changing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(info) = &self.info else { return };
        if info.steps.is_empty() || self.busy() {
            return;
        }
        if info.self_changing > 0 {
            let command = Command::HideSelfChanging(!info.hide_self_changing);
            self.results.reset();
            self.run_simple(command, window, cx);
            return;
        }
        self.run(Command::FindSelfChanging { time: WATCH }, window, cx, |this, _, _, cx| {
            this.watching = true;
            this.say("Watching the results for 5 s. Do nothing in the game meanwhile.", cx);
        });
    }

    /// What to show instead of rows.
    fn explain(&mut self, has: bool, cx: &mut Context<Self>) -> AnyElement {
        let tab = self.tab();
        let mut lines: Vec<String> = Vec::new();
        let mut action: Option<(&'static str, Hint)> = None;
        let filtered = self.info.as_ref().is_some_and(|i| i.filter.is_some() || i.hide_self_changing && i.results > 0);
        match &self.job {
            JobState::Running { .. } if !has => {}
            _ if self.status.is_none() => {
                lines.push("No process is attached.".into());
                lines.push("Choose a game to scan its memory. The table can be edited without it.".into());
            }
            _ if !has && self.mode == Mode::Snapshots => {
                lines.push("Compare the memory before and after an action.".into());
                lines.push("Take a snapshot before, for example, you are hit and another one after it. More snapshots in a group leave fewer results.".into());
            }
            _ if !has => {
                lines.push("Enter the value you see in the game and press Enter.".into());
                lines
                    .push("If the game does not show it, choose Unknown value and scan again after it changes.".into());
            }
            _ if filtered => {
                if self.info.as_ref().and_then(|i| i.filter).is_none_or(|f| !f.running) {
                    lines.push("No result matches the filter.".into());
                }
            }
            JobState::Finished(_) if self.info.as_ref().is_some_and(|i| i.comparison) => {
                lines.push("Nothing was found.".into());
                lines.push(
                    "No value stays the same within both groups and differs between them. Undo returns to the step \
                     before. Another type may help, or fewer snapshots."
                        .into(),
                );
            }
            JobState::Finished(summary) if !summary.paths => {
                lines.push("Nothing was found.".into());
                lines.push(what_was_read(summary));
                let (text, button) = advice(summary.hint);
                lines.push(text.into());
                action = button.zip(summary.hint);
            }
            _ => lines.push("Nothing is left. Undo returns to the step before.".into()),
        }
        let button = action.map(|(label, hint)| {
            Button::new("hint", label)
                .tab(tab)
                .build(cx.listener(move |this, _, window, cx| this.follow(hint, window, cx)))
        });
        column()
            .flex_1()
            .min_h_0()
            .p(px(24.))
            .gap(px(6.))
            .items_start()
            .overflow_hidden()
            .children(lines.into_iter().enumerate().map(|(i, text)| {
                div()
                    .max_w(px(520.))
                    .when(i == 0, |this| this.font_weight(FontWeight::MEDIUM))
                    .when(i > 0, |this| this.text_color(rgb(TEXT_2)))
                    .child(text)
            }))
            .children(button.map(|b| div().pt(px(6.)).child(b)))
            .into_any_element()
    }

    /// Starts the same search again with the suggested change.
    fn follow(&mut self, hint: Hint, window: &mut Window, cx: &mut Context<Self>) {
        match hint {
            Hint::NothingRead => return,
            Hint::AllTypes => self.type_name = "All",
            Hint::Unaligned => self.settings.scan.aligned = false,
            Hint::AllMemory => self.settings.scan.writable = false,
        }
        self.settings_changed(cx);
        let name = if self.mode == Mode::Bytes { self.pattern_name } else { self.type_name };
        let (value, upto) = (self.value.read(cx).value(), self.upto.read(cx).value());
        match form::scan(true, self.how, name, &value, &upto, &self.settings) {
            Ok(command) => self.run_simple(command, window, cx),
            Err(e) => self.warn(crate::window::sentence(&e.to_string()), cx),
        }
    }

    /// Writes a value to the selected result.
    pub fn write_result(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let kind = crate::window::result_kind(self.info.as_ref().and_then(|i| i.value_type));
        let Some(row) = self.row_at(self.results.cursor) else { return };
        let (addr, kind) = (row.addr, kind(row));
        let now = row.current.as_ref().map(Value::to_string).unwrap_or_default();
        self.ask_value(addr, kind, now, window, cx);
    }

    /// For the palette: watches for a value nobody touches.
    pub fn scan_unchanged(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let compare = Compare::UnchangedFor(WATCH);
        self.run_simple(Command::NextScan { compare, float_match: FloatMatch::Rounded }, window, cx);
    }
}

pub fn region(row: &ResultRow) -> String {
    match &row.place.module {
        Some((module, _)) => row.place.region.replacen(&**module, &short_module(module), 1),
        None => row.place.region.clone(),
    }
}

/// Columns have room for about ten digits.
pub fn short(text: &str) -> String {
    match text.parse::<f64>() {
        Ok(value) if text.len() > 11 && text.contains(['.', 'e']) => format!("{value:.4e}"),
        _ => text.to_owned(),
    }
}

fn what_was_read(s: &Summary) -> String {
    let failed = match s.stats.bytes_failed {
        0 => String::new(),
        n => format!(", {} could not be read", megabytes(n)),
    };
    format!("Read {} in {}{failed}.", megabytes(s.stats.bytes_read), seconds(s.elapsed))
}

fn advice(hint: Option<Hint>) -> (&'static str, Option<&'static str>) {
    match hint {
        Some(Hint::NothingRead) => {
            ("The system did not let Stopar read anything. Try to attach to the game again.", None)
        }
        Some(Hint::AllTypes) => ("The game may store the value as another type.", Some("Search all types")),
        Some(Hint::Unaligned) => ("The value may lie at an unusual address.", Some("Search every address")),
        Some(Hint::AllMemory) => ("The value may lie in memory that is not writable.", Some("Search all memory")),
        None => (
            "Undo returns to the step before. The value may be shown rounded, or be calculated from another one.",
            None,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::short;

    #[test]
    fn long_floats_fit_into_a_column() {
        assert_eq!(short("5.277655813324802e13"), "5.2777e13");
        assert_eq!(short("1118699520"), "1118699520");
        assert_eq!(short("-1234567890123"), "-1234567890123");
        assert_eq!(short("0.30000001192"), "3.0000e-1");
        assert_eq!(short("text.with.dots.in.it"), "text.with.dots.in.it");
    }
}
