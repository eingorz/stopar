//! The disassembly with arrows of jumps. Only visible lines and some around them are read, so there is no
//! list of all of them: the position is the address of the first visible one.

use crate::{
    memory::{Step, hex_text},
    theme::*,
    widgets::*,
    window::{Main, View},
};
use gpui_kit::{
    component::input::{Input, InputState},
    prelude::*,
    *,
};
use std::{cell::Cell, ops::Range, rc::Rc};
use stopar_app::{CodeLine, CodeView, Flow, Operand};

pub const LINE: f32 = 22.;
/// Lines read above and below the visible ones, so that scrolling does not wait.
const AROUND: usize = 50;
/// Room for arrows, and how many can lie next to each other.
const GUTTER: f32 = 44.;
const LANES: usize = 6;

pub struct CodePane {
    pub focus: FocusHandle,
    pub input: Entity<InputState>,
    view: Option<CodeView>,
    /// Address of the first visible line; `None` until something is shown.
    top: Option<u64>,
    cursor: u64,
    /// The other end of the selection.
    anchor: u64,
    bounds: Rc<Cell<Bounds<Pixels>>>,
    /// What is left from scrolling by less than a line.
    rest: f32,
}

impl CodePane {
    pub fn new(window: &mut Window, cx: &mut Context<Main>) -> Self {
        Self {
            focus: cx.focus_handle(),
            input: cx.new(|cx| InputState::new(window, cx).placeholder("game.exe+1A2B")),
            view: None,
            top: None,
            cursor: 0,
            anchor: 0,
            bounds: Rc::default(),
            rest: 0.,
        }
    }

    pub fn reset(&mut self) {
        (self.view, self.top) = (None, None);
    }

    /// Whole lines that fit.
    pub fn rows(&self) -> usize {
        match f32::from(self.bounds.get().size.height) {
            // Not drawn yet.
            0. => 24,
            height => (height / LINE).max(1.) as usize,
        }
    }

    pub fn wants(&self) -> Option<(u64, usize, usize)> {
        Some((self.top?, AROUND, self.rows() + AROUND))
    }

    pub fn accept(&mut self, view: Option<CodeView>) -> bool {
        // What was asked for before the last jump does not fit any more.
        let fits = |v: &CodeView| v.lines.iter().any(|l| Some(l.addr) == self.top);
        let Some(view) = view.filter(fits) else { return false };
        if self.view.as_ref() == Some(&view) {
            return false;
        }
        self.view = Some(view);
        true
    }

    pub fn spot(&self) -> Option<(u64, u64)> {
        Some((self.top?, self.cursor))
    }

    pub fn jump(&mut self, top: u64, cursor: u64) {
        (self.top, self.cursor, self.anchor) = (Some(top), cursor, cursor);
    }

    fn lines(&self) -> &[CodeLine] {
        self.view.as_ref().map_or(&[], |v| &v.lines)
    }

    fn first(&self) -> usize {
        self.lines().iter().position(|l| Some(l.addr) == self.top).unwrap_or(0)
    }

    fn position(&self, addr: u64) -> Option<usize> {
        self.lines().iter().position(|l| l.addr == addr)
    }

    pub fn current(&self) -> Option<&CodeLine> {
        self.lines().get(self.position(self.cursor)?)
    }

    fn selection(&self) -> Range<u64> {
        self.cursor.min(self.anchor)..self.cursor.max(self.anchor)
    }

    pub fn selected(&self) -> Vec<&CodeLine> {
        let Range { start, end } = self.selection();
        self.lines().iter().filter(|l| (start..=end).contains(&l.addr) && l.readable()).collect()
    }

    pub fn scroll(&mut self, by: Pixels) {
        self.rest -= f32::from(by) / LINE;
        let lines = self.rest.trunc();
        self.rest -= lines;
        self.scroll_lines(lines as isize);
    }

    fn scroll_lines(&mut self, by: isize) {
        let to = self.first().saturating_add_signed(by);
        // Further lines are not known yet; they come in a moment.
        if let Some(line) = self.lines().get(to.min(self.lines().len().saturating_sub(1))) {
            self.top = Some(line.addr);
        }
    }

