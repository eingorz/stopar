//! Bytes of memory with their text and values.

use crate::{
    code::{address_input, measured},
    memory::Step,
    theme::*,
    widgets::*,
    window::{Main, MenuOf},
};
use gpui_kit::{component::input::InputState, prelude::*, *};
use std::{cell::Cell, rc::Rc};
use stopar_app::{BytesView, core::Kind};

const LINE: f32 = 22.;
const ROW: u64 = 16;
/// Rows read above and below the visible ones.
const AROUND: u64 = 16;
const ADDRESS: f32 = 92.;
/// Width of one byte, and the gap in the middle of a row.
const CELL: f32 = 24.5;
const GAP: f32 = 8.;
const LEFT: f32 = 12.;
const COLUMN_GAP: f32 = 16.;

/// What the columns next to the text show.
pub const COLUMNS: [(Kind, &str); 5] = [
    (Kind::Float, "Bytes and floats"),
    (Kind::Double, "Bytes and doubles"),
    (Kind::Bytes4, "Bytes and 4-byte integers"),
    (Kind::Bytes2, "Bytes and 2-byte integers"),
    (Kind::Bytes8, "Bytes and 8-byte integers"),
];

pub struct HexPane {
    pub focus: FocusHandle,
    pub input: Entity<InputState>,
    pub columns: Kind,
    view: Option<BytesView>,
    /// Address of the first visible row; `None` until something is shown.
    top: Option<u64>,
    cursor: u64,
    anchor: u64,
    bounds: Rc<Cell<Bounds<Pixels>>>,
    rest: f32,
}

