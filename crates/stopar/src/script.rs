//! The panel with an Auto Assembler script: its text with colors and mistakes, turning it on and off, and the
//! question before a script from somebody else runs.

use crate::{
    dialogs::Modal,
    memory::count,
    picker::dialog_foot,
    table::named,
    theme::*,
    widgets::*,
    window::{Main, View, sentence},
};
use gpui_kit::{
    component::{
        highlighter::{Diagnostic, DiagnosticSeverity},
        input::{
            Editor, EditorState, FoldRange, GutterStyle, HighlightStyleResolver, InputEdit, InputEvent,
            InputHighlighter, Position, Rope,
        },
    },
    prelude::*,
    *,
};
use std::{ops::Range, rc::Rc, time::Duration};
use stopar_app::{Command, EntryKind, Error, Key, Paint, Reply, ScriptInfo, ScriptProblem, paint};

/// How long after the last key the text is checked and put into the table.
const PAUSE: Duration = Duration::from_millis(400);
/// Longer scripts are shown without colors, so that typing stays quick.
pub const MAX_COLORED: usize = 256 << 10;
const NEW: &str = "[ENABLE]\n\n\n[DISABLE]\n\n";

pub fn color(paint: Paint) -> u32 {
    match paint {
        Paint::Keyword => ACCENT,
        Paint::Comment => TEXT_3,
    }
}

/// Colors for the editor.
#[derive(Default)]
struct Colors {
    parts: Vec<(Range<usize>, Paint)>,
}

impl InputHighlighter for Colors {
    fn language(&self) -> SharedString {
        "auto-assembler".into()
    }

    fn update(&mut self, _: Option<InputEdit>, text: &Rope, _: bool, _: &mut Window, _: &mut Context<EditorState>) {
        self.parts = if text.len() <= MAX_COLORED { paint(&text.to_string()) } else { Vec::new() };
    }

    fn styles(&self, range: &Range<usize>, _: &dyn HighlightStyleResolver) -> Vec<(Range<usize>, HighlightStyle)> {
        // The runs have to cover all of the range.
        let mut out = Vec::new();
        let mut at = range.start;
        let from = self.parts.partition_point(|(part, _)| part.end <= range.start);
        for (part, paint) in &self.parts[from..] {
            let (start, end) = (part.start.max(range.start), part.end.min(range.end));
            if start >= range.end {
                break;
            }
            if at < start {
                out.push((at..start, HighlightStyle::default()));
            }
            out.push((start..end, HighlightStyle { color: Some(rgb(color(*paint)).into()), ..Default::default() }));
            at = end;
        }
        if at < range.end {
            out.push((at..range.end, HighlightStyle::default()));
        }
        out
    }

    fn fold_ranges(&self, _: &Rope) -> Vec<FoldRange> {
        Vec::new()
    }
}

pub struct ScriptPane {
    pub editor: Entity<EditorState>,
    /// The script that is open.
    pub key: Option<Key>,
    /// Its text as it is in the table.
    saved: String,
    info: Option<ScriptInfo>,
    problems: Vec<ScriptProblem>,
    /// The last attempt to turn it on failed because of these, not only because of its text.
    from_game: bool,
    /// A reason without a line.
    failed: Option<SharedString>,
    /// Scripts that are being turned on or off.
    pub working: Vec<Key>,
    /// In a narrow window, the registers and the script share a place.
    pub in_front: bool,
    /// Version of the table the text was read from.
    version: u64,
    check: Option<Task<()>>,
    _changes: Subscription,
}

/// The question before a script from somebody else is turned on.
pub struct Consent {
    pub focus: FocusHandle,
    pub first: FocusHandle,
    pub key: Key,
    pub name: String,
    pub info: ScriptInfo,
    pub remember: bool,
    pub scroll: UniformListScrollHandle,
}

