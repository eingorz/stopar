//! The scan panel: value, snapshots and byte patterns.

use crate::{
    form::{self, How, MODES, Mode},
    theme::*,
    widgets::*,
    window::{Main, MenuOf},
};
use gpui_kit::{component::input::Input, prelude::*, *};
use stopar_app::{Command, Group, JobState, SnapshotInfo};

impl Main {
    pub fn new_scan(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal.is_some() || self.status.is_none() {
            return;
        }
        self.run(Command::ClearScan, window, cx, |this, _, window, cx| {
            this.how = How::Exact;
            this.results.reset();
            this.focus_scan(window, cx);
        });
    }

    pub fn undo_scan(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal.is_none() && self.status.is_some() {
            self.results.reset();
            self.run_simple(Command::UndoScan, window, cx);
        }
    }

    pub fn start_scan(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.status.as_ref().is_some_and(|s| s.running) {
            self.open_picker(window, cx);
            return;
        }
        if self.busy() {
            return;
        }
        if self.mode == Mode::Snapshots {
            let command = Command::CompareSnapshots {
                value_type: form::value_type(self.type_name),
                step: form::step(&self.settings),
                relation: self.relation,
            };
            self.results.reset();
            self.run_simple(command, window, cx);
            return;
        }
        let name = if self.mode == Mode::Bytes { self.pattern_name } else { self.type_name };
        let (value, upto) = (self.value.read(cx).value(), self.upto.read(cx).value());
        match form::scan(self.first(), self.how, name, &value, &upto, &self.settings) {
            Ok(command) => {
                self.notice = None;
                self.run_simple(command, window, cx);
            }
            Err(e) => {
                self.warn(crate::window::sentence(&e.to_string()), cx);
                self.focus_scan(window, cx);
            }
        }
    }

    fn set_mode(&mut self, mode: Mode, cx: &mut Context<Self>) {
        self.mode = mode;
        if !How::all(self.first(), mode).contains(&self.how) {
            self.how = How::Exact;
        }
        cx.notify();
    }

