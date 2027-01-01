//! The address table.

use crate::{
    dialogs::{After, Modal, focus_all},
    results::Which,
    theme::*,
    widgets::*,
    window::{Main, Subject},
};
use gpui_kit::{
    component::input::{Input, InputState},
    prelude::*,
    *,
};
use stopar_app::{Command, Entry, EntryKind, Error, Key, Live, Reply, cheat_table};

impl Main {
    /// Entries that are not inside a collapsed one, with their index.
    pub fn visible_entries(&self) -> Vec<(usize, &Entry)> {
        let Some(table) = &self.table else { return Vec::new() };
        let mut hidden = vec![false; table.entries.len()];
        let mut out = Vec::new();
        for (i, entry) in table.entries.iter().enumerate() {
            hidden[i] = entry.parent.is_some_and(|p| hidden[p] || self.collapsed.contains(&table.entries[p].key));
            if !hidden[i] {
                out.push((i, entry));
            }
        }
        out
    }

    pub fn table_changed(&mut self) {
        let Some(table) = self.table.clone() else { return };
        for entry in table.entries.iter() {
            // Tables hide children of what is turned off; here only the user does.
            if self.known.insert(entry.key) && entry.hides_children {
                self.collapsed.insert(entry.key);
            }
        }
        let exists = |key: &Key| table.entries.iter().any(|e| e.key == *key);
        self.collapsed.retain(exists);
        self.known.retain(exists);
        if self.editing.as_ref().is_some_and(|(key, _)| !exists(key)) {
            self.editing = None;
        }
        if let Some(Subject::Entry(key)) = self.subject
            && !exists(&key)
        {
            self.subject = None;
        }
        let count = self.visible_entries().len();
        self.entries.set_count(count);
    }

    pub fn current_entry(&self) -> Option<Entry> {
        self.visible_entries().get(self.entries.cursor).map(|(_, e)| (*e).clone())
    }

    /// The group new entries go to: the selected one, or that of the selected entry.
    pub fn current_group(&self) -> Option<Key> {
        let entry = self.current_entry()?;
        if entry.kind == EntryKind::Group {
            return Some(entry.key);
        }
        self.table.as_ref()?.entries.get(entry.parent?).map(|e| e.key)
    }

    /// Selects an entry once it is in the table.
    pub fn reveal_entry(&mut self, key: Option<Key>) {
        let Some(key) = key else { return };
        self.subject = Some(Subject::Entry(key));
        self.reveal = Some(key);
        self.refresh();
    }

    pub fn reveal_now(&mut self) {
        let Some(key) = self.reveal else { return };
        let Some(table) = self.table.clone() else { return };
        let Some(mut at) = table.entries.iter().position(|e| e.key == key) else { return };
        while let Some(parent) = table.entries[at].parent {
            self.collapsed.remove(&table.entries[parent].key);
            at = parent;
        }
        let visible = self.visible_entries();
        let (count, index) = (visible.len(), visible.iter().position(|(_, e)| e.key == key));
        self.entries.set_count(count);
        if let Some(index) = index {
            self.entries.select(index, false);
            self.reveal = None;
        }
    }

    pub fn fold(&mut self, collapse: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.entries.focus.is_focused(window) {
            return;
        }
        let (Some(entry), Some(table)) = (self.current_entry(), self.table.clone()) else { return };
        let has_children = table.entries.iter().any(|e| e.parent.is_some_and(|p| table.entries[p].key == entry.key));
        if collapse && (!has_children || self.collapsed.contains(&entry.key)) {
            // Left on a closed entry goes to its parent.
            if let Some(parent) = entry.parent {
                let key = table.entries[parent].key;
                if let Some(index) = self.visible_entries().iter().position(|(_, e)| e.key == key) {
                    self.entries.select(index, false);
                }
            }
        } else if has_children {
            self.set_collapsed(entry.key, collapse);
        }
        self.cursor_moved(window);
        self.refresh();
        cx.notify();
    }

    fn set_collapsed(&mut self, key: Key, collapsed: bool) {
        if collapsed {
            self.collapsed.insert(key);
        } else {
            self.collapsed.remove(&key);
        }
        let count = self.visible_entries().len();
        self.entries.set_count(count);
    }

    pub fn toggle_freeze(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.entries.focus.is_focused(window)
            && let Some(entry) = self.current_entry()
        {
            self.freeze(&entry, window, cx);
        }
    }

