//! Title bar, status bar, notices and menus.

use crate::{
    dialogs::Modal,
    form::{How, Mode, NUMBERS, PATTERNS, RELATIONS},
    theme::*,
    widgets::*,
    window::{Main, MenuOf, View},
};
use gpui_kit::{prelude::*, *};
use stopar_app::{Bits, Command, EntryKind, JobState, Runtime};

const MARK_LIGHT: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32"><path d="M2 20h10v10H2zM4 18V6h10v4H8v8z"/></svg>"##;
const MARK_BLUE: &[u8] =
    br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32"><path d="M16 2h14v14H16z"/></svg>"##;

pub fn runtime(runtime: Runtime, bits: Option<Bits>) -> String {
    let name = match runtime {
        Runtime::Native => "Native",
        Runtime::Wine => "Wine",
        Runtime::Proton => "Proton",
    };
    match bits {
        Some(Bits::B64) => format!("{name}, 64-bit"),
        Some(Bits::B32) => format!("{name}, 32-bit"),
        None => name.to_owned(),
    }
}

impl Main {
    pub fn title_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let mark = |data: &'static [u8], color: u32| {
            svg().data(data).absolute().inset_0().size(px(16.)).text_color(rgb(color))
        };
        let brand = row()
            .gap(px(8.))
            .font_weight(FontWeight::SEMIBOLD)
            .child(div().relative().size(px(16.)).child(mark(MARK_LIGHT, TEXT)).child(mark(MARK_BLUE, ACCENT)))
            .child("Stopar");
        let short = window.viewport_size().width < px(1000.);
        let chip = row()
            .id("process")
            .role(Role::Button)
            .aria_label("Choose a process")
            .h(px(28.))
            .min_w_0()
            .gap(px(8.))
            .px(px(8.))
            .border_1()
            .border_color(rgb(LINE))
            .rounded(px(5.))
            .bg(rgb(PANEL))
            .hover(|s| s.bg(rgb(RAISED)))
            .when(self.tab(), |this| this.tab_index(0).focus_visible(|s| s.shadow(ring())))
            .on_click(cx.listener(|this, _, window, cx| this.open_picker(window, cx)))
            .map(|this| match &self.status {
                None => this.text_color(rgb(TEXT_2)).child("No process"),
                Some(status) => {
                    let color = if status.running { OK } else { ERROR };
                    this.child(div().size(px(6.)).rounded(px(3.)).flex_shrink_0().bg(rgb(color)))
                        .child(mono(status.process.file.clone()).max_w(px(300.)))
                        .when(!short, |this| {
                            this.child(div().text_color(rgb(TEXT_3)).child(status.process.pid.to_string()))
                        })
                        .child(
                            line(if status.running {
                                runtime(status.process.runtime, Some(status.bits))
                            } else {
                                "has ended".into()
                            })
                            .flex_shrink_0()
                            .text_color(rgb(TEXT_2)),
                        )
                }
            })
            .child(icon("chevron-down").text_color(rgb(TEXT_3)));
        let views = [
            (View::Scan, "Scan", "crosshair"),
            (View::Memory, "Memory", "binary"),
            (View::Pointers, "Pointers", "route"),
        ];
        let views = views.map(|(view, label, name)| {
            let on = self.view == view;
            row()
                .id(label)
                .role(Role::Tab)
                .aria_label(label)
                .h(px(28.))
                .px(px(10.))
                .gap(px(8.))
                .rounded(px(5.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(if on { TEXT } else { TEXT_2 }))
                .when(on, |this| this.bg(rgb(RAISED)))
                .hover(|s| s.text_color(rgb(TEXT)))
                .when(self.tab(), |this| this.tab_index(0).focus_visible(focused))
                .on_click(cx.listener(move |this, _, window, cx| match view {
                    View::Scan => this.show_scan(window, cx),
                    View::Memory => this.show_memory(window, cx),
                    View::Pointers => this.show_pointers(window, cx),
                }))
                .child(icon(name).text_color(rgb(if on { TEXT } else { TEXT_2 })))
                .child(label)
        });
        let views = (!self.at_start()).then(|| {
            row()
                .flex_shrink_0()
                .gap(px(2.))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .children(views)
        });
        let narrow = window.viewport_size().width < NARROW;
        let search = row()
            .id("palette")
            .role(Role::Button)
            .aria_label("Go to address or command")
            .flex_shrink_0()
            .h(px(28.))
            .w(px(if narrow { 30. } else { 268. }))
            .when(narrow, |this| this.justify_center())
            .when(!narrow, |this| this.pl(px(8.)).pr(px(6.)))
            .gap(px(8.))
            .border_1()
            .border_color(rgb(LINE))
            .rounded(px(5.))
            .text_color(rgb(TEXT_3))
            .hover(|s| s.bg(rgb(PANEL)))
            .when(self.tab(), |this| this.tab_index(0).focus_visible(focused))
            .on_click(cx.listener(|this, _, window, cx| this.open_palette(window, cx)))
            .child(icon("search").text_color(rgb(TEXT_3)))
            .when(!narrow, |this| this.child(line("Go to address or command").flex_1()).child(kbd("Ctrl K")));
        // With a frame from the window manager, its buttons would be there twice.
        let own_frame = matches!(window.window_decorations(), Decorations::Client { .. });
        let control = |id: &'static str, label: &'static str, name: &'static str| {
            div()
                .id(id)
                .role(Role::Button)
                .aria_label(label)
                .flex()
                .items_center()
                .justify_center()
                .size(px(28.))
                .rounded(px(5.))
                .hover(|s| s.bg(rgb(RAISED)))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(icon(name).text_color(rgb(TEXT_2)))
        };
        let supported = window.window_controls();
        row()
            .id("title")
            .flex_shrink_0()
            .h(px(TITLE))
            .pl(px(12.))
            .pr(px(8.))
            .gap(px(12.))
            .on_mouse_down(MouseButton::Left, |event, window, _| {
                if event.click_count == 2 { window.zoom_window() } else { window.start_window_move() }
            })
            .on_mouse_down(MouseButton::Right, |event, window, _| window.show_window_menu(event.position))
            .child(brand)
            .child(div().min_w_0().on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()).child(chip))
            .children(views)
            .child(space())
            .child(self.agents_button(short, cx))
            .children(self.speed_button(short, cx))
            .child(div().on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()).child(search))
            .when(own_frame, |this| {
                this.child(
                    row()
                        .gap(px(2.))
                        .when(supported.minimize, |this| {
                            this.child(control("minimize", "Minimize", "minus").on_click(|_, w, _| w.minimize_window()))
                        })
                        .when(supported.maximize, |this| {
                            this.child(control("maximize", "Maximize", "square").on_click(|_, w, _| w.zoom_window()))
                        })
                        .child(control("close", "Close", "x").on_click(cx.listener(|this, _, w, cx| this.quit(w, cx)))),
                )
            })
    }

    pub fn status_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let running = self.status.as_ref().is_some_and(|s| s.running);
        let keys: &[(&str, &str)] = if matches!(self.modal, Some(Modal::Change(_))) {
            &[("Enter", "Refuse"), ("Esc", "Refuse"), ("Tab", "Next")]
        } else if matches!(self.modal, Some(Modal::Speed(_))) {
            &[("Enter", "Set"), ("Tab", "Next"), ("Esc", "Close"), ("Alt +", "Faster"), ("Alt -", "Slower")]
        } else if self.modal.is_some() {
            &[("Enter", "Confirm"), ("Esc", "Cancel"), ("Tab", "Next")]
        } else if self.at_start() {
            &[("↑ ↓", "Select"), ("Tab", "Next"), ("Enter", "Open"), ("Ctrl K", "Commands")]
        } else if self.editing.is_some() {
            &[("Enter", "Write value"), ("Esc", "Cancel")]
        } else if self.view == View::Memory {
            self.memory_keys(window, cx)
        } else if self.view == View::Pointers {
            self.path_keys(window)
        } else if self.results.focus.is_focused(window) {
            &[("Enter", "Add to table"), ("F2", "Edit value"), ("Shift ↓", "Select more"), ("Ctrl F", "Filter")]
        } else if self.entries.focus.is_focused(window)
            && self.current_entry().is_some_and(|e| matches!(e.kind, stopar_app::EntryKind::Script { .. }))
        {
            &[("Space", "Turn on or off"), ("Enter", "Show script"), ("Shift F2", "Rename"), ("Del", "Remove")]
        } else if self.entries.focus.is_focused(window) {
            &[("Space", "Freeze"), ("F2", "Edit value"), ("Enter", "Edit entry"), ("Del", "Remove")]
        } else if !running {
            &[("Ctrl P", "Choose a process"), ("Ctrl K", "Commands")]
        } else if self.mode == Mode::Snapshots {
            &[("Ctrl 1", "Snapshot before"), ("Ctrl 2", "Snapshot after"), ("Enter", "Compare"), ("Alt 2", "Results")]
        } else if self.first() {
            &[("Enter", "First scan"), ("Alt 3", "Address table"), ("Ctrl K", "Commands")]
        } else {
            &[("Enter", "Next scan"), ("Alt 2", "Results"), ("Alt 3", "Address table"), ("Ctrl K", "Commands")]
        };
        let keys = keys.iter().map(|(key, what)| row().gap(px(5.)).child(kbd(*key)).child(*what));
        let right = self.summary(cx);
        row()
            .flex_shrink_0()
            .h(px(26.))
            .px(px(12.))
            .gap(px(16.))
            .text_size(px(11.5))
            .text_color(rgb(TEXT_3))
            .whitespace_nowrap()
            .children(keys)
            .child(space())
            .children(self.agents_free(cx))
            .children(self.agents_doing())
            .child(line(right))
    }

    fn summary(&self, _: &mut Context<Self>) -> String {
        if self.view == View::Pointers {
            return self.path_summary();
        }
        if self.view == View::Memory {
            let running = self.status.as_ref().is_some_and(|s| s.running);
            return if running { "Reading live".into() } else { "The game does not run".into() };
        }
        if self.status.is_none() {
            return String::new();
        }
        let snapshots = self.info.as_ref().filter(|i| !i.snapshots.is_empty() && self.mode == Mode::Snapshots);
        match (&self.job, snapshots) {
            (JobState::Running { .. }, _) if self.watching => "Watching the results, do nothing in the game".into(),
            (JobState::Running { progress, .. }, _) => format!("Reading memory, {:.0} %", progress * 100.),
            (_, Some(info)) => {
                let count = info.snapshots.len();
                let plural = if count == 1 { "" } else { "s" };
                format!("{count} snapshot{plural}, {} on disk", megabytes(info.disk_used))
            }
            (JobState::Finished(s), _) if s.paths => String::new(),
            (JobState::Finished(s), _) if s.stats.bytes_read > 0 => {
                let read = s.stats.bytes_read;
                // A next scan often reads only a few values.
                let mut text = match read >= 1_000_000 {
                    true => format!("Scanned {} in {}", megabytes(read), seconds(s.elapsed)),
                    false => format!("Scanned in {}", seconds(s.elapsed)),
                };
                if s.stats.bytes_failed > 0 {
                    text.push_str(&format!(", {} could not be read", megabytes(s.stats.bytes_failed)));
                }
                text
            }
            _ => String::new(),
        }
    }

    pub fn notice_layer(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let notice = self.notice.as_ref()?;
        let color = if notice.error { ERROR } else { LINE_STRONG };
        let action = notice.action.clone();
        let content = row()
            .id("notice")
            .role(Role::Status)
            .aria_label(notice.text.clone())
            .occlude()
            .max_w(px(640.))
            .min_h(px(36.))
            .pl(px(12.))
            .pr(px(6.))
            .py(px(5.))
            .gap(px(10.))
            .border_1()
            .border_color(rgb(color))
            .rounded(px(6.))
            .bg(rgb(RAISED))
            .child(div().min_w_0().child(notice.text.clone()))
            .children(action.map(|(label, command)| {
                Button::new("notice-action", label).small().build(cx.listener(move |this, _, window, cx| {
                    this.notice = None;
                    this.run(command.clone(), window, cx, |_, _, _, _| {});
                }))
            }))
            .child(
                div()
                    .id("notice-close")
                    .role(Role::Button)
                    .aria_label("Close the message")
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(24.))
                    .flex_shrink_0()
                    .rounded(px(4.))
                    .hover(|s| s.bg(rgb(LINE)))
                    .child(icon("x").text_color(rgb(TEXT_2)))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.notice = None;
                        cx.notify();
                    })),
            );
        let place = div().absolute().left_0().right_0().bottom(px(34.)).flex().justify_center().child(content);
        Some(deferred(place).with_priority(30).into_any_element())
    }

    /// Texts of a menu and the index of the chosen one.
    fn menu_items(&self, of: MenuOf) -> (Vec<SharedString>, usize) {
        let named = |all: &[&'static str], now: &str| {
            (all.iter().map(|n| (*n).into()).collect(), all.iter().position(|n| *n == now).unwrap_or(0))
        };
        // The choice of the user stays as it is and comes back with a new scan.
        let running = self.info.as_ref().filter(|i| !i.steps.is_empty()).and_then(|i| i.value_type);
        if let (MenuOf::Type, Some(name)) = (of, crate::form::shown_type(self.mode, running)) {
            return (vec![name.into()], 0);
        }
        match of {
            MenuOf::How => {
                let all = How::all(self.first(), self.mode);
                let now = all.iter().position(|h| *h == self.how).unwrap_or(0);
                (all.iter().map(|h| h.label().into()).collect(), now)
            }
            MenuOf::Type if self.mode == Mode::Bytes => named(&PATTERNS, self.pattern_name),
            MenuOf::Type => named(&NUMBERS, self.type_name),
            MenuOf::Relation => {
                let now = RELATIONS.iter().position(|(r, _)| *r == self.relation).unwrap_or(0);
                (RELATIONS.iter().map(|(_, label)| (*label).into()).collect(), now)
            }
            MenuOf::PathSearch | MenuOf::PathDepth | MenuOf::PathOffset | MenuOf::PathModules => self.path_menu(of),
            MenuOf::HexColumns => {
                let now = crate::hex::COLUMNS.iter().position(|(kind, _)| *kind == self.memory.hex.columns);
                (crate::hex::COLUMNS.iter().map(|(_, name)| (*name).into()).collect(), now.unwrap_or(0))
            }
            MenuOf::Watches => {
                let hits = &self.memory.hits;
                (hits.all.iter().map(|w| crate::hits::title(w).into()).collect(), hits.position())
            }
            MenuOf::LuaItems => (self.lua_menu_rows().into_iter().map(|(text, ..)| text).collect(), usize::MAX),
            MenuOf::Columns => (NUMBERS[..6].iter().map(|n| (*n).into()).collect(), usize::MAX),
            MenuOf::EntryType | MenuOf::EntryGroup => match &self.modal {
                Some(Modal::Entry(entry)) if of == MenuOf::EntryType => {
                    named(&crate::dialogs::ENTRY_TYPES, entry.type_name)
                }
                Some(Modal::Entry(entry)) => {
                    let groups = self.groups(entry.key);
                    let now = groups.iter().position(|(key, _)| *key == entry.parent).unwrap_or(0);
                    (groups.into_iter().map(|(_, name)| name).collect(), now)
                }
                _ => (Vec::new(), 0),
            },
        }
    }

    pub fn menu_current(&self, of: MenuOf) -> usize {
        match self.menu_items(of) {
            (_, usize::MAX) => 0,
            (_, now) => now,
        }
    }

    fn choose(&mut self, of: MenuOf, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if of == MenuOf::LuaItems {
            // The script may have changed its menu since it was opened.
            let chosen = self.lua_menu_rows().get(index).and_then(|(.., id)| *id);
            if let Some(id) = chosen {
                self.choose_lua_item(id, window, cx);
                self.close_menu(window, cx);
            }
            return;
        }
        match of {
            MenuOf::How => self.how = How::all(self.first(), self.mode)[index],
            MenuOf::Type if self.mode == Mode::Bytes => self.pattern_name = PATTERNS[index],
            MenuOf::Type => {
                self.type_name = NUMBERS[index];
                self.settings.scan.value_type = self.type_name.into();
                self.settings_changed(cx);
            }
            MenuOf::Relation => self.relation = RELATIONS[index].0,
            MenuOf::PathSearch | MenuOf::PathDepth | MenuOf::PathOffset | MenuOf::PathModules => {
                self.choose_path_option(of, index);
            }
            MenuOf::HexColumns => self.memory.hex.columns = crate::hex::COLUMNS[index].0,
            MenuOf::Watches => self.memory.hits.show(index),
            MenuOf::LuaItems => {}
            MenuOf::Columns => {
                let name = NUMBERS[index];
                match self.settings.columns.iter().position(|c| c == name) {
                    Some(at) => drop(self.settings.columns.remove(at)),
                    None => self.settings.columns.push(name.into()),
                }
                self.settings_changed(cx);
                // Several columns are often changed at once.
                cx.notify();
                return;
            }
            MenuOf::EntryType | MenuOf::EntryGroup => {
                let groups =
                    if let Some(Modal::Entry(entry)) = &self.modal { self.groups(entry.key) } else { Vec::new() };
                if let Some(Modal::Entry(entry)) = &mut self.modal {
                    if of == MenuOf::EntryType {
                        entry.type_name = crate::dialogs::ENTRY_TYPES[index];
                    } else {
                        entry.parent = groups[index].0;
                    }
                }
            }
        }
        self.close_menu(window, cx);
        if matches!(of, MenuOf::PathSearch | MenuOf::PathDepth | MenuOf::PathOffset | MenuOf::PathModules) {
            // Enter then starts the search.
            self.focus_paths(window, cx);
        }
        if matches!(of, MenuOf::How | MenuOf::Type | MenuOf::Relation) {
            // The next step is a value, or Enter.
            self.focus_scan(window, cx);
        }
        self.entry_changed(window, cx);
    }

    /// Groups an entry can be in; not itself and what is inside it.
    pub fn groups(&self, key: Option<stopar_app::Key>) -> Vec<(Option<stopar_app::Key>, SharedString)> {
        let mut out = vec![(None, "No group".into())];
        let Some(table) = &self.table else { return out };
        let mut inside = vec![false; table.entries.len()];
        for (i, entry) in table.entries.iter().enumerate() {
            inside[i] = Some(entry.key) == key || entry.parent.is_some_and(|p| inside[p]);
            if entry.kind == EntryKind::Group && !inside[i] {
                out.push((Some(entry.key), format!("{}{}", "    ".repeat(entry.depth), entry.description).into()));
            }
        }
        out
    }

    /// The list under a button; the button must be `relative`.
    fn menu(&self, of: MenuOf, cx: &mut Context<Self>) -> Option<AnyElement> {
        const SHOWN: usize = 14;
        let menu = self.menu.as_ref().filter(|m| m.of == of)?;
        let (items, now) = self.menu_items(of);
        let count = items.len();
        if count == 0 {
            return None;
        }
        let from_script = if of == MenuOf::LuaItems { self.lua_menu_rows() } else { Vec::new() };
        let first = menu.cursor.saturating_sub(SHOWN - 1);
        let rows = items.into_iter().enumerate().skip(first).take(SHOWN).map(|(i, text)| {
            let of_script = from_script.get(i);
            let on = match of_script {
                Some((_, checked, _)) => *checked,
                None if of == MenuOf::Columns => self.settings.columns.iter().any(|c| *c == *text),
                None => i == now,
            };
            let usable = of_script.is_none_or(|(.., id)| id.is_some());
            row()
                .id(("menu", i))
                .role(Role::MenuItem)
                .aria_label(text.clone())
                .h(px(26.))
                .px(px(8.))
                .gap(px(8.))
                .rounded(px(4.))
                .when(i == menu.cursor, |this| this.bg(rgb(SELECTED)))
                .hover(|s| s.bg(rgb(SELECTED_IDLE)))
                .child(
                    div()
                        .size(px(12.))
                        .flex_shrink_0()
                        .when(on, |this| this.child(icon("check").size(px(12.)).text_color(rgb(ACCENT)))),
                )
                .child(line(text).when(!usable, |this| this.text_color(rgb(TEXT_3))))
                .on_click(cx.listener(move |this, _, window, cx| this.choose(of, i, window, cx)))
        });
        let list = column()
            .id("menu-list")
            .occlude()
            .track_focus(&menu.focus)
            .min_w(px(150.))
            .max_w(px(320.))
            .p(px(4.))
            .border_1()
            .border_color(rgb(LINE_STRONG))
            .rounded(px(6.))
            .bg(rgb(PANEL))
            .shadow(vec![BoxShadow {
                color: Hsla { a: 0.4, ..black() },
                offset: point(px(0.), px(4.)),
                blur_radius: px(12.),
                spread_radius: px(0.),
                inset: false,
            }])
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                let Some(cursor) = this.menu.as_ref().map(|m| m.cursor) else { return };
                let to = match event.keystroke.key.as_str() {
                    "up" => cursor.checked_sub(1).unwrap_or(count - 1),
                    "down" => (cursor + 1) % count,
                    "home" => 0,
                    "end" => count - 1,
                    "enter" | "space" => {
                        this.choose(of, cursor, window, cx);
                        cx.stop_propagation();
                        return;
                    }
                    _ => return,
                };
                if let Some(menu) = &mut this.menu {
                    menu.cursor = to;
                }
                cx.stop_propagation();
                cx.notify();
            }))
            .on_mouse_down_out(cx.listener(|this, _, window, cx| {
                // The button that opened it closes it by itself.
                cx.on_next_frame(window, |this, window, cx| {
                    if this.menu.as_ref().is_some_and(|m| m.focus.is_focused(window)) {
                        this.close_menu(window, cx);
                    }
                });
                let _ = this;
            }))
            .when(of == MenuOf::LuaItems, |this| {
                let table = self.table.as_ref().and_then(|t| t.path.as_deref()).map(crate::table::file_name);
                let text = format!("From the script of {}", table.unwrap_or_else(|| "the table".into()));
                this.child(div().px(px(8.)).py(px(4.)).text_size(px(12.)).text_color(rgb(TEXT_3)).child(line(text)))
            })
            .children(rows);
        // Below the button, whatever its height.
        let place = deferred(anchored().snap_to_window_with_margin(px(8.)).child(div().pt(px(4.)).child(list)));
        Some(div().absolute().left_0().top_full().child(place.with_priority(20)).into_any_element())
    }

    /// A button that shows the chosen value and opens a menu.
    pub fn select(&self, of: MenuOf, label: &'static str, enabled: bool, cx: &mut Context<Self>) -> Div {
        let (items, now) = self.menu_items(of);
        let text = items.get(now).cloned().unwrap_or_default();
        let tab = self.tab() || matches!(of, MenuOf::EntryType | MenuOf::EntryGroup);
        column()
            .relative()
            .min_w_0()
            .child(
                row()
                    .id(label)
                    .role(Role::ComboBox)
                    .aria_label(label)
                    .h(px(30.))
                    .px(px(9.))
                    .gap(px(8.))
                    .border_1()
                    .border_color(rgb(if enabled { LINE_STRONG } else { LINE }))
                    .rounded(px(5.))
                    .bg(rgb(BACKGROUND))
                    .text_color(rgb(if enabled { TEXT } else { TEXT_3 }))
                    .child(line(SharedString::from(text.trim().to_owned())).flex_1())
                    .when(enabled, |this| {
                        this.child(icon("chevron-down").text_color(rgb(TEXT_3)))
                            .hover(|s| s.border_color(rgb(BOX_LINE)))
                            .when(tab, |this| {
                                this.tab_index(0).focus_visible(|s| s.border_color(rgb(ACCENT)).shadow(ring()))
                            })
                            .on_click(cx.listener(move |this, _, window, cx| this.toggle_menu(of, window, cx)))
                    }),
            )
            .children(self.menu(of, cx))
    }

    /// The menu of columns under its own button.
    pub fn columns_button(&self, cx: &mut Context<Self>) -> Div {
        self.menu_button("columns", "Types", MenuOf::Columns, cx)
    }

    pub fn menu_button(
        &self,
        id: &'static str,
        label: impl Into<SharedString>,
        of: MenuOf,
        cx: &mut Context<Self>,
    ) -> Div {
        column()
            .relative()
            .child(
                Button::new(id, label)
                    .ghost()
                    .small()
                    .icon("chevron-down")
                    .tab(self.tab())
                    .build(cx.listener(move |this, _, window, cx| this.toggle_menu(of, window, cx)))
                    .flex_row_reverse(),
            )
            .children(self.menu(of, cx))
    }

    pub fn run_simple(&mut self, command: Command, window: &Window, cx: &mut Context<Self>) {
        self.run(command, window, cx, |_, _, _, _| {});
    }
}