    pub fn scan_panel(&mut self, low: bool, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let attached = self.status.as_ref().is_some_and(|s| s.running);
        let first = self.first();
        let tab = self.tab();
        let tabs = MODES.map(|(mode, label)| {
            let on = self.mode == mode;
            div()
                .id(label)
                .role(Role::Tab)
                .aria_label(label)
                .flex()
                .flex_1()
                .items_center()
                .justify_center()
                .h(px(24.))
                .rounded(px(3.))
                .text_size(px(12.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(if on { TEXT } else { TEXT_2 }))
                .when(on, |this| this.bg(rgb(RAISED)))
                .hover(|s| s.text_color(rgb(TEXT)))
                .when(tab, |this| this.tab_index(0).focus_visible(|s| s.shadow(ring())))
                .on_click(cx.listener(move |this, _, _, cx| this.set_mode(mode, cx)))
                .child(label)
        });
        let form = column()
            .p(px(12.))
            .gap(px(if low { 10. } else { 12. }))
            .child(
                row()
                    .p(px(2.))
                    .gap(px(2.))
                    .border_1()
                    .border_color(rgb(LINE))
                    .rounded(px(5.))
                    .bg(rgb(BACKGROUND))
                    .children(tabs),
            )
            .map(|this| {
                if self.mode == Mode::Snapshots {
                    self.snapshot_form(this, attached, low, cx)
                } else {
                    self.value_form(this, attached, first, low, window, cx)
                }
            });
        panel()
            .child(
                panel_head("Scan").child(space()).child(
                    Button::new("new-scan", "New scan")
                        .ghost()
                        .small()
                        .enabled(!first && !self.busy())
                        .tab(tab)
                        .build(cx.listener(|this, _, window, cx| this.new_scan(window, cx))),
                ),
            )
            .child(form.id("scan-form").flex_1().min_h_0().overflow_y_scroll())
    }

    fn text_field(&self, second: bool, window: &Window, cx: &App) -> Div {
        let state = if second { &self.upto } else { &self.value };
        let focused = state.read(cx).focus_handle(cx).is_focused(window);
        input_frame(focused).flex_1().child(
            Input::new(state)
                .appearance(false)
                .aria_label(if second { "Upper value" } else { "Value" })
                .font_family(MONO)
                .text_size(px(12.))
                .p_0(),
        )
    }

    fn value_form(
        &mut self,
        form: Div,
        attached: bool,
        first: bool,
        low: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let (busy, tab) = (self.busy(), self.tab());
        let value = match self.how.values() {
            0 => input_frame(false).text_color(rgb(TEXT_3)).child(line(match self.how {
                How::Unknown => "Keeps every address",
                How::UnchangedFor => "Watches the results for 5 s",
                _ => "Compares with the last scan",
            })),
            1 => self.text_field(false, window, cx),
            _ => row().gap(px(8.)).child(self.text_field(false, window, cx)).child(self.text_field(true, window, cx)),
        };
        // The type cannot change between two scans.
        let compare =
            field("Compare", self.select(MenuOf::How, "Compare", !busy, cx)).flex_grow(1.35).flex_basis(px(0.));
        let kind =
            field("Type", self.select(MenuOf::Type, "Type", first && !busy, cx)).flex_grow(1.).flex_basis(px(0.));
        let settings = &self.settings.scan;
        let options =
            [("Writable", settings.writable), ("Executable", settings.executable), ("Aligned to 4", settings.aligned)];
        let options = options.into_iter().enumerate().map(|(i, (label, on))| {
            checkbox(
                label,
                label,
                on,
                first && !busy,
                tab,
                cx.listener(move |this, _, _, cx| {
                    let scan = &mut this.settings.scan;
                    let value = match i {
                        0 => &mut scan.writable,
                        1 => &mut scan.executable,
                        _ => &mut scan.aligned,
                    };
                    *value = !*value;
                    this.settings_changed(cx);
                    cx.notify();
                }),
            )
            .w(relative(0.5))
        });
        let options: Vec<_> = options.collect();
        let label = match (attached, first) {
            (false, _) => "Choose a process",
            (_, true) => "First scan",
            _ => "Next scan",
        };
        form.key_context("Form")
            .child(field("Value", value))
            .child(div().flex().gap(px(8.)).child(compare).child(kind))
            .child(self.main_buttons(label, true, cx))
            .when(!low, |this| {
                this.child(field("Memory", div().flex().flex_wrap().gap_y(px(8.)).pt(px(3.)).children(options)))
            })
            .children(self.steps(low))
    }

    /// The main button turns into a progress bar with "Cancel".
    fn main_buttons(&self, label: &'static str, enabled: bool, cx: &mut Context<Self>) -> Div {
        let tab = self.tab();
        let undo = Button::new("undo-scan", "Undo")
            .icon("undo-2")
            .enabled(self.info.as_ref().is_some_and(|i| i.can_undo) && !self.busy())
            .tab(tab)
            .build(cx.listener(|this, _, window, cx| this.undo_scan(window, cx)));
        let main = if let JobState::Running { progress, .. } = &self.job {
            div()
                .relative()
                .flex()
                .flex_1()
                .rounded(px(5.))
                .overflow_hidden()
                .child(div().absolute().left_0().top_0().bottom_0().w(relative(*progress)).bg(rgb(0x2c4a5e)))
                .child(
                    Button::new("cancel-scan", if self.watching { "Watching" } else { "Scanning" })
                        .keys("Esc")
                        .tab(tab)
                        .build(cx.listener(|this, _, window, cx| this.run_simple(Command::CancelJob, window, cx)))
                        .flex_1()
                        .bg(transparent()),
                )
        } else {
            let keys = if self.status.is_some() { "Enter" } else { "Ctrl P" };
            div().flex().flex_1().child(
                Button::new("scan", label)
                    .primary()
                    .keys(keys)
                    .enabled(enabled)
                    .tab(tab)
                    .build(cx.listener(|this, _, window, cx| this.start_scan(window, cx)))
                    .flex_1(),
            )
        };
        div().flex().gap(px(8.)).child(main).child(undo)
    }

    fn steps(&self, low: bool) -> Option<Div> {
        const SHOWN: usize = 6;
        let info = self.info.as_ref().filter(|i| !i.steps.is_empty())?;
        let shown = if low { 3 } else { SHOWN };
        let skipped = info.steps.len().saturating_sub(shown);
        let last = info.steps.len() - 1;
        let rows = info.steps.iter().enumerate().skip(skipped).map(|(i, step)| {
            small_row(i == last, i < last)
                .child(mono((i + 1).to_string()).w(px(14.)).text_color(rgb(TEXT_3)))
                .child(line(step.label.clone()).flex_1())
                .child(mono(thousands(step.results)).text_color(rgb(TEXT_2)))
        });
        let rows = boxed().children(rows);
        Some(if low { rows } else { field("Steps", rows) })
    }

    fn snapshot_form(&mut self, form: Div, attached: bool, low: bool, cx: &mut Context<Self>) -> Div {
        let none = Vec::new();
        let all = self.info.as_ref().map_or(&none, |i| &i.snapshots).clone();
        let busy = self.busy();
        let has = |group| all.iter().any(|s| s.group == group);
        let ready = attached && !busy && has(Group::Before) && has(Group::After);
        let before = self.snapshot_group(Group::Before, &all, attached && !busy, low, cx);
        let after = self.snapshot_group(Group::After, &all, attached && !busy, low, cx);
        let relation = self.select(MenuOf::Relation, "Relation", !busy, cx);
        let kind = self.select(MenuOf::Type, "Type", !busy, cx);
        let label = if attached { "Compare" } else { "Choose a process" };
        form.child(before)
            .child(after)
            .child(field("Keep addresses that are", relation))
            .when(!low, |this| this.child(field("Type", kind)))
            .child(self.main_buttons(label, ready || !attached, cx))
    }

    fn snapshot_group(
        &self,
        group: Group,
        all: &[SnapshotInfo],
        enabled: bool,
        low: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let (id, name, note, keys) = match group {
            Group::Before => ("take-before", "Before", "the action", "Ctrl 1"),
            Group::After => ("take-after", "After", "the action", "Ctrl 2"),
        };
        let own: Vec<_> = all.iter().filter(|s| s.group == group).collect();
        // Five rows fit above the buttons.
        let shown = if low || all.len() - own.len() > 2 { 2 } else { 3 };
        let skipped = own.len().saturating_sub(shown);
        let count = own.len();
        let rows = own.into_iter().enumerate().skip(skipped).map(|(i, snapshot)| {
            let id = snapshot.id;
            small_row(false, i + 1 < count)
                .group("snapshot")
                .child(mono((i + 1).to_string()).w(px(14.)).text_color(rgb(TEXT_3)))
                .child(line(clock(snapshot.taken)).flex_1())
                .child(mono(megabytes(snapshot.bytes)).text_color(rgb(TEXT_2)))
                .child(
                    div()
                        .id(("remove-snapshot", id as usize))
                        .role(Role::Button)
                        .aria_label("Remove the snapshot")
                        .rounded(px(3.))
                        .hover(|s| s.bg(rgb(LINE)))
                        .child(icon("x").size(px(12.)).text_color(rgb(TEXT_3)))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.run_simple(Command::RemoveSnapshot { id }, window, cx);
                        })),
                )
        });
        let head = row()
            .gap(px(8.))
            .text_size(px(12.))
            .child(div().font_weight(FontWeight::MEDIUM).child(name))
            .child(div().text_color(rgb(TEXT_2)).child(note))
            .child(space())
            .child(
                Button::new(id, "Take")
                    .ghost()
                    .small()
                    .keys(keys)
                    .enabled(enabled)
                    .tab(self.tab())
                    .build(cx.listener(move |this, _, window, cx| this.snapshot(group, window, cx))),
            );
        let empty =
            (count == 0).then(|| small_row(false, false).text_color(rgb(TEXT_3)).child(line("No snapshot yet")));
        column().gap(px(5.)).child(head).child(boxed().children(empty).children(rows))
    }
}

pub fn boxed() -> Div {
    column().border_1().border_color(rgb(LINE)).rounded(px(5.)).overflow_hidden()
}

pub fn small_row(on: bool, more: bool) -> Div {
    row()
        .h(px(26.))
        .px(px(9.))
        .gap(px(8.))
        .text_size(px(12.5))
        .when(more, |this| this.border_b_1().border_color(rgb(ROW_LINE)))
        .when(on, |this| this.bg(rgb(RAISED)))
}

/// Local time of day.
pub fn clock(time: std::time::SystemTime) -> String {
    let t = local(time);
    format!("{:02}:{:02}:{:02}", t.tm_hour, t.tm_min, t.tm_sec)
}

pub fn local(time: std::time::SystemTime) -> libc::tm {
    let seconds = time.duration_since(std::time::UNIX_EPOCH).map_or(0, |t| t.as_secs()) as libc::time_t;
    // SAFETY: all zeros is a valid tm, and the function only writes into it.
    let mut out: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: both pointers are valid for the call.
    unsafe { libc::localtime_r(&seconds, &mut out) };
    out
}
