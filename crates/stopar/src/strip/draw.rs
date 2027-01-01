//! Draws the strip into a picture. The window of Stopar has a library for that, but it cannot draw above a game.

use crate::theme::{BOX_LINE, MONO, PANEL, RAISED, SANS, TEXT};
use cosmic_text::{
    Attrs, Buffer, Color, Cursor, Family, FontSystem, Metrics, Shaping, SwashCache, Weight, Wrap, fontdb,
};

/// Text in one style.
#[derive(Debug, Clone, PartialEq)]
pub struct Span {
    pub text: String,
    pub color: u32,
    pub mono: bool,
    pub bold: bool,
    /// Drawn as a key of a keyboard.
    pub key: bool,
}

pub fn text(text: impl Into<String>, color: u32) -> Span {
    Span { text: text.into(), color, mono: false, bold: false, key: false }
}

pub fn key(name: &str) -> Span {
    Span { bold: true, key: true, ..text(name, TEXT) }
}

impl Span {
    pub fn bold(self) -> Self {
        Self { bold: true, ..self }
    }

    pub fn mono(self) -> Self {
        Self { mono: true, ..self }
    }
}

/// One below the other.
#[derive(Debug, Clone, PartialEq)]
pub enum Block {
    /// Wrapped on the left, and something short on the right.
    Text {
        left: Vec<Span>,
        right: Option<Span>,
        size: f32,
    },
    /// A label with lines next to it.
    Fact {
        label: String,
        lines: Vec<String>,
        color: u32,
    },
    /// Where the player writes.
    Input {
        text: String,
        cursor: usize,
    },
    Rule,
}

/// Everything the strip shows now.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct View {
    pub blocks: Vec<Block>,
    /// The color of the line around it.
    pub frame: u32,
}

/// Premultiplied, as the X server wants it.
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u32>,
}

pub const SMALL: f32 = 12.;
pub const NORMAL: f32 = 14.;
pub const LARGE: f32 = 26.;
const PAD: f32 = 12.;
const GAP: f32 = 7.;
const LABEL: f32 = 66.;
/// Almost opaque, so that it can be read above anything.
const OPACITY: f32 = 0.94;

pub struct Painter {
    fonts: FontSystem,
    cache: SwashCache,
}

impl Painter {
    pub fn new() -> Self {
        let mut db = fontdb::Database::new();
        // For writing that Inter does not have.
        db.load_system_fonts();
        for font in crate::theme::FONTS {
            db.load_font_data(font.to_vec());
        }
        let locale = std::env::var("LANG").ok().and_then(|l| Some(l.split(['.', '_']).next()?.to_owned()));
        let fonts = FontSystem::new_with_locale_and_db(locale.unwrap_or_else(|| "en".into()), db);
        Self { fonts, cache: SwashCache::new() }
    }

    fn lay(&mut self, spans: &[Span], size: f32, width: Option<f32>) -> Buffer {
        let mut buffer = Buffer::new(&mut self.fonts, Metrics::new(size, (size * 1.4).round()));
        buffer.set_wrap(Wrap::WordOrGlyph);
        buffer.set_size(width, None);
        let attrs = |(i, span): (usize, &Span)| {
            Attrs::new()
                .family(Family::Name(if span.mono { MONO } else { SANS }))
                .weight(if span.bold { Weight::SEMIBOLD } else { Weight::NORMAL })
                .color(rgba(span.color))
                .metadata(i)
        };
        // Room for the frame of a key.
        let texts: Vec<String> = spans
            .iter()
            .map(|s| if s.key { format!("\u{a0}{}\u{a0}", s.text.replace(' ', "\u{a0}")) } else { s.text.clone() })
            .collect();
        let rich = texts.iter().zip(spans.iter().enumerate()).map(|(text, span)| (text.as_str(), attrs(span)));
        buffer.set_rich_text(rich, &Attrs::new().family(Family::Name(SANS)), Shaping::Advanced, None);
        buffer.shape_until_scroll(&mut self.fonts, false);
        buffer
    }

