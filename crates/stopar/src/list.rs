//! Position in a list of rows of the same height.
//!
//! Results can have hundreds of millions of rows. Pixels are stored as `f32`, which could not tell
//! neighbouring rows apart there, so the position is kept in rows and only the visible ones exist.

use gpui_kit::*;
use std::{cell::Cell, ops::Range, rc::Rc};

const THUMB: f32 = 28.;

pub struct ListView {
    pub focus: FocusHandle,
    pub count: usize,
    pub row: f32,
    /// First visible row; the fraction is the part that is scrolled out.
    top: f64,
    pub cursor: usize,
    /// The other end of the selection.
    anchor: usize,
    bounds: Rc<Cell<Bounds<Pixels>>>,
    /// Where in the thumb the pointer holds it.
    pub grabbed: Option<f32>,
}

impl ListView {
    pub fn new(row: f32, cx: &mut App) -> Self {
        Self {
            focus: cx.focus_handle(),
            count: 0,
            row,
            top: 0.,
            cursor: 0,
            anchor: 0,
            bounds: Rc::default(),
            grabbed: None,
        }
    }

    fn height(&self) -> f32 {
        self.bounds.get().size.height.into()
    }

    /// Rows that fit, including the unfinished one.
    fn page(&self) -> f64 {
        f64::from(self.height() / self.row)
    }

    fn limit(&self) -> f64 {
        (self.count as f64 - self.page()).max(0.)
    }

    pub fn set_count(&mut self, count: usize) {
        self.count = count;
        self.top = self.top.min(self.limit());
        self.cursor = self.cursor.min(count.saturating_sub(1));
        self.anchor = self.anchor.min(count.saturating_sub(1));
    }

    pub fn reset(&mut self) {
        (self.top, self.cursor, self.anchor) = (0., 0, 0);
    }

    pub fn visible(&self) -> Range<usize> {
        let first = self.top as usize;
        first..((self.top + self.page()).ceil() as usize).min(self.count)
    }

    /// How far above the edge the first visible row starts.
    pub fn shift(&self) -> Pixels {
        px(-(self.top.fract() as f32) * self.row)
    }

    pub fn scroll(&mut self, by: Pixels) {
        self.top = (self.top - f64::from(f32::from(by) / self.row)).clamp(0., self.limit());
    }

    pub fn selected(&self) -> Range<usize> {
        if self.count == 0 { 0..0 } else { self.cursor.min(self.anchor)..self.cursor.max(self.anchor) + 1 }
    }

    pub fn select(&mut self, index: usize, extend: bool) {
        self.cursor = index.min(self.count.saturating_sub(1));
        if !extend {
            self.anchor = self.cursor;
        }
        let whole = self.page().floor().max(1.);
        self.top = self.top.clamp((self.cursor as f64 + 1. - whole).max(0.), self.cursor as f64);
        self.top = self.top.min(self.limit());
    }

    pub fn step(&mut self, by: isize, extend: bool) {
        self.select(self.cursor.saturating_add_signed(by), extend);
    }

    pub fn page_rows(&self) -> isize {
        (self.page() as isize - 1).max(1)
    }

    /// Offset and length of the thumb of the scrollbar, if everything does not fit.
    pub fn thumb(&self) -> Option<(f32, f32)> {
        let (height, limit) = (self.height(), self.limit());
        if limit <= 0. || height < 2. * THUMB {
            return None;
        }
        let length = (height * (self.page() / self.count as f64) as f32).max(THUMB);
        Some(((height - length) * (self.top / limit) as f32, length))
    }

    /// Moves the thumb so that it stays under the pointer.
    pub fn drag(&mut self, pointer: Pixels) {
        let (Some(held), Some((_, length))) = (self.grabbed, self.thumb()) else { return };
        let at = f32::from(pointer - self.bounds.get().top()) - held;
        self.top = f64::from((at / (self.height() - length)).clamp(0., 1.)) * self.limit();
    }

    pub fn grab(&mut self, pointer: Pixels) {
        let Some((start, length)) = self.thumb() else { return };
        let at = f32::from(pointer - self.bounds.get().top());
        // Pressing beside the thumb brings its middle there.
        self.grabbed = Some(if (start..start + length).contains(&at) { at - start } else { length / 2. });
        self.drag(pointer);
    }

    /// Remembers the size of the element it is put in.
    pub fn measure(&self) -> impl IntoElement + use<> {
        let bounds = self.bounds.clone();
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

    #[cfg(test)]
    fn set_height(&self, height: f32) {
        self.bounds.set(Bounds { origin: point(px(0.), px(0.)), size: size(px(100.), px(height)) });
    }
}

#[cfg(test)]
mod tests {
    // Everything from GPUI would include its own `test` in place of the standard one.
    use super::{ListView, THUMB};
    use gpui_kit::{TestAppContext, px};

    #[gpui_kit::test]
    fn huge_lists_keep_every_row_reachable(cx: &mut TestAppContext) {
        let mut list = cx.update(|cx| ListView::new(25., cx));
        list.set_height(250.);
        list.set_count(271_000_000);
        assert_eq!(list.visible(), 0..10);
        list.select(200_000_001, false);
        assert_eq!(list.visible(), 199_999_992..200_000_002);
        list.scroll(px(-25.));
        assert_eq!(list.visible(), 199_999_993..200_000_003);
        list.scroll(px(10.));
        assert_eq!(list.visible(), 199_999_992..200_000_003);
        assert!((f32::from(list.shift()) + 15.).abs() < 0.01, "{:?}", list.shift());
        list.select(usize::MAX, false);
        assert_eq!((list.visible().end, list.cursor), (271_000_000, 270_999_999));
        let (start, length) = list.thumb().unwrap();
        assert_eq!((start + length, length), (250., THUMB));
        list.grab(px(249.));
        list.drag(px(-50.));
        assert_eq!(list.visible(), 0..10);
    }

    #[gpui_kit::test]
    fn selection_and_short_lists(cx: &mut TestAppContext) {
        let mut list = cx.update(|cx| ListView::new(25., cx));
        list.set_height(110.);
        assert_eq!((list.selected(), list.visible(), list.thumb()), (0..0, 0..0, None));
        list.set_count(20);
        list.select(5, false);
        list.step(2, true);
        assert_eq!(list.selected(), 5..8);
        list.step(-4, true);
        assert_eq!((list.selected(), list.cursor), (3..6, 3));
        assert_eq!(list.visible().start, 3);
        list.set_count(4);
        assert_eq!((list.selected(), list.visible()), (3..4, 0..4));
        list.scroll(px(-500.));
        assert_eq!(list.visible(), 0..4);
    }
}