impl ScriptPane {
    pub fn new(window: &mut Window, cx: &mut Context<Main>) -> Self {
        let editor = cx.new(|cx| {
            let mut state = EditorState::new(window, cx)
                .language("auto-assembler")
                .line_number(true)
                .soft_wrap(false)
                .folding(false)
                .auto_close(false)
                .indent_with_tab(true)
                .searchable(false);
            state.set_highlighter_factory(Rc::new(|_| Some(Box::<Colors>::default())), cx);
            state
        });
        let changes = cx.subscribe_in(&editor, window, |this, _, event, window, cx| match event {
            InputEvent::Change => this.script_typed(window, cx),
            InputEvent::Blur => this.save_script_text(window, cx),
            _ => {}
        });
        Self {
            editor,
            key: None,
            saved: String::new(),
            info: None,
            problems: Vec::new(),
            from_game: false,
            failed: None,
            working: Vec::new(),
            in_front: false,
            version: 0,
            check: None,
            _changes: changes,
        }
    }

    fn close(&mut self) {
        self.key = None;
        self.info = None;
        self.problems.clear();
        self.failed = None;
        self.check = None;
        self.in_front = false;
    }
}

/// What a script does and its whole text, with a warning before it is turned on. `height` is how much room there is.
pub fn script_parts(
    uses: &stopar_app::ScriptUses,
    text: &str,
    scroll: &UniformListScrollHandle,
    height: f32,
    warn: bool,
) -> Div {
    let use_ = |title: &'static str, mut names: Vec<String>| {
        names.iter_mut().for_each(|name| *name = crate::agents::shortened(name, 40));
        const SHOWN: usize = 6;
        let more = names.len().saturating_sub(SHOWN);
        let mut text = names.into_iter().take(SHOWN).collect::<Vec<_>>().join(", ");
        if more > 0 {
            text.push_str(&format!(" and {more} more"));
        }
        column().gap(px(1.)).child(div().child(title)).when(!text.is_empty(), |this| {
            this.child(div().font_family(MONO).text_size(px(12.)).text_color(rgb(TEXT_3)).child(text))
        })
    };
    let small = |text: &'static str| div().text_size(px(12.)).text_color(rgb(TEXT_2)).child(text);
    let left = column()
        .id("consent-uses")
        .w(px(300.))
        .flex_shrink_0()
        .p(px(12.))
        .gap(px(12.))
        .overflow_y_scroll()
        .border_r_1()
        .border_color(rgb(LINE))
        .child(small("What the script does"))
        .child(use_("Changes code or values of the game", uses.changed.clone()))
        .when(!uses.allocated.is_empty(), |this| this.child(use_("Adds code to the game", uses.allocated.clone())))
        .when(!uses.patterns.is_empty(), |this| {
            this.child(use_("Searches the memory of the game", uses.patterns.clone()))
        })
        .when(!uses.registered.is_empty(), |this| {
            this.child(use_("Gives names to addresses", uses.registered.clone()))
        });
    let parts = if text.len() <= MAX_COLORED { paint(text) } else { Vec::new() };
    let parts = parts.into_iter().map(|(range, paint)| (range, color(paint))).collect();
    let lines = text.matches('\n').count() + 1;
    let code = numbered("consent-code", text, parts, scroll);
    let right = column()
        .flex_1()
        .min_w_0()
        .p(px(12.))
        .gap(px(8.))
        .child(
            row()
                .child(small("Text of the script"))
                .child(space())
                .child(div().text_size(px(12.)).text_color(rgb(TEXT_3)).child(count(lines, "line"))),
        )
        .child(div().flex_1().min_h_0().child(code));
    let height = height.clamp(140., 320.).min((lines as f32 * 19. + 60.).max(230.));
    column().child(div().flex().h(px(height)).child(left).child(right)).when(warn, |this| {
        this.child(
            row()
                .items_start()
                .gap(px(8.))
                .px(px(12.))
                .py(px(10.))
                .border_t_1()
                .border_color(rgb(LINE))
                .child(icon("triangle-alert").mt(px(2.)).text_color(rgb(CHANGED)))
                .child(div().flex_1().min_w_0().child(
                    "Nothing limits the code that a script adds to the game. It can do anything your account can, \
                     so turn on only scripts you trust.",
                )),
        )
    })
}