    /// `width` and `scale` are in pixels of the screen.
    pub fn paint(&mut self, view: &View, width: f32, scale: f32) -> Picture {
        let (pad, gap) = (PAD * scale, GAP * scale);
        let inner = width - 2. * pad;
        // What to draw where, before the height is known.
        let mut parts: Vec<(f32, f32, Part)> = Vec::new();
        let mut y = pad;
        for (i, block) in view.blocks.iter().enumerate() {
            if i > 0 {
                y += gap;
            }
            match block {
                Block::Text { left, right, size } => {
                    let right = right.as_ref().map(|span| self.lay(std::slice::from_ref(span), SMALL * scale, None));
                    let taken = right.as_ref().map_or(0., |b| line_width(b) + gap);
                    let left_buffer = self.lay(left, size * scale, Some((inner - taken).max(inner / 3.)));
                    let high = height(&left_buffer);
                    if let Some(right) = right {
                        // On the same base line as the first line on the left.
                        let down = base(&left_buffer) - base(&right);
                        parts.push((pad + inner - line_width(&right), y + down, Part::Text(right, Vec::new())));
                    }
                    let keys = left.iter().enumerate().filter(|(_, s)| s.key).map(|(i, _)| i).collect();
                    parts.push((pad, y, Part::Text(left_buffer, keys)));
                    y += high;
                }
                Block::Fact { label, lines, color } => {
                    let label = self.lay(&[text(label.as_str(), crate::theme::TEXT_2)], SMALL * scale, None);
                    let value = text(lines.join("\n"), *color).mono();
                    let value = self.lay(&[value], SMALL * scale, Some(inner - LABEL * scale));
                    let high = height(&value);
                    parts.push((pad, y + base(&value) - base(&label), Part::Text(label, Vec::new())));
                    parts.push((pad + LABEL * scale, y, Part::Text(value, Vec::new())));
                    y += high - gap / 2.;
                }
                Block::Input { text: written, cursor } => {
                    let inset = 7. * scale;
                    // The space at the end gives the cursor a place in an empty line.
                    let shown = format!("{written} ");
                    let buffer = self.lay(&[text(shown, TEXT)], NORMAL * scale, Some(inner - 2. * inset));
                    let high = height(&buffer) + 2. * inset;
                    parts.push((pad, y, Part::Box(inner, high)));
                    let (x, top) = buffer.cursor_position(&Cursor::new(0, *cursor)).unwrap_or_default();
                    let cursor = (pad + inset + x, y + inset + top);
                    parts.push((pad + inset, y + inset, Part::Text(buffer, Vec::new())));
                    parts.push((cursor.0, cursor.1, Part::Cursor(NORMAL * 1.4 * scale)));
                    y += high;
                }
                Block::Rule => {
                    parts.push((pad, y, Part::Rule(inner)));
                    y += scale;
                }
            }
        }
        let (w, h) = (width.round().max(1.) as u32, (y + pad).ceil() as u32);
        let mut canvas = Canvas { width: w, height: h, pixels: vec![0; (w * h) as usize] };
        let line = scale.round().max(1.);
        let (fw, fh, radius) = (w as f32, h as f32, 7. * scale);
        canvas.rounded(0., 0., fw, fh, radius, view.frame, 1.);
        canvas.clear_inside(line, line, fw - 2. * line, fh - 2. * line, radius - line);
        canvas.rounded(line, line, fw - 2. * line, fh - 2. * line, radius - line, PANEL, OPACITY);
        for (x, y, part) in &parts {
            self.draw(&mut canvas, *x, *y, part, scale);
        }
        Picture { width: w, height: h, pixels: canvas.pixels }
    }

    fn draw(&mut self, canvas: &mut Canvas, x: f32, y: f32, part: &Part, scale: f32) {
        let line = scale.round().max(1.);
        match part {
            Part::Rule(width) => canvas.rounded(x, y.round(), *width, line, 0., crate::theme::LINE_STRONG, 1.),
            Part::Cursor(high) => {
                canvas.rounded(x.round(), y, (1.5 * scale).round().max(1.), *high, 0., crate::theme::ACCENT, 1.);
            }
            Part::Box(w, h) => {
                canvas.rounded(x, y, *w, *h, 4. * scale, crate::theme::ACCENT_LINE, 1.);
                canvas.rounded(x + line, y + line, w - 2. * line, h - 2. * line, 3. * scale, RAISED, 1.);
            }
            Part::Text(buffer, keys) => {
                for run in buffer.layout_runs() {
                    for key in keys {
                        let glyphs = run.glyphs.iter().filter(|g| g.metadata == *key);
                        let ends = glyphs.fold(None, |ends: Option<(f32, f32)>, g| {
                            let (from, to) = ends.unwrap_or((g.x, g.x));
                            Some((from.min(g.x), to.max(g.x + g.w)))
                        });
                        let Some((from, to)) = ends else { continue };
                        let (top, high) = (y + run.line_top + scale, run.line_height - 2. * scale);
                        canvas.rounded(x + from, top, to - from, high, 3. * scale, BOX_LINE, 1.);
                        let (top, high) = (top + line, high - 2. * line);
                        canvas.rounded(x + from + line, top, to - from - 2. * line, high, 2. * scale, RAISED, 1.);
                    }
                    for glyph in run.glyphs {
                        let color = glyph.color_opt.unwrap_or(rgba(TEXT));
                        let at = glyph.physical((x, y + run.line_y), 1.);
                        self.cache.with_pixels(&mut self.fonts, at.cache_key, color, |dx, dy, c| {
                            canvas.blend(at.x + dx, at.y + dy, [c.r(), c.g(), c.b()], f32::from(c.a()) / 255.);
                        });
                    }
                }
            }
        }
    }
}

enum Part {
    /// With the numbers of spans that are keys.
    Text(Buffer, Vec<usize>),
    Box(f32, f32),
    Cursor(f32),
    Rule(f32),
}