impl HexPane {
    pub fn new(window: &mut Window, cx: &mut Context<Main>) -> Self {
        Self {
            focus: cx.focus_handle(),
            input: cx.new(|cx| InputState::new(window, cx).placeholder("Address")),
            columns: Kind::Float,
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

    fn rows(&self) -> u64 {
        match f32::from(self.bounds.get().size.height) {
            // Not drawn yet.
            0. => 9,
            height => (height / LINE).max(1.) as u64,
        }
    }

    pub fn wants(&self) -> Option<(u64, usize)> {
        let top = self.top?.saturating_sub(AROUND * ROW);
        Some((top, ((self.rows() + 2 * AROUND + 1) * ROW) as usize))
    }

    pub fn accept(&mut self, view: Option<BytesView>) -> bool {
        let Some(view) = view else { return false };
        if self.view.as_ref() == Some(&view) {
            return false;
        }
        self.view = Some(view);
        true
    }

    pub fn spot(&self) -> Option<(u64, u64, u64)> {
        Some((self.top?, self.cursor, self.anchor))
    }

    pub fn jump(&mut self, top: u64, cursor: u64, anchor: u64) {
        (self.top, self.cursor, self.anchor) = (Some(top), cursor, anchor);
    }

    /// Selects a value, with some rows above it.
    pub fn show(&mut self, addr: u64, len: usize) {
        let row = addr - addr % ROW;
        let near = self.top.is_some_and(|top| top <= row && row < top.saturating_add(self.rows() * ROW));
        if !near {
            self.top = Some(row.saturating_sub(self.rows() / 3 * ROW));
        }
        (self.anchor, self.cursor) = (addr.saturating_add(len.max(1) as u64 - 1), addr);
    }

    fn byte(&self, addr: u64) -> Option<u8> {
        let view = self.view.as_ref()?;
        *view.bytes.get(usize::try_from(addr.checked_sub(view.addr)?).ok()?)?
    }

    fn changed(&self, addr: u64) -> bool {
        let at = |view: &BytesView| view.changed.get(addr.checked_sub(view.addr)? as usize).copied();
        self.view.as_ref().and_then(at).unwrap_or(false)
    }

    fn bytes(&self, addr: u64, len: usize) -> Option<Vec<u8>> {
        (0..len as u64).map(|i| self.byte(addr.checked_add(i)?)).collect()
    }

    fn range(&self) -> (u64, u64) {
        (self.cursor.min(self.anchor), self.cursor.max(self.anchor))
    }

    /// Where the selection starts and its bytes, as far as they can be read.
    pub fn selected(&self) -> (u64, Vec<u8>) {
        let (start, end) = self.range();
        (start, (start..=end).map_while(|addr| self.byte(addr)).collect())
    }

    /// The address stored at the start of the selection.
    pub fn pointer(&self, width: usize) -> Option<u64> {
        let bytes = self.bytes(self.range().0, width)?;
        Some(bytes.iter().rev().fold(0, |value, b| value << 8 | u64::from(*b)))
    }

    pub fn scroll(&mut self, by: Pixels) {
        self.rest -= f32::from(by) / LINE;
        let rows = self.rest.trunc();
        self.rest -= rows;
        self.scroll_rows(rows as i64);
    }

    fn scroll_rows(&mut self, by: i64) {
        let Some(top) = self.top else { return };
        self.top = Some(top.saturating_add_signed(by * ROW as i64) & !(ROW - 1));
    }

    fn select(&mut self, addr: u64, extend: bool) {
        self.cursor = addr;
        if !extend {
            self.anchor = addr;
        }
        let (Some(top), row, rows) = (self.top, addr - addr % ROW, self.rows()) else { return };
        if row < top {
            self.top = Some(row);
        } else if row >= top.saturating_add(rows * ROW) {
            self.top = Some(row.saturating_sub((rows - 1) * ROW));
        }
    }

    pub fn step(&mut self, step: Step, extend: bool) {
        let by = match step {
            Step::Rows(n) => n as i64 * ROW as i64,
            Step::Pages(n) => n as i64 * self.rows().saturating_sub(1).max(1) as i64 * ROW as i64,
            Step::Cells(n) => n as i64,
        };
        self.select(self.cursor.saturating_add_signed(by), extend);
    }

    /// The byte under the pointer.
    fn at(&self, position: Point<Pixels>) -> Option<u64> {
        let bounds = self.bounds.get();
        let x = f32::from(position.x - bounds.left()) - LEFT - ADDRESS - COLUMN_GAP;
        let y = f32::from(position.y - bounds.top()) / LINE;
        let half = CELL * 8.;
        let x = if x > half { (x - GAP).max(half) } else { x };
        let column = (x / CELL).floor();
        if !(0. ..16.).contains(&column) || y < 0. {
            return None;
        }
        self.top?.checked_add(y as u64 * ROW + column as u64)
    }
}

/// A value short enough for its column; what is hardly a value becomes a dot.
fn value(kind: Kind, bytes: &[u8]) -> (String, bool) {
    let quiet = |text: &str| (text.to_owned(), true);
    if bytes.iter().all(|b| *b == 0) {
        return quiet("0");
    }
    let number = match kind {
        Kind::Float => f32::from_le_bytes(bytes.try_into().unwrap_or_default()).into(),
        Kind::Double => f64::from_le_bytes(bytes.try_into().unwrap_or_default()),
        _ => return (kind.decode(bytes).to_string(), false),
    };
    if !(1e-4..1e8).contains(&number.abs()) {
        return quiet("·");
    }
    let digits = if number.abs() < 1. { 5 } else { 3 };
    let text = format!("{number:.digits$}");
    (text.trim_end_matches('0').trim_end_matches('.').to_owned(), false)
}

impl Main {
    pub fn hex_panel(&mut self, narrow: bool, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let tab = self.tab();
        let input = self.memory.hex.input.clone();
        let pane = &self.memory.hex;
        let place = pane.view.as_ref().filter(|_| pane.top.is_some()).map(|view| {
            let region = if view.place.region.is_empty() { "nothing here" } else { &view.place.region };
            if view.access.is_empty() { region.to_owned() } else { format!("{region}, {}", view.access) }
        });
        let head = panel_head("Memory")
            .child(address_input(&input, "Address of the bytes", 130., window, cx))
            .children(place.map(|text| line(text).text_color(rgb(TEXT_3))))
            .child(space())
            .when(!narrow, |this| this.child(self.hex_columns_button(cx)));
        let kind = pane.columns;
        let size = kind.size();
        let name = match kind {
            Kind::Float => "Float",
            Kind::Double => "Double",
            Kind::Bytes2 => "2 Bytes",
            Kind::Bytes4 => "4 Bytes",
            _ => "8 Bytes",
        };
        let count = 16 / size;
        let columns = |cells: Vec<AnyElement>| div().flex().flex_1().min_w_0().gap(px(8.)).children(cells);
        let right = || div().flex_1().flex_basis(px(0.)).min_w_0().text_right().truncate();
        let frame = || row().h(px(LINE)).px(px(LEFT)).gap(px(COLUMN_GAP)).font_family(MONO).text_size(px(12.));
        let cell = |i: u64| div().w(px(CELL)).flex_shrink_0().text_center().when(i == 8, |this| this.ml(px(GAP)));
        let titles = frame()
            .flex_shrink_0()
            .text_color(rgb(TEXT_3))
            .child(div().w(px(ADDRESS)).flex_shrink_0().child("Address"))
            .child(row().flex_shrink_0().children((0..ROW).map(|i| cell(i).child(format!("{i:02X}")))))
            .child(div().w(px(118.)).flex_shrink_0().child("Text"))
            .when(!narrow, |this| {
                let cells = (0..count).map(|i| {
                    let text = if i == 0 { format!("{name} +0") } else { format!("+{:X}", i * size) };
                    right().child(text).into_any_element()
                });
                this.child(columns(cells.collect()))
            });
        let focused = pane.focus.is_focused(window);
        let (start, end) = pane.range();
        let top = pane.top.filter(|_| pane.view.is_some());
        let rows = top.map(|top| {
            (0..=pane.rows())
                .filter_map(|n| top.checked_add(n * ROW))
                .map(|addr| {
                    let bytes: Vec<Option<u8>> = (0..ROW).map(|i| pane.byte(addr.wrapping_add(i))).collect();
                    let cells = bytes.iter().zip(0u64..).map(|(byte, i)| {
                        let at = addr.wrapping_add(i);
                        let selected = (start..=end).contains(&at);
                        let color = match (byte, selected && focused) {
                            (_, true) => ON_ACCENT,
                            _ if pane.changed(at) => CHANGED,
                            (None | Some(0), _) => TEXT_3,
                            _ => TEXT,
                        };
                        cell(i)
                            .text_color(rgb(color))
                            .when(selected, |this| this.bg(rgb(if focused { ACCENT } else { LINE_STRONG })))
                            // Without a hole in the middle of a selected value.
                            .when(selected && i == 8 && at > start, |this| this.ml_0().pl(px(GAP)).w(px(CELL + GAP)))
                            .child(byte.map_or("??".to_owned(), |b| format!("{b:02X}")))
                    });
                    let text: String = bytes
                        .iter()
                        .map(|b| match b {
                            Some(b @ 0x20..0x7f) => *b as char,
                            Some(_) => '.',
                            None => ' ',
                        })
                        .collect();
                    let values = (0..count).map(|i| {
                        let at = addr.wrapping_add((i * size) as u64);
                        let changed = (0..size as u64).any(|b| pane.changed(at.wrapping_add(b)));
                        let (text, quiet) = match pane.bytes(at, size) {
                            Some(bytes) => value(kind, &bytes),
                            None => (String::new(), true),
                        };
                        let color = if quiet {
                            TEXT_3
                        } else if changed {
                            CHANGED
                        } else {
                            TEXT
                        };
                        right().text_color(rgb(color)).child(text).into_any_element()
                    });
                    frame()
                        .child(div().w(px(ADDRESS)).flex_shrink_0().text_color(rgb(TEXT_2)).child(format!("{addr:X}")))
                        .child(row().flex_shrink_0().children(cells))
                        .child(div().w(px(118.)).flex_shrink_0().text_color(rgb(TEXT_2)).child(text))
                        .when(!narrow, |this| this.child(columns(values.collect())))
                })
                .collect::<Vec<_>>()
        });
        let body = div()
            .id("bytes")
            .relative()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .key_context("List Memory")
            .track_focus(&pane.focus)
            .when(tab, |this| this.tab_index(0))
            .child(measured(&pane.bounds))
            .on_scroll(cx.listener(|this, event: &ScrollEvent, _, cx| {
                this.memory.hex.scroll(event.delta.pixel_delta(px(3. * LINE)).y);
                this.refresh();
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    this.memory.hex.focus.focus(window, cx);
                    if let Some(addr) = this.memory.hex.at(event.position) {
                        this.memory.hex.select(addr, event.modifiers.shift);
                    }
                    cx.notify();
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, cx| {
                if event.pressed_button == Some(MouseButton::Left)
                    && this.memory.hex.focus.is_focused(window)
                    && let Some(addr) = this.memory.hex.at(event.position)
                {
                    this.memory.hex.select(addr, true);
                    cx.notify();
                }
            }))
            .children(rows.map(|rows| div().absolute().left_0().right_0().top_0().children(rows)))
            .when(top.is_none(), |this| {
                this.child(div().p(px(12.)).text_color(rgb(TEXT_2)).child("Enter an address to see its bytes."))
            });
        panel().child(head).child(titles).child(body)
    }

    fn hex_columns_button(&self, cx: &mut Context<Self>) -> Div {
        let now = COLUMNS.iter().find(|(kind, _)| *kind == self.memory.hex.columns).map_or("", |(_, name)| name);
        self.menu_button("hex-columns", now, MenuOf::HexColumns, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::value;
    use stopar_app::core::Kind;

    #[test]
    fn values_that_make_no_sense_become_dots() {
        let float = |f: f32| value(Kind::Float, &f.to_le_bytes());
        assert_eq!(float(87.), ("87".into(), false));
        assert_eq!(float(-388.25), ("-388.25".into(), false));
        assert_eq!(float(0.1), ("0.1".into(), false));
        assert_eq!(float(0.), ("0".into(), true));
        for noise in [1e-30, 3e20, f32::NAN, f32::INFINITY] {
            assert_eq!(float(noise), ("·".into(), true));
        }
        assert_eq!(value(Kind::Bytes4, &(-5i32).to_le_bytes()).0, "-5");
        assert_eq!(value(Kind::Double, &1234.5f64.to_le_bytes()).0, "1234.5");
    }
}