/// Columns of a line of a script in a question. A longer one goes on in the next row, so that nothing lies out of sight.
const COLUMNS: usize = 60;

/// Where rows begin and end, and the number of the line in the first row of each.
fn rows_of(text: &str) -> Vec<(Range<usize>, Option<usize>)> {
    let mut out = Vec::new();
    let mut start = 0;
    for (number, line) in text.split('\n').enumerate() {
        let (mut from, mut used, mut first) = (start, 0, Some(number + 1));
        for (at, c) in line.char_indices() {
            // Letters of East Asia are twice as wide.
            let wide = if c >= '\u{1100}' { 2 } else { 1 };
            if used + wide > COLUMNS {
                out.push((from..start + at, first.take()));
                (from, used) = (start + at, 0);
            }
            used += wide;
        }
        out.push((from..start + line.len(), first));
        start += line.len() + 1;
    }
    out
}

/// Lines of a text that can only be read, with numbers and colors. The parts are sorted and do not overlap.
pub fn numbered(
    id: &'static str,
    text: &str,
    parts: Vec<(Range<usize>, u32)>,
    scroll: &UniformListScrollHandle,
) -> impl IntoElement + use<> {
    let (text, parts): (Rc<str>, _) = (text.into(), Rc::new(parts));
    let rows = rows_of(&text);
    uniform_list(id, rows.len(), move |range, _, _| {
        let row_of = |i: usize| {
            let (Range { start, end }, number) = rows[i].clone();
            let from = parts.partition_point(|(part, _)| part.end <= start);
            let marks = parts[from..].iter().take_while(|(part, _)| part.start < end).map(|(part, color)| {
                let range = part.start.max(start) - start..part.end.min(end) - start;
                (range, HighlightStyle { color: Some(rgb(*color).into()), ..Default::default() })
            });
            let line = SharedString::from(text[start..end].replace('\t', " "));
            row()
                .h(px(19.))
                .font_family(MONO)
                .text_size(px(12.))
                .whitespace_nowrap()
                .child(
                    div()
                        .w(px(34.))
                        .flex_shrink_0()
                        .pr(px(12.))
                        .text_right()
                        .text_color(rgb(TEXT_3))
                        .child(number.map_or("…".into(), |n| n.to_string())),
                )
                .child(StyledText::new(line).with_highlights(marks.collect::<Vec<_>>()))
        };
        range.map(row_of).collect::<Vec<_>>()
    })
    .track_scroll(scroll)
    .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
    .size_full()
}

impl Main {
    /// Shows a script of the table next to the code.
    pub fn open_script(&mut self, key: Key, window: &mut Window, cx: &mut Context<Self>) {
        self.open_script_at(key, None, window, cx);
    }

    /// `line` puts the cursor below the line with this text.
    fn open_script_at(&mut self, key: Key, line: Option<&'static str>, window: &mut Window, cx: &mut Context<Self>) {
        if self.script.key != Some(key) {
            self.save_script_text(window, cx);
            self.script.close();
        }
        self.run(Command::Script { key }, window, cx, move |this, reply, window, cx| {
            let Reply::Script(info) = reply else { return };
            this.script.key = Some(key);
            this.script.in_front = true;
            this.script.saved = info.text.clone();
            this.script.editor.update(cx, |editor, cx| {
                if editor.value() != info.text.as_str() {
                    editor.set_value(info.text.clone(), window, cx);
                }
            });
            // Where a script that is on has changed the game.
            if let Some(place) = info.places.first().copied() {
                this.show_code(place, window, cx);
            }
            let below = line.and_then(|text| info.text.lines().position(|l| l.contains(text)));
            this.show_script_info(*info, cx);
            this.show_memory(window, cx);
            this.script.editor.update(cx, |editor, cx| {
                let at = Position::new(below.map_or(0, |row| row as u32 + 1), 0);
                editor.set_cursor_position(at, window, cx);
                editor.focus(window, cx);
            });
        });
    }

    fn show_script_info(&mut self, info: ScriptInfo, cx: &mut Context<Self>) {
        if !self.script.from_game {
            self.script.problems = info.problems.clone();
        }
        self.script.info = Some(info);
        self.mark_problems(cx);
    }

