//! Buttons, fields and other parts shared by all panels.

use crate::theme::*;
use gpui_kit::{prelude::*, *};

/// Text that never wraps and ends with an ellipsis when there is no room.
pub fn line(text: impl Into<SharedString>) -> Div {
    div().min_w_0().truncate().child(text.into())
}

pub fn mono(text: impl Into<SharedString>) -> Div {
    line(text).font_family(MONO).text_size(px(12.))
}

pub fn row() -> Div {
    div().flex().flex_row().items_center()
}

pub fn column() -> Div {
    div().flex().flex_col()
}

pub fn space() -> Div {
    div().flex_1()
}

pub fn kbd(keys: impl Into<SharedString>) -> Div {
    div()
        .flex_shrink_0()
        .px(px(4.))
        .border_1()
        .border_color(rgb(LINE_STRONG))
        .rounded(px(3.))
        .bg(rgb(RAISED))
        .text_color(rgb(TEXT_2))
        .text_size(px(11.))
        .line_height(px(16.))
        .font_weight(FontWeight::MEDIUM)
        .child(keys.into())
}

/// A sharp line around what has the focus of the keyboard.
pub fn ring() -> Vec<BoxShadow> {
    vec![BoxShadow {
        color: rgb(ACCENT).into(),
        offset: point(px(0.), px(0.)),
        blur_radius: px(0.),
        spread_radius: px(1.),
        inset: false,
    }]
}

