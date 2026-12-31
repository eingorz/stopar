//! All commands in one place, and a way to any address.

use crate::{
    actions::*,
    dialogs::Modal,
    list::ListView,
    picker::search_row,
    results::Which,
    theme::*,
    widgets::*,
    window::{Main, Subject, View},
};
use gpui_kit::{
    component::input::{InputEvent, InputState},
    prelude::*,
    *,
};
use stopar_app::{Command, Fields, Reply, ValueKind, WatchState, Watching, core::Kind};

const ROW_HEIGHT: f32 = 34.;
const SHOWN: usize = 9;

pub struct Palette {
    pub search: Entity<InputState>,
    pub list: ListView,
    pub focus: FocusHandle,
    /// Where the shortcut of a chosen command would have gone.
    before: Option<FocusHandle>,
    items: Vec<Item>,
    _changes: Subscription,
}

#[derive(Clone)]
struct Item {
    label: SharedString,
    group: &'static str,
    keys: &'static str,
    does: Does,
}

#[derive(Clone, Copy)]
enum Does {
    GoTo,
    GoToCode,
    /// An item of the script's menu.
    LuaItem(u32),
    Act(fn(&mut Main, &mut Window, &mut Context<Main>)),
}

impl Main {
    pub fn open_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal.is_some() {
            return;
        }
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Type a command or an address"));
        let changes = cx.subscribe(&search, |this, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                this.palette_changed(cx);
            }
        });
        let before = window.focused(cx);
        let palette = Palette {
            list: ListView::new(ROW_HEIGHT, cx),
            focus: cx.focus_handle(),
            before,
            items: Vec::new(),
            _changes: changes,
            search: search.clone(),
        };
        self.open_modal(Modal::Palette(palette), window, cx);
        search.update(cx, |input, cx| input.focus(window, cx));
        self.palette_changed(cx);
    }

    fn commands(&self) -> Vec<Item> {
        let mut out = Vec::new();
        let mut add = |when: bool, label: &str, group: &'static str, keys: &'static str, act| {
            if when {
                out.push(Item { label: label.to_owned().into(), group, keys, does: Does::Act(act) });
            }
        };
        let attached = self.status.as_ref().is_some_and(|s| s.running);
        let idle = attached && !self.busy();
        let steps = !self.first();
        let entry = self.current_entry();
        let name = entry.as_ref().map(|e| e.description.clone()).unwrap_or_default();
        let has_result = self.results.count > 0;
        let modified = self.table.as_ref().is_some_and(|t| t.modified);
        let table = self.table.as_ref().is_some_and(|t| t.path.is_some() || !t.entries.is_empty());
        add(true, "Choose a process", "Process", "Ctrl P", |t, w, cx| t.open_picker(w, cx));
        add(true, "Open table", "Table", "Ctrl O", |t, w, cx| t.choose_table(w, cx));
        add(modified, "Save table", "Table", "Ctrl S", |t, w, cx| t.save_table(false, w, cx));
        add(table, "Save table as", "Table", "Ctrl Shift S", |t, w, cx| t.save_table(true, w, cx));
        add(table, "Close table", "Table", "", |t, w, cx| t.leave_table(crate::dialogs::After::New, w, cx));
        let lua = self.table.as_ref().is_some_and(|t| t.has_lua);
        let runs = self.lua_runs();
        add(lua && !runs, "Run Lua of the table", "Scripts", "", |t, w, cx| t.ask_lua(None, w, cx));
        add(runs, "Stop Lua", "Scripts", "", |t, w, cx| t.stop_lua(w, cx));
        let agents = self.agents.info.on;
        add(!agents, "Let AI agents connect", "Agents", "", |t, w, cx| t.open_agents(w, cx));
        add(agents, "What AI agents do", "Agents", "", |t, w, cx| t.open_agents(w, cx));
        let free = self.agents.info.free;
        add(free, "Ask before each change of an agent", "Agents", "", |t, w, cx| t.let_agent_change(false, w, cx));
        add(agents, "Turn off access for AI agents", "Agents", "", |t, w, cx| t.allow_agents(false, w, cx));
        add(true, "Add address", "Table", "Ctrl T", |t, w, cx| t.add_entry(w, cx));
        add(true, "Add group", "Table", "Ctrl G", |t, w, cx| t.add_group(w, cx));
        if entry.is_some() {
            let on_entry = |act: fn(&mut Main, &mut Window, &mut Context<Main>)| act;
            let script = entry.as_ref().is_some_and(|e| matches!(e.kind, stopar_app::EntryKind::Script { .. }));
            add(
                script,
                &format!("Show script {name}"),
                "Scripts",
                "Enter",
                on_entry(|t, w, cx| {
                    if let Some(entry) = t.current_entry() {
                        t.open_script(entry.key, w, cx);
                    }
                }),
            );
            add(
                script && attached,
                &format!("Enable or disable {name}"),
                "Scripts",
                "Space",
                on_entry(|t, w, cx| {
                    if let Some(entry) = t.current_entry() {
                        t.toggle_script(entry.key, w, cx);
                    }
                }),
            );
            add(
                attached && !script,
                &format!("Freeze or release {name}"),
                "Table",
                "Space",
                on_entry(|t, w, cx| {
                    t.entries.focus.focus(w, cx);
                    t.toggle_freeze(w, cx);
                }),
            );
            add(
                attached,
                &format!("Edit value of {name}"),
                "Table",
                "F2",
                on_entry(|t, w, cx| {
                    t.entries.focus.focus(w, cx);
                    t.edit_value(w, cx);
                }),
            );
            add(
                true,
                &format!("Edit entry {name}"),
                "Table",
                "Shift F2",
                on_entry(|t, w, cx| {
                    t.entries.focus.focus(w, cx);
                    t.edit_entry(w, cx);
                }),
            );
            add(
                true,
                &format!("Remove {name}"),
                "Table",
                "Del",
                on_entry(|t, w, cx| {
                    t.entries.focus.focus(w, cx);
                    t.remove_entry(w, cx);
                }),
            );
        }
        add(idle && steps, "New scan", "Scan", "Ctrl N", |t, w, cx| t.new_scan(w, cx));
        add(idle && steps, "Undo last scan", "Scan", "Ctrl Shift Z", |t, w, cx| t.undo_scan(w, cx));
        add(idle && steps, "Keep values unchanged for 5 s", "Scan", "", |t, w, cx| t.scan_unchanged(w, cx));
        add(idle && steps, "Find or hide self-changing values", "Scan", "", |t, w, cx| t.toggle_self_changing(w, cx));
        add(idle, "Snapshot before the action", "Snapshots", "Ctrl 1", |t, w, cx| {
            t.snapshot(stopar_app::Group::Before, w, cx);
        });
        add(idle, "Snapshot after the action", "Snapshots", "Ctrl 2", |t, w, cx| {
            t.snapshot(stopar_app::Group::After, w, cx);
        });
        add(has_result, "Add selected results to table", "Results", "Enter", |t, w, cx| t.add_results(w, cx));
        add(steps, "Filter results", "Results", "Ctrl F", |_, w, cx| w.dispatch_action(Box::new(Filter), cx));
        let subject = self.subject_address().is_some();
        add(idle && subject, "Find pointer paths to the selected address", "Pointers", "Ctrl B", |t, w, cx| {
            t.find_paths(w, cx);
        });
        let running = attached && !self.at_start();
        let watchable = running && (subject || self.view == View::Memory);
        add(watchable, "Find what writes to the selected address", "Memory", "F6", |t, w, cx| {
            t.find_access(Watching::Write, w, cx);
        });
        add(watchable, "Find what accesses the selected address", "Memory", "F5", |t, w, cx| {
            t.find_access(Watching::ReadWrite, w, cx);
        });
        let elsewhere = self.view != View::Memory;
        add(running && subject && elsewhere, "Show the selected address in memory", "Memory", "Ctrl M", |t, w, cx| {
            t.show_subject(w, cx);
        });
        let memory = running && !elsewhere;
        add(memory, "Edit the selected bytes", "Memory", "Ctrl E", |t, w, cx| t.edit_bytes(false, w, cx));
        add(memory, "Assemble: replace the selected instructions", "Memory", "Ctrl A", |t, w, cx| {
            t.edit_bytes(true, w, cx);
        });
        add(memory, "Create a script for the selected instruction", "Scripts", "Ctrl I", |t, w, cx| {
            t.create_script(w, cx);
        });
        add(
            memory && self.script.key.is_some(),
            "Enable or disable the open script",
            "Scripts",
            "Ctrl Enter",
            |t, w, cx| {
                t.toggle_current_script(w, cx);
            },
        );
        add(!self.at_start(), "New empty script", "Scripts", "", |t, w, cx| t.new_script(w, cx));
        add(memory && self.can_go(true), "Back to the previous place", "Memory", "Alt ←", |t, _, cx| {
            t.go_back(true, cx)
        });
        add(memory && self.can_go(false), "Forward again", "Memory", "Alt →", |t, _, cx| t.go_back(false, cx));
        let search = self.memory.hits.current().is_some_and(|w| w.state == WatchState::Running);
        add(search, "Stop searching for what works with the address", "Memory", "", |t, w, cx| t.stop_watch(w, cx));
        let paths = self.paths.info.as_ref();
        add(paths.is_some_and(|p| p.left > 0), "Add the best pointer path to the table", "Pointers", "", |t, w, cx| {
            t.use_best_path(w, cx);
        });
        add(paths.is_some_and(|p| p.can_undo), "Undo the last check of pointer paths", "Pointers", "", |t, w, cx| {
            t.undo_paths(w, cx);
        });
        add(attached || table, "Undo last write or edit", "Edit", "Ctrl Z", |_, w, cx| {
            w.dispatch_action(Box::new(UndoLast), cx);
        });
        add(attached, "Set the speed of the game", "Speed", "Alt S", |t, w, cx| t.open_speed(w, cx));
        let speed = self.speed.speed;
        add(attached && speed < 5., "Make the game faster", "Speed", "Alt +", |t, w, cx| t.step_speed(true, w, cx));
        add(attached && speed > 0.25, "Make the game slower", "Speed", "Alt -", |t, w, cx| t.step_speed(false, w, cx));
        add(attached && speed != 1., "Real speed of the game", "Speed", "Alt 0", |t, w, cx| t.set_speed(1., w, cx));
        let on = self.speed.state == stopar_app::SpeedState::On;
        add(attached && on, "Turn off the speed control", "Speed", "", |t, w, cx| t.stop_speed(w, cx));
        add(!self.at_start(), "Go to scan", "Window", "Alt 1", |_, w, cx| {
            w.dispatch_action(Box::new(FocusScan), cx);
        });
        add(!self.at_start(), "Go to results", "Window", "Alt 2", |_, w, cx| {
            w.dispatch_action(Box::new(FocusResults), cx);
        });
        add(!self.at_start(), "Go to address table", "Window", "Alt 3", |_, w, cx| {
            w.dispatch_action(Box::new(FocusTable), cx);
        });
        add(!self.at_start(), "Go to memory", "Window", "Alt 5", |t, w, cx| t.show_memory(w, cx));
        add(!self.at_start(), "Go to pointers", "Window", "Alt 4", |t, w, cx| t.show_pointers(w, cx));
        add(true, "Quit", "Window", "Ctrl Q", |t, w, cx| t.quit(w, cx));
        out
    }

    fn palette_changed(&mut self, cx: &mut Context<Self>) {
        let Some(Modal::Palette(palette)) = &self.modal else { return };
        let text = palette.search.read(cx).value().trim().to_owned();
        let mut items: Vec<Item> = self.commands();
        // Behind those of Stopar and with their origin, whatever they call themselves.
        items.extend(self.lua_items().into_iter().map(|(id, path, _)| Item {
            label: format!("Script: {path}").into(),
            group: "From the script of the table",
            keys: "",
            does: Does::LuaItem(id),
        }));
        items.retain(|i| matches(&i.label, &text).is_some() || matches(i.group, &text).is_some());
        items.sort_by_key(|i| (matches!(i.does, Does::LuaItem(_)), matches(&i.label, &text).is_none_or(|at| at > 0)));
        if self.status.is_some() && looks_like_address(&text) {
            let item =
                Item { label: format!("Go to address {text}").into(), group: "Memory", keys: "", does: Does::GoTo };
            let code = Item { label: format!("Show code at {text}").into(), does: Does::GoToCode, ..item.clone() };
            // A word such as "add" is also a hexadecimal number.
            let at = if text.bytes().any(|b| b.is_ascii_digit()) { 0 } else { items.len() };
            items.insert(at, item);
            items.insert(at + 1, code);
        }
        let Some(Modal::Palette(palette)) = &mut self.modal else { return };
        palette.list.reset();
        palette.list.set_count(items.len());
        palette.items = items;
        cx.notify();
    }

    pub fn run_command(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Modal::Palette(palette)) = &self.modal else { return };
        let Some(item) = palette.items.get(palette.list.cursor).cloned() else { return };
        let text = palette.search.read(cx).value().trim().to_owned();
        let before = palette.before.clone();
        self.close_modal(window, cx);
        if let Some(before) = before {
            before.focus(window, cx);
        }
        match item.does {
            Does::LuaItem(id) => self.choose_lua_item(id, window, cx),
            Does::Act(act) => act(self, window, cx),
            Does::GoTo if self.view == View::Memory => self.go_to_typed(text, true, window, cx),
            Does::GoTo => self.go_to(text, window, cx),
            Does::GoToCode => {
                self.go_to_typed(text, false, window, cx);
                self.show_memory(window, cx);
            }
        }
    }

    fn go_to(&mut self, address: String, window: &mut Window, cx: &mut Context<Self>) {
        let kind = match self.subject_address() {
            Some((_, kind @ ValueKind::Number(_))) => kind,
            _ => ValueKind::Number(Kind::Bytes4),
        };
        let fields = Fields { description: String::new(), address, offsets: Vec::new(), kind };
        self.run(Command::Evaluate { fields, parent: None }, window, cx, move |this, reply, window, cx| {
            let Reply::Evaluated(addr, value) = reply else { return };
            if value.is_none() {
                this.warn(format!("Nothing can be read at {addr:X}."), cx);
                return;
            }
            this.subject = Some(Subject::Address(addr, kind));
            if window.viewport_size().width < NARROW {
                // There is no detail to show it in, so it can at least be added.
                this.open_entry(None, format!("{addr:X}"), window, cx);
            }
        });
    }

    pub fn palette_view(&mut self, cx: &mut Context<Self>) -> Div {
        let Some(Modal::Palette(palette)) = &self.modal else { return div() };
        let text = palette.search.read(cx).value().trim().to_owned();
        let search = palette.search.clone();
        let count = palette.items.len();
        let rows = palette
            .list
            .visible()
            .filter_map(|i| {
                let item = palette.items.get(i)?;
                let row = table_row(("command", i), i == palette.list.cursor, i == palette.list.cursor, true)
                    .h(px(ROW_HEIGHT))
                    .gap(px(10.))
                    .border_color(transparent())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if let Some(Modal::Palette(palette)) = &mut this.modal {
                            palette.list.select(i, false);
                        }
                        this.run_command(window, cx);
                    }))
                    .child(marked(&item.label, &text))
                    .child(div().flex_shrink_0().text_color(rgb(TEXT_3)).child(item.group))
                    .child(space())
                    .when(!item.keys.is_empty(), |this| this.child(kbd(item.keys)));
                Some(row.into_any_element())
            })
            .collect();
        let body = if count == 0 {
            div().p(px(12.)).text_color(rgb(TEXT_2)).child("No command matches.").into_any_element()
        } else {
            self.list_body(Which::Modal, rows, cx)
        };
        let height = ROW_HEIGHT * count.clamp(1, SHOWN) as f32 + 2.;
        column()
            .key_context("Search")
            .w(px(600.))
            .child(search_row(&search))
            .child(div().flex().my(px(6.)).h(px(height)).child(body))
    }
}

