//! Colors, sizes and fonts of `design/style.css`.

use gpui_kit::{
    App, Hsla, Pixels, Rgba, SharedString, Styled, Svg,
    component::{Theme, ThemeMode},
    px, rgb, svg,
};

pub const BACKGROUND: u32 = 0x0b0c0d;
pub const PANEL: u32 = 0x121315;
pub const RAISED: u32 = 0x1a1b1e;
pub const HOVER: u32 = 0x17181b;
pub const LINE: u32 = 0x232529;
pub const LINE_STRONG: u32 = 0x363940;
pub const ROW_LINE: u32 = 0x191a1d;
pub const TEXT: u32 = 0xe4e5e8;
pub const TEXT_2: u32 = 0xa0a4ad;
pub const TEXT_3: u32 = 0x7d828c;
pub const DISABLED: u32 = 0x5d616a;
pub const BOX_LINE: u32 = 0x555a64;
pub const THUMB: u32 = 0x3a3d44;
/// Focus, selection, the main action and freezing.
pub const ACCENT: u32 = 0x82b7dc;
pub const ACCENT_LINE: u32 = 0x5a89a8;
pub const ON_ACCENT: u32 = 0x0b1620;
pub const SELECTED: u32 = 0x1a2630;
/// Selected in a panel without focus.
pub const SELECTED_IDLE: u32 = 0x1f2125;
/// Changed values and warnings.
pub const CHANGED: u32 = 0xe0ad5c;
pub const ERROR: u32 = 0xec7a70;
/// Static addresses and states that are all right.
pub const OK: u32 = 0x86b88a;

pub const SANS: &str = "Inter";
pub const MONO: &str = "JetBrains Mono";
pub const ROW: f32 = 25.;
/// Height of the title bar.
pub const TITLE: f32 = 40.;

/// Below this width the detail is hidden, below this height some of the scan form.
pub const NARROW: Pixels = px(1240.);
pub const LOW: Pixels = px(760.);

gpui_kit::assets::icon_assets!(pub Icons, [
    ArrowLeft, ArrowRight, Binary, Bot, Check, ChevronDown, ChevronRight, CodeXml, Crosshair, Folder, Gauge, ListFilter, Lock, Minus, Plus, Route, Search, Square, TriangleAlert, Undo2, X,
]);

pub fn icon(name: &str) -> Svg {
    svg().path(SharedString::from(format!("icons/{name}.svg"))).size(px(14.)).flex_shrink_0()
}

pub fn scrim() -> Rgba {
    Rgba { a: 0.62, ..rgb(0x050607) }
}

pub fn apply(cx: &mut App) {
    let font = |bytes: &'static [u8]| bytes.into();
    cx.text_system()
        .add_fonts(vec![
            font(include_bytes!("../../../assets/fonts/Inter-Regular.ttf")),
            font(include_bytes!("../../../assets/fonts/Inter-Medium.ttf")),
            font(include_bytes!("../../../assets/fonts/Inter-SemiBold.ttf")),
            font(include_bytes!("../../../assets/fonts/JetBrainsMono-Regular.ttf")),
            font(include_bytes!("../../../assets/fonts/JetBrainsMono-Medium.ttf")),
        ])
        .expect("the embedded fonts load");
    Theme::change(ThemeMode::Dark, None, cx);
    // Only text fields and the frame of the window come from the component library.
    Theme::update(cx, |theme| {
        let color = |hex: u32| Hsla::from(rgb(hex));
        theme.font_family = SANS.into();
        theme.mono_font_family = MONO.into();
        theme.font_size = px(13.);
        theme.background = color(BACKGROUND);
        theme.foreground = color(TEXT);
        theme.muted_foreground = color(TEXT_3);
        theme.border = color(LINE);
        theme.window_border = color(LINE_STRONG);
        theme.popover = color(PANEL);
        theme.popover_foreground = color(TEXT);
        theme.accent = color(SELECTED);
        theme.accent_foreground = color(TEXT);
        theme.caret = color(ACCENT);
        theme.ring = color(ACCENT);
        theme.selection = color(0x2c4a5e);
        // The editor lies in a panel and has no frame of its own.
        let mut code = (*theme.highlight_theme).clone();
        code.style.editor_background = Some(color(PANEL));
        code.style.editor_gutter_background = Some(color(PANEL));
        code.style.editor_active_line = Some(color(HOVER));
        theme.highlight_theme = code.into();
    });
}