    pub fn select(&mut self, addr: u64, extend: bool) {
        self.cursor = addr;
        if !extend {
            self.anchor = addr;
        }
        let (Some(at), first, rows) = (self.position(addr), self.first(), self.rows()) else { return };
        if at < first {
            self.scroll_lines(at as isize - first as isize);
        } else if at >= first + rows {
            self.scroll_lines((at + 1 - rows - first) as isize);
        }
    }

    pub fn step(&mut self, step: Step, extend: bool) {
        let by = match step {
            Step::Rows(n) => n,
            Step::Pages(n) => n * (self.rows() as isize - 1).max(1),
            Step::Cells(_) => return,
        };
        // A cursor that is out of sight starts again from what is visible.
        let from = self.position(self.cursor).unwrap_or_else(|| self.first());
        let to = from.saturating_add_signed(by).min(self.lines().len().saturating_sub(1));
        if let Some(line) = self.lines().get(to) {
            self.select(line.addr, extend);
        }
    }

    fn visible(&self) -> &[CodeLine] {
        let first = self.first();
        let lines = self.lines();
        &lines[first..(first + self.rows() + 1).min(lines.len())]
    }

    fn measure(&self) -> impl IntoElement + use<> {
        measured(&self.bounds)
    }
}

/// Remembers the size of the element it is put in.
pub fn measured(bounds: &Rc<Cell<Bounds<Pixels>>>) -> impl IntoElement + use<> {
    let bounds = bounds.clone();
    canvas(
        move |now, window, _| {
            if bounds.replace(now).size != now.size {
                // How many rows are visible is known only now.
                window.request_animation_frame();
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .size_full()
}

/// An address as a module and an offset if it lies in one.
pub fn place_text(addr: u64, module: Option<&(std::sync::Arc<str>, u64)>) -> String {
    match module {
        Some((module, offset)) => format!("{}+{offset:X}", short_module(module)),
        None => format!("{addr:X}"),
    }
}

/// Operands and the part of them that is a fixed address.
fn operands(line: &CodeLine) -> (String, Option<Range<usize>>) {
    let (mut text, mut marked) = (String::new(), None);
    for operand in &line.operands {
        match operand {
            Operand::Text(t) | Operand::Register(t) | Operand::Number(t) => text.push_str(t),
            Operand::Address(addr, module) => {
                let start = text.len();
                text.push_str(&place_text(*addr, module.as_ref()));
                marked = Some(start..text.len());
            }
        }
    }
    (text, marked)
}

/// The instruction with short names of modules.
pub fn short_text(line: &CodeLine) -> String {
    let (operands, _) = operands(line);
    if operands.is_empty() { line.mnemonic.clone() } else { format!("{} {operands}", line.mnemonic) }
}

/// A jump on the screen; rows beyond the visible ones mean that it leaves through the edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Arrow {
    from: isize,
    to: isize,
    /// Counted from the code to the left.
    lane: usize,
}

/// Short jumps lie next to the code, long ones around them. `jumps` are pairs of rows.
fn arrows(jumps: &[(isize, isize)]) -> Vec<Arrow> {
    let mut sorted: Vec<(isize, isize)> = jumps.to_vec();
    sorted.sort_by_key(|(from, to)| (from.abs_diff(*to), *from));
    let mut out: Vec<Arrow> = Vec::new();
    for (from, to) in sorted {
        let (low, high) = (from.min(to), from.max(to));
        let crosses = |a: &&Arrow| a.from.min(a.to) <= high && low <= a.from.max(a.to);
        // Jumps to the same place may share a line.
        let taken: Vec<usize> = out.iter().filter(crosses).filter(|a| a.to != to).map(|a| a.lane).collect();
        let shared = out.iter().filter(crosses).find(|a| a.to == to && !taken.contains(&a.lane)).map(|a| a.lane);
        let lane = shared.or_else(|| (0..LANES).find(|lane| !taken.contains(lane)));
        // With too many of them, the longest ones share the last lane.
        out.push(Arrow { from, to, lane: lane.unwrap_or(LANES - 1) });
    }
    out
}

impl Main {
    fn code_arrows(&self) -> Vec<(Arrow, bool)> {
        let lines = self.memory.code.visible();
        let (Some(first), Some(last)) = (lines.first(), lines.last()) else { return Vec::new() };
        let mut jumps = Vec::new();
        for (row, line) in lines.iter().enumerate() {
            let (Some(target), Flow::Jump | Flow::Branch) = (line.target, line.flow) else { continue };
            let to = match lines.iter().position(|l| l.addr == target) {
                Some(to) => to as isize,
                None if target < first.addr => -2,
                None if target > last.addr => lines.len() as isize + 1,
                // Into the middle of an instruction.
                None => continue,
            };
            jumps.push((row as isize, to));
        }
        let selected = lines.iter().position(|l| l.addr == self.memory.code.cursor).map(|row| row as isize);
        let on = |a: &Arrow| Some(a.from) == selected || Some(a.to) == selected;
        arrows(&jumps).into_iter().map(|a| (a, on(&a))).collect()
    }

    pub fn code_panel(&mut self, narrow: bool, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let tab = self.tab();
        let input = self.memory.code.input.clone();
        let step = |id: &'static str, label: &'static str, name: &'static str, back: bool, on: bool| {
            div()
                .id(id)
                .role(Role::Button)
                .aria_label(label)
                .flex()
                .flex_shrink_0()
                .items_center()
                .justify_center()
                .size(px(24.))
                .rounded(px(4.))
                .child(icon(name).text_color(rgb(if on { TEXT_2 } else { DISABLED })))
                .when(on, |this| {
                    this.hover(|s| s.bg(rgb(HOVER)))
                        .when(tab, |this| this.tab_index(0).focus_visible(|s| s.shadow(ring())))
                        .on_click(cx.listener(move |this, _, _, cx| this.go_back(back, cx)))
                })
        };
        let current = self.memory.code.current();
        let editable = current.is_some_and(CodeLine::readable);
        let patched = self.memory.code.lines().iter().any(|l| l.patched);
        let head = panel_head("Disassembly")
            .child(address_input(&input, "Address of the code", 230., window, cx))
            .child(row().child(step("back", "Back", "arrow-left", true, self.can_go(true))).child(step(
                "forward",
                "Forward",
                "arrow-right",
                false,
                self.can_go(false),
            )))
            .child(space())
            .when(patched && !narrow, |this| this.child(line("Code changed here").text_color(rgb(CHANGED))))
            .when(!narrow, |this| {
                this.child(
                    Button::new("edit-code", "Edit bytes")
                        .ghost()
                        .small()
                        .keys("Ctrl E")
                        .enabled(editable)
                        .tab(tab)
                        .build(cx.listener(|this, _, window, cx| {
                            this.memory.code.focus.focus(window, cx);
                            this.edit_bytes(false, window, cx);
                        })),
                )
            })
            .child(
                Button::new("assemble", "Assemble")
                    .ghost()
                    .small()
                    .icon("code-xml")
                    .keys("Ctrl A")
                    .enabled(editable)
                    .tab(tab)
                    .build(cx.listener(|this, _, window, cx| {
                        this.memory.code.focus.focus(window, cx);
                        this.edit_bytes(true, window, cx);
                    })),
            )
            .child(
                Button::new("create-script", "Create script")
                    .small()
                    .keys("Ctrl I")
                    .enabled(editable)
                    .tab(tab)
                    .build(cx.listener(|this, _, window, cx| this.create_script(window, cx))),
            );
        let focused = self.memory.code.focus.is_focused(window);
        let lines: Vec<CodeLine> = self.memory.code.visible().to_vec();
        let rows: Vec<AnyElement> = lines.iter().map(|line| self.code_row(line, narrow, focused, cx)).collect();
        let arrows = self.code_arrows();
        let empty = rows.is_empty();
        let running = self.status.as_ref().is_some_and(|s| s.running);
        let body = div()
            .id("code")
            .relative()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .key_context("List Memory")
            .track_focus(&self.memory.code.focus)
            .when(tab, |this| this.tab_index(0))
            .child(self.memory.code.measure())
            .on_scroll(cx.listener(|this, event: &ScrollEvent, _, cx| {
                this.memory.code.scroll(event.delta.pixel_delta(px(3. * LINE)).y);
                this.refresh();
                cx.notify();
            }))
            .child(div().absolute().left_0().right_0().top_0().children(rows))
            .child(
                canvas(|_, _, _| {}, move |bounds, _, window, _| paint_arrows(bounds, &arrows, window))
                    .absolute()
                    .left(px(24.))
                    .top_0()
                    .w(px(GUTTER))
                    .h_full(),
            )
            .when(empty, |this| {
                this.child(div().p(px(12.)).text_color(rgb(TEXT_2)).child(if running {
                    "Enter an address to see its code."
                } else {
                    "Choose a running game to see its code."
                }))
            });
        panel().child(head).child(body)
    }

    fn code_row(&self, line_: &CodeLine, narrow: bool, focused: bool, cx: &mut Context<Self>) -> AnyElement {
        let line_ = line_.clone();
        let pane = &self.memory.code;
        let selection = pane.selection();
        let selected = (selection.start..=selection.end).contains(&line_.addr);
        let dim = if selected { TEXT_2 } else { TEXT_3 };
        let addr = line_.addr;
        let frame = row()
            .id(("code", addr))
            .w_full()
            .h(px(LINE))
            .pl(px(8.))
            .pr(px(12.))
            .gap(px(8.))
            .map(|this| match (selected, focused) {
                (true, true) => this.bg(rgb(SELECTED)),
                (true, false) => this.bg(rgb(SELECTED_IDLE)),
                _ => this.hover(|s| s.bg(rgb(HOVER))),
            })
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                this.memory.code.focus.focus(window, cx);
                this.memory.code.select(addr, event.modifiers().shift);
                if event.click_count() == 2 {
                    this.follow_line(window, cx);
                }
                cx.notify();
            }));
        let place = place_text(addr, line_.module.as_ref());
        let place = mono(place).w(px(136.)).flex_shrink_0().text_color(rgb(if selected { TEXT } else { TEXT_2 }));
        let mark = div().w(px(8.)).flex_shrink_0();
        let gutter = div().w(px(GUTTER)).flex_shrink_0();
        if !line_.readable() {
            let end = line_.end();
            return frame
                .child(mark)
                .child(gutter)
                .child(place)
                .child(line(format!("No readable memory up to {end:X}")).text_color(rgb(TEXT_3)))
                .into_any_element();
        }
        let jumps = line_.flow != Flow::Next && line_.flow != Flow::Invalid;
        let (text, address) = operands(&line_);
        let color = if line_.flow == Flow::Invalid { TEXT_3 } else { TEXT };
        let highlight = HighlightStyle { color: Some(rgb(ACCENT).into()), ..Default::default() };
        let text = StyledText::new(text).with_highlights(address.map(|range| (range, highlight)));
        let bytes = mono(hex_text(&line_.bytes)).w(px(218.)).flex_shrink_0();
        let bytes = bytes.text_color(rgb(if line_.patched { CHANGED } else { dim }));
        let comment = match (line_.comment, line_.patched) {
            (Some(comment), true) => format!("{comment}, changed by Stopar"),
            (None, true) => "changed by Stopar".into(),
            (comment, false) => comment.unwrap_or_default(),
        };
        frame
            .child(mark.when(line_.hit, |this| this.h(px(8.)).rounded(px(4.)).bg(rgb(ERROR))))
            .child(gutter)
            .child(place)
            .when(!narrow, |this| this.child(bytes))
            .child(
                mono(line_.mnemonic)
                    .w(px(76.))
                    .flex_shrink_0()
                    .text_color(rgb(color))
                    .when(jumps, |this| this.font_weight(FontWeight::MEDIUM)),
            )
            .child(
                div()
                    .min_w(px(190.))
                    .truncate()
                    .font_family(MONO)
                    .text_size(px(12.))
                    .text_color(rgb(color))
                    .child(text),
            )
            .child(line(comment).flex_1().text_color(rgb(if line_.patched { CHANGED } else { TEXT_2 })))
            .into_any_element()
    }

    /// The fields show where the panels are, unless something is being typed there.
    pub fn show_addresses(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.view != View::Memory {
            return;
        }
        let code = match self.memory.code.current() {
            Some(line) => match &line.module {
                Some((module, offset)) => format!("{module}+{offset:X}"),
                None => format!("{:X}", line.addr),
            },
            None => String::new(),
        };
        let bytes = self.memory.hex.spot().map(|(_, cursor, _)| format!("{cursor:X}")).unwrap_or_default();
        for (input, text) in [(self.memory.code.input.clone(), code), (self.memory.hex.input.clone(), bytes)] {
            let state = input.read(cx);
            if !state.focus_handle(cx).is_focused(window) && *state.value() != text {
                input.update(cx, |input, cx| input.set_value(text, window, cx));
            }
        }
    }
}