/// Where the text starts in the label, whatever the case.
fn matches(label: &str, text: &str) -> Option<usize> {
    // Only for ASCII do positions in both spellings agree.
    label.to_ascii_lowercase().find(&text.to_ascii_lowercase())
}

fn marked(label: &str, text: &str) -> Div {
    let at = matches(label, text).filter(|_| !text.is_empty());
    let Some(at) = at else { return line(label.to_owned()) };
    let end = at + text.len();
    row()
        .min_w_0()
        .whitespace_nowrap()
        .overflow_hidden()
        // Separate elements would lose the spaces at their ends.
        .child(StyledText::new(label.to_owned()).with_highlights([(
            at..end,
            HighlightStyle {
                color: Some(rgb(ACCENT).into()),
                font_weight: Some(FontWeight::SEMIBOLD),
                ..Default::default()
            },
        )]))
}

fn looks_like_address(text: &str) -> bool {
    let hex = |t: &str| !t.is_empty() && t.bytes().all(|b| b.is_ascii_hexdigit());
    hex(text.trim_start_matches("0x")) || text.contains(['+', '[']) && text.len() > 2
}

#[cfg(test)]
mod tests {
    use super::{looks_like_address, matches};

    #[test]
    fn addresses_are_recognized() {
        for text in ["1F4A86C2F20", "0x10", "game.exe+10", "[game.exe+10]+8"] {
            assert!(looks_like_address(text), "{text}");
        }
        for text in ["", "find", "save table", "+", "0xyz"] {
            assert!(!looks_like_address(text), "{text}");
        }
        assert_eq!(matches("Edit value of Život", "VALUE"), Some(5));
    }
}