    pub fn freeze(&mut self, entry: &Entry, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(reason) = self.table.as_ref().and_then(|t| t.unsupported(entry)) {
            self.warn(format!("{reason}. The entry stays in the file as it is."), cx);
            return;
        }
        if matches!(entry.kind, EntryKind::Script { .. }) {
            self.toggle_script(entry.key, window, cx);
            return;
        }
        if entry.kind == EntryKind::Group {
            let collapsed = self.collapsed.contains(&entry.key);
            self.set_collapsed(entry.key, !collapsed);
            cx.notify();
            return;
        }
        let on = !self.values.get(&entry.key).is_some_and(|v| v.frozen);
        if on && self.status.is_none() {
            self.warn("Choose a process first, there is no value to freeze.", cx);
            return;
        }
        self.run_simple(Command::Freeze { key: entry.key, on }, window, cx);
    }

    /// Enter: a group opens or closes, a script is shown, anything else can be edited.
    pub fn activate_entry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.current_entry() {
            Some(entry) if entry.kind == EntryKind::Group => self.freeze(&entry, window, cx),
            Some(entry) if matches!(entry.kind, EntryKind::Script { .. }) => self.open_script(entry.key, window, cx),
            Some(_) => self.edit_entry(window, cx),
            None => {}
        }
    }

    pub fn edit_value(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.results.focus.is_focused(window) {
            self.write_result(window, cx);
            return;
        }
        let Some(entry) = self.current_entry().filter(|_| self.entries.focus.is_focused(window)) else { return };
        let EntryKind::Value(_) = entry.kind else {
            if matches!(entry.kind, EntryKind::Script { .. }) {
                self.open_script(entry.key, window, cx);
            } else {
                self.edit_entry(window, cx);
            }
            return;
        };
        let Some(Live::Value { text, .. }) = self.values.get(&entry.key).map(|v| v.live.clone()) else {
            self.warn("There is no value to edit, its address cannot be read.", cx);
            return;
        };
        let input = cx.new(|cx| InputState::new(window, cx).default_value(text));
        focus_all(&input, window, cx);
        self.editing = Some((entry.key, input));
        cx.notify();
    }

    pub fn finish_editing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((key, input)) = &self.editing else { return };
        let (key, text) = (*key, input.read(cx).value().to_string());
        self.attempt(Command::SetEntryValue { key, text }, window, cx, move |this, reply, window, cx| match reply {
            Ok(_) => {
                this.editing = None;
                this.notice = None;
                this.entries.focus.focus(window, cx);
            }
            // What was typed stays, so that it can be corrected.
            Err(e) => this.fail(&e, cx),
        });
    }

    pub fn remove_entry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.entries.focus.is_focused(window) {
            return;
        }
        let Some(entry) = self.current_entry() else { return };
        self.run(Command::RemoveEntry { key: entry.key }, window, cx, move |this, _, _, cx| {
            this.say(format!("{} was removed. Ctrl Z brings it back.", named(&entry.description)), cx);
        });
    }

    pub fn copy_address(&mut self, cx: &mut Context<Self>) {
        if let Some((addr, _)) = self.subject_address() {
            cx.write_to_clipboard(ClipboardItem::new_string(format!("{addr:X}")));
            self.say(format!("{addr:X} copied."), cx);
        }
    }

    pub fn save_table(&mut self, elsewhere: bool, window: &mut Window, cx: &mut Context<Self>) {
        let typed = self.script_is_typed(cx);
        self.save_script_text(window, cx);
        if !elsewhere && !typed && self.table.as_ref().is_none_or(|t| !t.modified) {
            self.say("There are no changes to save.", cx);
            return;
        }
        self.save_then(elsewhere, None, window, cx);
    }

    /// Saves and then goes on with what the question about unsaved changes interrupted.
    pub fn save_then(&mut self, elsewhere: bool, after: Option<After>, window: &mut Window, cx: &mut Context<Self>) {
        let has_path = self.table.as_ref().is_some_and(|t| t.path.is_some());
        if elsewhere || !has_path {
            self.choose_new_path(after, window, cx);
        } else {
            self.save_to(None, false, after, window, cx);
        }
    }

    pub fn save_to(
        &mut self,
        path: Option<std::path::PathBuf>,
        overwrite: bool,
        after: Option<After>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let command = Command::SaveTable { path: path.clone(), overwrite };
        self.attempt(command, window, cx, move |this, reply, window, cx| match reply {
            Ok(Reply::Table(info)) => {
                if let Some(path) = &info.path {
                    this.remember(path, info.entries.len(), cx);
                    this.say(format!("Saved to {}.", file_name(path)), cx);
                }
                this.table = Some(info);
                if let Some(after) = after {
                    this.go_on(after, window, cx);
                }
            }
            Err(Error::Table(cheat_table::Error::ChangedOnDisk)) => {
                this.open_modal(Modal::overwrite(after, cx), window, cx);
            }
            Err(e) => this.warn(format!("The table was not saved: {e}."), cx),
            Ok(_) => {}
        });
    }

    fn entry_row(&self, index: usize, focused: bool, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let visible = self.visible_entries();
        let (at, entry) = visible.get(index)?;
        let table = self.table.as_ref()?;
        let has_children = table.entries.get(at + 1).is_some_and(|e| e.parent == Some(*at));
        let collapsed = self.collapsed.contains(&entry.key);
        let key = entry.key;
        let selected = index == self.entries.cursor && self.entries.count > 0;
        let value = self.values.get(&key);
        let frozen = value.is_some_and(|v| v.frozen);
        let reason = table.unsupported(entry);
        let group = entry.kind == EntryKind::Group;
        let dim = if selected { TEXT_2 } else { TEXT_3 };

        let state = match () {
            _ if reason.is_some() => Tick::Bad,
            _ if frozen => Tick::On,
            _ => Tick::Off,
        };
        let owned = (*entry).clone();
        let check = div().w(px(14.)).flex_shrink_0().when(!group, |this| {
            this.child(
                div()
                    .id(("freeze", index))
                    .role(Role::CheckBox)
                    .aria_label(if matches!(entry.kind, EntryKind::Script { .. }) { "Turn on" } else { "Freeze" })
                    .child(tick(state))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.entries.focus.focus(window, cx);
                        this.entries.select(index, false);
                        this.cursor_moved(window);
                        this.freeze(&owned, window, cx);
                        cx.stop_propagation();
                    })),
            )
        });
        let arrow = div().w(px(14.)).flex_shrink_0().when(has_children || group, |this| {
            let name = if collapsed { "chevron-right" } else { "chevron-down" };
            this.child(div().id(("fold", index)).child(icon(name).text_color(rgb(TEXT_3))).on_click(cx.listener(
                move |this, _, _, cx| {
                    let collapsed = this.collapsed.contains(&key);
                    this.set_collapsed(key, !collapsed);
                    cx.stop_propagation();
                    cx.notify();
                },
            )))
        });
        let description = row()
            .w_full()
            .min_w_0()
            .gap(px(8.))
            .pl(px(18. * entry.depth.min(12) as f32))
            .child(arrow)
            .child(line(entry.description.clone()).when(group, |this| this.font_weight(FontWeight::MEDIUM)));
        let place = div().w(px(170.)).flex_shrink_0().overflow_hidden();
        let place = match (&entry.kind, value.and_then(|v| v.address)) {
            (EntryKind::Value(_), Some(addr)) => place.child(
                row()
                    .gap(px(4.))
                    .child(address(addr))
                    .when(!entry.offsets.is_empty(), |this| this.child(div().text_color(rgb(dim)).child("pointer"))),
            ),
            (EntryKind::Value(_), None) if self.status.is_some() => {
                place.child(mono(entry.address.clone()).text_color(rgb(ERROR)))
            }
            (EntryKind::Value(_), None) => place.child(mono(entry.address.replace('"', "")).text_color(rgb(TEXT_2))),
            _ => place,
        };
        let kind = match &entry.kind {
            EntryKind::Group => String::new(),
            EntryKind::Value(kind) => kind.to_string(),
            EntryKind::Script { lua: true } => "Lua script".into(),
            EntryKind::Script { .. } => "Auto Assembler".into(),
            EntryKind::Unknown(name) => name.clone(),
        };
        let shown = row().justify_end().gap(px(7.)).min_w(px(130.)).flex_grow(0.7).flex_shrink_1().flex_basis(px(0.));
        let shown = match (&self.editing, reason, value.map(|v| &v.live)) {
            (Some((editing, input)), ..) if *editing == key => {
                let focused = input.read(cx).focus_handle(cx).is_focused(window);
                shown.child(
                    input_frame(focused).h(px(22.)).w(px(180.)).px(px(6.)).child(
                        Input::new(input)
                            .appearance(false)
                            .aria_label("New value")
                            .font_family(MONO)
                            .text_size(px(12.))
                            .p_0(),
                    ),
                )
            }
            (_, Some(reason), _) => shown.child(line(reason).text_color(rgb(CHANGED))),
            _ if self.script.working.contains(&key) => shown.child(line("working").text_color(rgb(TEXT_3))),
            (_, _, Some(Live::Enabled)) => shown.child(line("enabled").text_color(rgb(TEXT_2))),
            (_, _, Some(Live::Problem(text))) => shown.child(line(text.clone()).text_color(rgb(ERROR))),
            (_, _, Some(Live::Value { text, changed })) => {
                let color = match () {
                    _ if frozen => ACCENT,
                    _ if *changed => CHANGED,
                    _ => TEXT,
                };
                let paused = value.and_then(|v| v.paused);
                let color = if paused.is_some() { TEXT } else { color };
                shown
                    .when_some(paused, |this, why| this.child(line(why).text_color(rgb(CHANGED))))
                    .when(frozen && paused.is_none(), |this| this.child(icon("lock").text_color(rgb(ACCENT))))
                    .child(mono(text.clone()).text_color(rgb(color)))
            }
            _ => shown,
        };
        let row = table_row(("entry", index), selected, selected, focused)
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                if this.editing.as_ref().is_some_and(|(editing, _)| *editing == key) {
                    return;
                }
                this.editing = None;
                this.entries.focus.focus(window, cx);
                this.entries.select(index, false);
                this.cursor_moved(window);
                if event.click_count() == 2 {
                    this.activate_entry(window, cx);
                }
                this.refresh();
                cx.notify();
            }))
            .child(check)
            // Padding of the column itself would move the columns behind it.
            .child(div().flex().flex_1().min_w(px(120.)).child(description))
            .child(place)
            .child(line(kind).w(px(110.)).flex_shrink_0().text_color(rgb(TEXT_2)))
            .child(shown);
        Some(row.into_any_element())
    }

    pub fn table_panel(&mut self, narrow: bool, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let tab = self.tab();
        let table = self.table.clone();
        let table = table.as_ref();
        let name = match table.and_then(|t| t.path.as_deref()) {
            Some(path) => file_name(path),
            None => "not saved yet".into(),
        };
        let empty = table.is_none_or(|t| t.entries.is_empty());
        let has_file = table.is_some_and(|t| t.path.is_some());
        let modified = table.is_some_and(|t| t.modified);
        let unsupported = table.map_or(0, |t| t.unsupported);
        let head = panel_head("Address table")
            .when(has_file || modified, |this| this.child(line(name).max_w(px(320.)).text_color(rgb(TEXT_2))))
            .when(modified && has_file, |this| this.child(line("changed").flex_shrink_0().text_color(rgb(TEXT_3))))
            .when(unsupported > 0, |this| {
                let entries = if unsupported == 1 { "entry" } else { "entries" };
                this.child(
                    line(format!("{unsupported} {entries} not supported"))
                        .flex_shrink_0()
                        .pl(px(8.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(CHANGED)),
                )
            })
            .children(self.lua_state(narrow, cx))
            .child(space())
            .child(
                Button::new("add-entry", "Add")
                    .ghost()
                    .small()
                    .icon("plus")
                    .keys("Ctrl T")
                    .tab(tab)
                    .build(cx.listener(|this, _, window, cx| this.add_entry(window, cx))),
            )
            .child(
                Button::new("add-script", "Script")
                    .ghost()
                    .small()
                    .icon("code-xml")
                    .tab(tab)
                    .build(cx.listener(|this, _, window, cx| this.new_script(window, cx))),
            )
            .child(
                Button::new("save", "Save")
                    .small()
                    .keys("Ctrl S")
                    .enabled(modified)
                    .tab(tab)
                    .build(cx.listener(|this, _, window, cx| this.save_table(false, window, cx))),
            );
        let output = empty.then(|| self.lua_output(cx)).flatten();
        if empty {
            return panel()
                .child(head)
                .child(
                    column()
                        .p(px(24.))
                        .gap(px(6.))
                        .child(div().font_weight(FontWeight::MEDIUM).child("The table is empty."))
                        .child(
                            div()
                                .text_color(rgb(TEXT_2))
                                .child("Select a result and press Enter to add it, or open a cheat table with Ctrl O."),
                        ),
                )
                .child(space())
                .children(output);
        }
        let header = table_head()
            .child(div().w(px(14.)).flex_shrink_0())
            .child(div().flex_1().min_w(px(120.)).child("Description"))
            .child(div().w(px(170.)).flex_shrink_0().child("Address"))
            .child(div().w(px(110.)).flex_shrink_0().child("Type"))
            .child(div().min_w(px(130.)).flex_grow(0.7).flex_shrink_1().flex_basis(px(0.)).text_right().child("Value"));
        let focused = self.entries.focus.contains_focused(window, cx);
        let rows = self.entries.visible().filter_map(|i| self.entry_row(i, focused, window, cx)).collect();
        let list = self.list_body(Which::Entries, rows, cx);
        panel().child(head).child(header).child(list).children(self.lua_output(cx))
    }
}

pub fn named(description: &str) -> String {
    if description.is_empty() { "The entry".into() } else { format!("“{description}”") }
}

pub fn file_name(path: &std::path::Path) -> String {
    path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned()
}