pub fn address_input(
    state: &Entity<InputState>,
    label: &'static str,
    width: f32,
    window: &Window,
    cx: &App,
) -> impl IntoElement + use<> {
    let focused = state.read(cx).focus_handle(cx).is_focused(window);
    let input = Input::new(state).appearance(false).aria_label(label).font_family(MONO).text_size(px(12.)).p_0();
    div().key_context("Form").w(px(width)).min_w(px(80.)).child(input_frame(focused).h(px(24.)).child(input))
}

fn paint_arrows(bounds: Bounds<Pixels>, arrows: &[(Arrow, bool)], window: &mut Window) {
    let at = |x: f32, y: f32, w: f32, h: f32| Bounds {
        origin: point(bounds.left() + px(x), bounds.top() + px(y)),
        size: size(px(w), px(h)),
    };
    let height = f32::from(bounds.size.height);
    window.with_content_mask(Some(ContentMask { bounds }), |window| {
        // Those of the selected line go over the others.
        for (arrow, on) in arrows.iter().filter(|a| !a.1).chain(arrows.iter().filter(|a| a.1)) {
            let color = rgb(if *on { TEXT_2 } else { 0x4a4e57 });
            let x = GUTTER - 14. - arrow.lane as f32 * 6.;
            let y = |row: isize| (row as f32 * LINE + LINE / 2.).clamp(-2., height + 2.);
            let (from, to) = (y(arrow.from), y(arrow.to));
            window.paint_quad(fill(at(x, from, GUTTER - 4. - x, 1.), color));
            window.paint_quad(fill(at(x, from.min(to), 1., (from - to).abs() + 1.), color));
            if arrow.to >= 0 && to < height {
                window.paint_quad(fill(at(x, to, GUTTER - 4. - x, 1.), color));
                // The head, from its back to its tip.
                for step in 0..4 {
                    let half = 3. - step as f32;
                    let x = GUTTER - 8. + step as f32;
                    window.paint_quad(fill(at(x, to - half, 1., 1.), color));
                    window.paint_quad(fill(at(x, to + half, 1., 1.), color));
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::{Arrow, LANES, arrows};

    #[test]
    fn jumps_do_not_run_over_each_other() {
        // The one inside is next to the code, the one around it further.
        assert_eq!(arrows(&[(0, 9), (2, 5)]), [Arrow { from: 2, to: 5, lane: 0 }, Arrow { from: 0, to: 9, lane: 1 }]);
        // To the same place on one line, apart from each other on one line as well.
        assert!(arrows(&[(0, 9), (2, 9), (4, 9)]).iter().all(|a| a.lane == 0));
        assert!(arrows(&[(0, 2), (5, 3)]).iter().all(|a| a.lane == 0));
        let many: Vec<(isize, isize)> = (0..20).map(|i| (i, 40 - i)).collect();
        let found = arrows(&many);
        assert!(found.len() == 20 && found.iter().all(|a| a.lane < LANES));
        // Up and down through the edges.
        let edges = arrows(&[(3, -2), (4, 30)]);
        assert_eq!(edges.iter().map(|a| a.lane).collect::<Vec<_>>(), [0, 0]);
    }
}