fn rgba(hex: u32) -> Color {
    Color::rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

fn height(buffer: &Buffer) -> f32 {
    buffer.layout_runs().map(|run| run.line_top + run.line_height).fold(0., f32::max)
}

fn line_width(buffer: &Buffer) -> f32 {
    buffer.layout_runs().map(|run| run.line_w).fold(0., f32::max).ceil()
}

fn base(buffer: &Buffer) -> f32 {
    buffer.layout_runs().next().map_or(0., |run| run.line_y)
}

struct Canvas {
    width: u32,
    height: u32,
    pixels: Vec<u32>,
}

impl Canvas {
    fn blend(&mut self, x: i32, y: i32, color: [u8; 3], alpha: f32) {
        if x < 0 || y < 0 || x >= self.width as i32 || y >= self.height as i32 || alpha <= 0. {
            return;
        }
        let pixel = &mut self.pixels[(y as u32 * self.width + x as u32) as usize];
        let below = pixel.to_be_bytes();
        let over = |new: f32, old: u8| (new * alpha + f32::from(old) * (1. - alpha)).round().min(255.) as u8;
        let [r, g, b] = color.map(f32::from);
        *pixel = u32::from_be_bytes([over(255., below[0]), over(r, below[1]), over(g, below[2]), over(b, below[3])]);
    }

    /// Calls `each` with how much of a pixel lies in the rectangle.
    fn covered(&mut self, rect: [f32; 4], radius: f32, mut each: impl FnMut(&mut Self, i32, i32, f32)) {
        let [x, y, w, h] = rect;
        if w <= 0. || h <= 0. {
            return;
        }
        let radius = radius.clamp(0., w.min(h) / 2.);
        for py in y.floor() as i32..(y + h).ceil() as i32 {
            for px in x.floor() as i32..(x + w).ceil() as i32 {
                let (cx, cy) = (px as f32 + 0.5 - x - w / 2., py as f32 + 0.5 - y - h / 2.);
                let (dx, dy) = (cx.abs() - w / 2. + radius, cy.abs() - h / 2. + radius);
                let distance = dx.max(0.).hypot(dy.max(0.)) + dx.max(dy).min(0.) - radius;
                each(self, px, py, (0.5 - distance).clamp(0., 1.));
            }
        }
    }

    #[expect(clippy::too_many_arguments)]
    fn rounded(&mut self, x: f32, y: f32, w: f32, h: f32, radius: f32, color: u32, alpha: f32) {
        let [_, r, g, b] = color.to_be_bytes();
        self.covered([x, y, w, h], radius, |canvas, px, py, share| canvas.blend(px, py, [r, g, b], share * alpha));
    }

    /// Makes it transparent again, so that only the frame is left.
    fn clear_inside(&mut self, x: f32, y: f32, w: f32, h: f32, radius: f32) {
        self.covered([x, y, w, h], radius, |canvas, px, py, share| {
            if px >= 0 && py >= 0 && px < canvas.width as i32 && py < canvas.height as i32 {
                let pixel = &mut canvas.pixels[(py as u32 * canvas.width + px as u32) as usize];
                let less = pixel.to_be_bytes().map(|part| (f32::from(part) * (1. - share)).round() as u8);
                *pixel = u32::from_be_bytes(less);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_text_makes_the_strip_higher_and_never_wider() {
        let mut painter = Painter::new();
        let mut paint = |words: &str, scale: f32| {
            let left = vec![text(words, TEXT), key("Delete")];
            let block = Block::Text { left, right: Some(text("3:20 left", TEXT)), size: NORMAL };
            let input = Block::Input { text: words.into(), cursor: words.len() };
            painter.paint(&View { blocks: vec![block, Block::Rule, input], frame: BOX_LINE }, 400. * scale, scale)
        };
        let (short, long) = (paint("Ready", 1.), paint(&"Příliš žluťoučký kůň ".repeat(20), 1.));
        assert_eq!((short.width, long.width), (400, 400));
        assert!(long.height > 3 * short.height, "{} {}", short.height, long.height);
        let large = paint("Ready", 2.);
        assert!(large.width == 800 && large.height.abs_diff(2 * short.height) < 8, "{}", large.height);
        // The corners are empty, the middle is not, and no color is stronger than its opacity.
        assert_eq!(short.pixels[0], 0);
        for pixel in &short.pixels {
            let [a, r, g, b] = pixel.to_be_bytes();
            assert!(r.max(g).max(b) <= a.saturating_add(1), "{pixel:x}");
        }
        assert!(short.pixels[(short.width * short.height / 2 + 200) as usize] >> 24 > 230);
    }

    #[test]
    fn a_word_without_spaces_is_broken() {
        let mut painter = Painter::new();
        let block = Block::Fact { label: "New".into(), lines: vec!["9".repeat(300)], color: TEXT };
        let picture = painter.paint(&View { blocks: vec![block], frame: 0 }, 300., 1.);
        // Nothing is drawn over the right edge.
        let right = (0..picture.height).map(|y| picture.pixels[(y * picture.width + picture.width - 6) as usize]);
        assert!(picture.height > 80 && right.collect::<std::collections::HashSet<_>>().len() < 5);
    }
}