    /// Underlines the lines with mistakes.
    fn mark_problems(&mut self, cx: &mut Context<Self>) {
        let problems = self.script.problems.clone();
        self.script.editor.update(cx, |editor, cx| {
            let (text, value) = (editor.text().clone(), editor.value());
            let Some(marks) = editor.diagnostics_mut() else { return };
            marks.reset(&text);
            for problem in &problems {
                let row = problem.line.saturating_sub(1);
                let Some(line) = value.split('\n').nth(row) else { continue };
                let units = |text: &str| text.encode_utf16().count() as u32;
                let start = units(&line[..line.len() - line.trim_start().len()]);
                let range = Position::new(row as u32, start)..Position::new(row as u32, units(line.trim_end()));
                let mark = Diagnostic::new(range, sentence(&problem.text));
                marks.push(mark.with_severity(DiagnosticSeverity::Error));
            }
            cx.notify();
        });
        cx.notify();
    }

    fn script_typed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.script.editor.read(cx).value() == self.script.saved.as_str() {
            return;
        }
        // What was wrong before may not be any more.
        self.script.from_game = false;
        self.script.failed = None;
        self.script.check = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(PAUSE).await;
            let _ = this.update_in(cx, |this, window, cx| this.save_script_text(window, cx));
        }));
        cx.notify();
    }

    /// Puts what was typed into the table.
    pub fn save_script_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.script.check = None;
        let Some(key) = self.script.key else { return };
        let text = self.script.editor.read(cx).value().to_string();
        if text == self.script.saved {
            return;
        }
        let old = std::mem::replace(&mut self.script.saved, text.clone());
        let command = Command::ReplaceScript { key, old, text };
        self.attempt(command, window, cx, move |this, reply, window, cx| match reply {
            Ok(_) => this.read_script(key, window, cx),
            Err(Error::ScriptChanged) => this.script_changed_elsewhere(key, window, cx),
            Err(e) => this.fail(&e, cx),
        });
    }

    /// Lua has changed the text that is being edited. What the user wrote stays in the editor and is only put into the
    /// table with the next key, when they know.
    fn script_changed_elsewhere(&mut self, key: Key, window: &mut Window, cx: &mut Context<Self>) {
        self.attempt(Command::Script { key }, window, cx, move |this, reply, _, cx| {
            if let Ok(Reply::Script(info)) = reply
                && this.script.key == Some(key)
            {
                this.script.saved = info.text.clone();
                this.warn("Lua has changed this script meanwhile. Your text is still here, the next key replaces the other one.", cx);
            }
        });
    }

    /// Whether something was typed that is not in the table yet.
    pub fn script_is_typed(&self, cx: &App) -> bool {
        self.script.key.is_some() && self.script.editor.read(cx).value() != self.script.saved.as_str()
    }

    fn read_script(&mut self, key: Key, window: &mut Window, cx: &mut Context<Self>) {
        self.attempt(Command::Script { key }, window, cx, move |this, reply, window, cx| {
            if this.script.key != Some(key) {
                return;
            }
            let Ok(Reply::Script(info)) = reply else { return };
            let typed = this.script.editor.read(cx).value() != this.script.saved.as_str();
            if !typed && info.text != this.script.saved {
                // Changed elsewhere, for example by undo.
                this.script.saved = info.text.clone();
                this.script.editor.update(cx, |editor, cx| editor.set_value(info.text.clone(), window, cx));
            }
            this.show_script_info(*info, cx);
        });
    }

    /// After a change of the table: the script may be another one, or gone.
    pub fn follow_script(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(key), Some(table)) = (self.script.key, &self.table) else { return };
        if !table.entries.iter().any(|e| e.key == key) {
            self.script.close();
        } else if self.script.version != table.version {
            self.script.version = table.version;
            self.read_script(key, window, cx);
        }
    }

    pub fn is_on(&self, key: Key) -> bool {
        self.values.get(&key).is_some_and(|v| v.live == stopar_app::Live::Enabled)
    }

    fn script_name(&self, key: Key) -> String {
        let entry = self.table.as_ref().and_then(|t| t.entries.iter().find(|e| e.key == key));
        entry.map(|e| e.description.clone()).unwrap_or_default()
    }

    /// The script a shortcut is about: the open one, or the selected entry.
    pub fn current_script(&self) -> Option<Key> {
        if self.view == View::Memory {
            return self.script.key;
        }
        self.current_entry().filter(|e| matches!(e.kind, EntryKind::Script { .. })).map(|e| e.key)
    }

    pub fn toggle_current_script(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal.is_some() {
            return;
        }
        match self.current_script() {
            Some(key) => self.toggle_script(key, window, cx),
            None => self.warn("Open a script or select one in the address table first.", cx),
        }
    }

    /// Turns a script on or off. One from somebody else is shown first.
    pub fn toggle_script(&mut self, key: Key, window: &mut Window, cx: &mut Context<Self>) {
        if self.script.working.contains(&key) {
            return;
        }
        if !self.status.as_ref().is_some_and(|s| s.running) {
            self.warn("Choose a running game first.", cx);
            return;
        }
        // Commands run in the order they were given, so this comes before the script is turned on.
        self.save_script_text(window, cx);
        self.script.working.push(key);
        self.script.failed = None;
        let on = self.is_on(key);
        let command = if on { Command::DisableScript { key } } else { Command::EnableScript { key } };
        self.attempt(command, window, cx, move |this, reply, window, cx| {
            this.script.working.retain(|k| *k != key);
            let name = this.script_name(key);
            let open = this.script.key == Some(key);
            if open {
                this.script.from_game = false;
            }
            match reply {
                Ok(Reply::Disabled(notes)) if notes.is_empty() => {
                    this.say(format!("{} is off, the original bytes are back.", named(&name)), cx);
                }
                Ok(Reply::Disabled(notes)) => this.warn(format!("{} is off. {}", named(&name), notes.join(" ")), cx),
                Ok(_) => this.say(format!("{} is on.", named(&name)), cx),
                Err(Error::NotAllowed) => this.ask_consent(key, window, cx),
                Err(Error::LuaNotAllowed) => this.ask_lua(Some(key), window, cx),
                Err(Error::Script(problems)) if open => {
                    // Shown at the lines.
                    this.script.from_game = true;
                    this.script.problems = problems;
                    this.mark_problems(cx);
                }
                Err(e) => {
                    let text = sentence(&e.to_string());
                    if open && this.view == View::Memory {
                        this.script.failed = Some(text.into());
                    } else if this.view != View::Scan {
                        // The address table shows it in the row of the script.
                        this.warn(format!("{}: {text}", named(&name)), cx);
                    }
                }
            }
            if open {
                this.read_script(key, window, cx);
            }
        });
    }

    fn ask_consent(&mut self, key: Key, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.script_name(key);
        self.run(Command::Script { key }, window, cx, move |this, reply, window, cx| {
            let Reply::Script(info) = reply else { return };
            let consent = Consent {
                focus: cx.focus_handle(),
                first: cx.focus_handle(),
                key,
                name,
                info: *info,
                remember: false,
                scroll: UniformListScrollHandle::new(),
            };
            this.open_modal(Modal::Consent(consent), window, cx);
        });
    }

    fn give_consent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Modal::Consent(consent)) = &self.modal else { return };
        let (key, text, remember) = (consent.key, consent.info.text.clone(), consent.remember);
        self.close_modal(window, cx);
        // Exactly what was on the screen, in case the script has changed meanwhile.
        self.run(Command::AllowScript { key, text, remember }, window, cx, move |this, _, window, cx| {
            this.toggle_script(key, window, cx);
        });
    }

    /// A script for the selected instruction.
    pub fn create_script(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.view != View::Memory || self.modal.is_some() {
            return;
        }
        let Some(line) = self.memory.code.current().filter(|l| l.readable()).cloned() else {
            self.warn("Select an instruction first.", cx);
            return;
        };
        // What a search said about the instruction is the best name there is.
        let info = self.memory.hits.current();
        let hit = info.filter(|info| info.rows.iter().any(|r| r.addr == Some(line.addr)));
        let place = crate::code::place_text(line.addr, line.module.as_ref());
        let description = hit.map_or(format!("Script at {place}"), |info| format!("{} at {place}", info.name));
        let command = Command::CreateScript { addr: line.addr, description };
        self.run(command, window, cx, |this, reply, window, cx| {
            let Reply::Added(keys) = reply else { return };
            this.reveal_entry(keys.first().copied());
            if let Some(key) = keys.first() {
                this.open_script_at(*key, Some("your code goes here"), window, cx);
            }
        });
    }

    /// An empty script in the address table.
    pub fn new_script(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal.is_some() || self.at_start() {
            return;
        }
        let add =
            Command::AddScript { parent: self.current_group(), description: "New script".into(), text: NEW.into() };
        self.run(add, window, cx, |this, reply, window, cx| {
            let Reply::Added(keys) = reply else { return };
            this.reveal_entry(keys.first().copied());
            if let Some(key) = keys.first() {
                this.open_script(*key, window, cx);
            }
        });
    }

    fn go_to_problem(&mut self, line: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.script.editor.update(cx, |editor, cx| {
            editor.set_cursor_position(Position::new(line.saturating_sub(1) as u32, 0), window, cx);
            editor.focus(window, cx);
        });
    }

    // Drawing

    /// Registers and Script share a place in a narrow window.
    pub fn side_tab(&self, label: &'static str, script: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        let on = self.script.in_front == script;
        div()
            .id(label)
            .role(Role::Tab)
            .aria_label(label)
            .flex_shrink_0()
            .rounded(px(3.))
            .text_color(rgb(if on { TEXT } else { TEXT_2 }))
            .when(on, |this| this.font_weight(FontWeight::SEMIBOLD))
            .when(!on, |this| this.hover(|s| s.text_color(rgb(TEXT))))
            .when(self.tab(), |this| this.tab_index(0).focus_visible(focused))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.script.in_front = script;
                cx.notify();
            }))
            .child(label)
    }

    pub fn script_panel(&mut self, narrow: bool, cx: &mut Context<Self>) -> Div {
        let tab = self.tab();
        let Some(key) = self.script.key else { return div() };
        let (on, working) = (self.is_on(key), self.script.working.contains(&key));
        let running = self.status.as_ref().is_some_and(|s| s.running);
        let entry = self.table.as_ref().and_then(|t| Some((t, t.entries.iter().find(|e| e.key == key)?)));
        let unusable = entry.and_then(|(table, entry)| table.unsupported(entry));
        let button = Button::new("toggle-script", if on { "Disable" } else { "Enable" });
        let button = if on { button } else { button.primary() };
        let head = panel_bar()
            .map(|this| match narrow {
                true => this.child(self.side_tab("Registers", false, cx)).child(self.side_tab("Script", true, cx)),
                false => this.child(line("Script").flex_shrink_0().font_weight(FontWeight::SEMIBOLD)),
            })
            .child(line(self.script_name(key)).flex_1().text_color(rgb(TEXT_2)))
            .when(on, |this| this.child(div().flex_shrink_0().text_color(rgb(OK)).child("On")))
            .child(
                button
                    .small()
                    .keys("Ctrl Enter")
                    .enabled(running && !working && (on || unusable.is_none()))
                    .tab(tab)
                    .build(cx.listener(move |this, _, window, cx| this.toggle_script(key, window, cx))),
            );
        let editor = Editor::new(&self.script.editor)
            .aria_label("Text of the script")
            .appearance(false)
            .bordered(false)
            .gutter_style(
                GutterStyle::default()
                    .with_gap(px(12.))
                    .with_line_number_color(rgb(TEXT_3).into())
                    .with_active_line_number_color(rgb(TEXT_2).into()),
            )
            .font_family(MONO)
            .text_size(px(12.))
            .line_height(px(19.))
            .h(relative(1.));
        let body = div().key_context("Script").flex_1().min_h_0().pt(px(6.)).child(editor);
        let mut notes = Vec::new();
        for (i, problem) in self.script.problems.iter().take(3).enumerate() {
            let at = problem.line;
            let text = format!("Line {at}: {}", sentence(&problem.text));
            notes.push(
                div()
                    .id(("problem", i))
                    .role(Role::Button)
                    .aria_label(text.clone())
                    .text_color(rgb(ERROR))
                    .rounded(px(3.))
                    .hover(|s| s.bg(rgb(HOVER)))
                    .on_click(cx.listener(move |this, _, window, cx| this.go_to_problem(at, window, cx)))
                    .child(text)
                    .into_any_element(),
            );
        }
        let note = |color: u32, text: SharedString| div().text_color(rgb(color)).child(text).into_any_element();
        notes.extend(unusable.map(|why| note(CHANGED, format!("{why}.").into())));
        if self.script.problems.len() > 3 {
            notes.push(note(TEXT_2, format!("and {} more", self.script.problems.len() - 3).into()));
        }
        notes.extend(self.script.failed.clone().map(|text| note(ERROR, text)));
        if self.script.info.as_ref().is_some_and(|i| i.on && i.changed) {
            notes.push(note(CHANGED, "Turn it off and on again to use the changes.".into()));
        }
        if self.script.info.as_ref().is_some_and(|i| !i.allowed) && notes.is_empty() {
            notes.push(note(TEXT_2, "It comes from the opened table. Stopar asks before it runs.".into()));
        }
        let notes = (!notes.is_empty()).then(|| {
            column()
                .id("script-notes")
                .flex_shrink_0()
                .max_h(px(120.))
                .overflow_y_scroll()
                .px(px(12.))
                .py(px(8.))
                .gap(px(4.))
                .border_t_1()
                .border_color(rgb(LINE))
                .text_size(px(12.))
                .children(notes)
        });
        panel().child(head).child(body).children(notes)
    }

    pub fn consent_view(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let Some(Modal::Consent(consent)) = &self.modal else { return div() };
        let file = self.table.as_ref().and_then(|t| t.path.as_deref()).map(crate::table::file_name);
        let height = f32::from(window.viewport_size().height) - 330.;
        let parts = script_parts(&consent.info.uses, &consent.info.text, &consent.scroll, height, true);
        let first = consent.first.clone();
        let remember = consent.remember;
        column()
            .w(px(820.))
            .child(Self::head(format!("Turn on {} from this table?", named(&consent.name)), file))
            .child(parts)
            .child(
                dialog_foot()
                    .child(checkbox(
                        "remember-script",
                        "Remember until the script changes",
                        remember,
                        true,
                        true,
                        cx.listener(|this, _, _, cx| {
                            if let Some(Modal::Consent(consent)) = &mut this.modal {
                                consent.remember = !consent.remember;
                            }
                            cx.notify();
                        }),
                    ))
                    .child(space())
                    .child(
                        Button::new("allow-script", "Turn on")
                            .build(cx.listener(|this, _, window, cx| this.give_consent(window, cx))),
                    )
                    .child(
                        Button::new("keep-off", "Keep it off")
                            .primary()
                            .keys("Enter")
                            .focus(&first)
                            .build(cx.listener(|this, _, window, cx| this.close_modal(window, cx))),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::rows_of;

    #[test]
    fn long_lines_go_on_in_the_next_row() {
        let text = format!("a\n\n{}\nžluť", "x".repeat(130));
        let rows = rows_of(&text);
        let shown: Vec<(usize, Option<usize>)> = rows.iter().map(|(r, n)| (r.len(), *n)).collect();
        assert_eq!(shown, [(1, Some(1)), (0, Some(2)), (60, Some(3)), (60, None), (10, None), (6, Some(4))]);
        // Nothing is left out.
        let whole: String = rows.iter().map(|(r, _)| &text[r.clone()]).collect();
        assert_eq!(whole, text.replace('\n', ""));
        assert_eq!(rows_of(&"字".repeat(31)).len(), 2);
    }
}