/// The look of the focus for what has no background of its own. The ring is a filled shadow, and without a background
/// its light color would lie behind the text.
pub fn focused(style: StyleRefinement) -> StyleRefinement {
    style.shadow(ring()).bg(rgb(RAISED)).text_color(rgb(TEXT))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Look {
    Plain,
    Primary,
    Ghost,
}

pub struct Button {
    pub id: &'static str,
    pub label: SharedString,
    pub look: Look,
    pub icon: Option<&'static str>,
    pub keys: Option<&'static str>,
    pub small: bool,
    pub enabled: bool,
    /// Can be reached with Tab; not while a dialog covers it.
    pub tab: bool,
    /// For the button that has the focus when a dialog opens.
    pub focus: Option<FocusHandle>,
}

impl Button {
    pub fn new(id: &'static str, label: impl Into<SharedString>) -> Self {
        let label = label.into();
        Self {
            id,
            label,
            look: Look::Plain,
            icon: None,
            keys: None,
            small: false,
            enabled: true,
            tab: true,
            focus: None,
        }
    }

    pub fn primary(self) -> Self {
        Self { look: Look::Primary, ..self }
    }

    pub fn ghost(self) -> Self {
        Self { look: Look::Ghost, ..self }
    }

    pub fn small(self) -> Self {
        Self { small: true, ..self }
    }

    pub fn icon(self, icon: &'static str) -> Self {
        Self { icon: Some(icon), ..self }
    }

    pub fn keys(self, keys: &'static str) -> Self {
        Self { keys: Some(keys), ..self }
    }

    pub fn enabled(self, enabled: bool) -> Self {
        Self { enabled, ..self }
    }

    pub fn tab(self, tab: bool) -> Self {
        Self { tab, ..self }
    }

    pub fn focus(self, focus: &FocusHandle) -> Self {
        Self { focus: Some(focus.clone()), ..self }
    }

    pub fn build(self, click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Stateful<Div> {
        let Self { look, enabled, .. } = self;
        let (background, border, text) = match (look, enabled) {
            (Look::Primary, true) => (rgb(ACCENT), rgb(ACCENT), rgb(ON_ACCENT)),
            (Look::Plain, true) => (rgb(RAISED), rgb(LINE_STRONG), rgb(TEXT)),
            (Look::Ghost, true) => (transparent(), transparent(), rgb(TEXT_2)),
            (Look::Ghost, false) => (transparent(), transparent(), rgb(DISABLED)),
            (_, false) => (transparent(), rgb(LINE), rgb(DISABLED)),
        };
        let keys = self.keys.map(|keys| {
            let key = kbd(keys);
            match (look, enabled) {
                (Look::Primary, true) => {
                    key.text_color(rgb(ON_ACCENT)).bg(transparent()).border_color(rgb(ACCENT_LINE))
                }
                (_, false) => key.text_color(rgb(DISABLED)).bg(transparent()).border_color(rgb(LINE)),
                _ => key,
            }
        });
        row()
            .id(self.id)
            .role(Role::Button)
            .aria_label(self.label.clone())
            .flex_shrink_0()
            .justify_center()
            .gap(px(7.))
            .h(px(if self.small { 24. } else { 28. }))
            .px(px(if look == Look::Ghost { 7. } else { 10. }))
            .border_1()
            .border_color(border)
            .rounded(px(5.))
            .bg(background)
            .text_color(text)
            .font_weight(FontWeight::MEDIUM)
            .whitespace_nowrap()
            .children(self.icon.map(|name| icon(name).text_color(text)))
            .child(self.label)
            .children(keys)
            .when(enabled, |this| {
                this.hover(|s| match look {
                    Look::Primary => s.bg(rgb(0x93c3e4)),
                    Look::Plain => s.bg(rgb(0x212327)),
                    Look::Ghost => s.bg(rgb(HOVER)).text_color(rgb(TEXT)),
                })
                .active(|s| s.opacity(0.85))
                .when(self.tab, |this| {
                    this.tab_index(0).focus_visible(|s| match look {
                        Look::Ghost => focused(s),
                        _ => s.shadow(ring()),
                    })
                })
                .when_some(self.focus, |this, focus| this.track_focus(&focus))
                .on_click(click)
            })
    }
}

pub fn transparent() -> Rgba {
    Rgba { r: 0., g: 0., b: 0., a: 0. }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tick {
    Off,
    On,
    /// Cannot be turned on.
    Bad,
}

pub fn tick(state: Tick) -> Div {
    let border = match state {
        Tick::Off => BOX_LINE,
        Tick::On => ACCENT,
        Tick::Bad => ERROR,
    };
    div()
        .flex()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .size(px(14.))
        .border_1()
        .border_color(rgb(border))
        .rounded(px(3.))
        .when(state == Tick::On, |this| {
            this.bg(rgb(ACCENT)).child(icon("check").size(px(10.)).text_color(rgb(ON_ACCENT)))
        })
}

pub fn checkbox(
    id: &'static str,
    label: &'static str,
    on: bool,
    enabled: bool,
    tab: bool,
    click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    row()
        .id(id)
        .role(Role::CheckBox)
        .aria_label(label)
        .flex_shrink_0()
        .gap(px(7.))
        .rounded(px(3.))
        .text_size(px(12.5))
        .whitespace_nowrap()
        .text_color(rgb(if enabled { TEXT } else { DISABLED }))
        .child(tick(if on { Tick::On } else { Tick::Off }).when(!enabled, |this| this.opacity(0.5)))
        .child(label)
        .when(enabled, |this| this.when(tab, |this| this.tab_index(0).focus_visible(focused)).on_click(click))
}

pub fn panel() -> Div {
    column().min_w_0().min_h_0().overflow_hidden().bg(rgb(PANEL)).border_1().border_color(rgb(LINE)).rounded(px(6.))
}

pub fn panel_head(title: impl Into<SharedString>) -> Div {
    panel_bar().child(line(title).font_weight(FontWeight::SEMIBOLD))
}

/// A head whose title is not just a text.
pub fn panel_bar() -> Div {
    row().flex_shrink_0().h(px(36.)).gap(px(8.)).pl(px(12.)).pr(px(8.)).border_b_1().border_color(rgb(LINE))
}

pub fn table_head() -> Div {
    row()
        .flex_shrink_0()
        .h(px(26.))
        .px(px(12.))
        .gap(px(12.))
        .text_size(px(11.5))
        .text_color(rgb(TEXT_3))
        .border_b_1()
        .border_color(rgb(LINE))
}

/// Row of a table with its state.
pub fn table_row(id: impl Into<ElementId>, selected: bool, cursor: bool, focused: bool) -> Stateful<Div> {
    row()
        .id(id)
        .relative()
        .flex_shrink_0()
        .w_full()
        .h(px(ROW))
        .px(px(12.))
        .gap(px(12.))
        .border_b_1()
        .border_color(rgb(ROW_LINE))
        .map(|this| match (selected, focused) {
            (true, true) => this.bg(rgb(SELECTED)),
            (true, false) => this.bg(rgb(SELECTED_IDLE)),
            _ => this.hover(|s| s.bg(rgb(HOVER))),
        })
        .when(cursor && focused, |this| {
            this.child(div().absolute().left_0().top_0().bottom_0().w(px(2.)).bg(rgb(ACCENT)))
        })
}

/// A short text above a control.
pub fn field(label: &'static str, control: impl IntoElement) -> Div {
    column().min_w_0().gap(px(5.)).child(div().text_size(px(12.)).text_color(rgb(TEXT_2)).child(label)).child(control)
}

/// The frame of a text field.
pub fn input_frame(focused: bool) -> Div {
    row()
        .h(px(30.))
        .min_w_0()
        .gap(px(8.))
        .px(px(9.))
        .border_1()
        .border_color(rgb(if focused { ACCENT } else { LINE_STRONG }))
        .rounded(px(5.))
        .bg(rgb(BACKGROUND))
        .when(focused, |this| this.shadow(ring()))
}

pub fn thousands(number: u64) -> String {
    let digits = number.to_string();
    let mut out = String::new();
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

pub fn megabytes(bytes: u64) -> String {
    match bytes as f64 {
        b if b >= 1e9 => format!("{:.1} GB", b / 1e9),
        b if b >= 1e6 => format!("{:.0} MB", b / 1e6),
        b if b >= 1e3 => format!("{:.0} kB", b / 1e3),
        _ => format!("{bytes} B"),
    }
}

pub fn seconds(time: std::time::Duration) -> String {
    match time.as_secs_f64() {
        s if s < 0.01 => "less than 0.01 s".into(),
        s => format!("{s:.2} s"),
    }
}

/// Name of a module without its extension, short enough for a column of addresses.
pub fn short_module(name: &str) -> String {
    const LONGEST: usize = 10;
    let lower = name.to_ascii_lowercase();
    let end = [".exe", ".dll", ".so"].iter().filter_map(|e| lower.find(e)).min().unwrap_or(name.len());
    let stem: Vec<char> = name[..end].chars().collect();
    if stem.len() <= LONGEST { stem.iter().collect() } else { stem[..LONGEST - 1].iter().chain(&['…']).collect() }
}

/// An address with the part that is the same for most of them in the background.
pub fn address(addr: u64) -> Div {
    let text = format!("{addr:X}");
    let (high, low) = text.split_at(text.len().saturating_sub(6));
    row()
        .font_family(MONO)
        .text_size(px(12.))
        .whitespace_nowrap()
        .child(div().text_color(rgb(TEXT_3)).child(high.to_owned()))
        .child(low.to_owned())
}

pub fn static_address(module: &str, offset: u64) -> Div {
    row()
        .font_family(MONO)
        .text_size(px(12.))
        .whitespace_nowrap()
        .child(div().text_color(rgb(TEXT_2)).child(short_module(module)))
        .child(div().text_color(rgb(OK)).child(format!("+{offset:X}")))
}

#[cfg(test)]
mod tests {
    use super::{megabytes, short_module, thousands};

    #[test]
    fn numbers_and_names_are_short_and_readable() {
        assert_eq!((thousands(0), thousands(999)), ("0".into(), "999".into()));
        assert_eq!((thousands(1000), thousands(2_418_902)), ("1,000".into(), "2,418,902".into()));
        assert_eq!(
            (megabytes(3_100_000_000), megabytes(812_400_000), megabytes(4096)),
            ("3.1 GB".into(), "812 MB".into(), "4 kB".into())
        );
        assert_eq!(short_module("Game.exe"), "Game");
        assert_eq!(short_module("FMF2-Win64-Shipping.exe"), "FMF2-Win6…");
        assert_eq!(short_module("libc.so.6"), "libc");
        assert_eq!(short_module("Žluťoučký kůň.exe"), "Žluťoučký…");
    }
}
