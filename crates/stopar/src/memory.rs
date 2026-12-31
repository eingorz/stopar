//! The memory view: code above, bytes below, and on the right what works with an address.

use crate::{
    code::CodePane,
    dialogs::Modal,
    hex::HexPane,
    hits::Hits,
    results::NO_DESCRIPTION,
    theme::*,
    widgets::*,
    window::{Main, Subject, View, sentence},
};
use gpui_kit::{component::input::InputState, prelude::*, *};
use stopar_app::{CodeLine, Command, Error, Fields, MAX_CODE, Reply, ValueKind, Watching, core::Kind};

/// Places to go back to.
const MAX_HISTORY: usize = 100;

/// Where the user was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Spot {
    pub code: Option<(u64, u64)>,
    /// The first row, and both ends of the selection.
    pub bytes: Option<(u64, u64, u64)>,
}

pub struct MemoryView {
    pub code: CodePane,
    pub hex: HexPane,
    pub hits: Hits,
    back: Vec<Spot>,
    forward: Vec<Spot>,
}

/// The form for new bytes.
pub struct BytesForm {
    pub focus: FocusHandle,
    pub addr: u64,
    /// What is there now, as instructions where it is code.
    before: Vec<u8>,
    now: Vec<CodeLine>,
    pub input: Entity<InputState>,
    /// Instructions are typed, not bytes.
    text: bool,
    /// The new bytes, once the instructions are translated.
    translated: Option<Vec<u8>>,
    after: Vec<CodeLine>,
    error: Option<SharedString>,
    _changes: Subscription,
}

impl BytesForm {
    fn code(&self) -> bool {
        self.now.first().is_some_and(|l| l.code)
    }
}

impl MemoryView {
    pub fn new(window: &mut Window, cx: &mut Context<Main>) -> Self {
        Self {
            code: CodePane::new(window, cx),
            hex: HexPane::new(window, cx),
            hits: Hits::new(cx),
            back: Vec::new(),
            forward: Vec::new(),
        }
    }

    /// Another process is attached, so no address means anything any more.
    pub fn attached(&mut self) {
        self.code.reset();
        self.hex.reset();
        self.hits.reset();
        self.back.clear();
        self.forward.clear();
    }

    fn spot(&self) -> Spot {
        Spot { code: self.code.spot(), bytes: self.hex.spot() }
    }
}

/// Hexadecimal bytes with or without spaces.
pub fn parse_bytes(text: &str) -> Result<Vec<u8>, &'static str> {
    let digits: Vec<u8> = text.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if digits.is_empty() {
        return Err("Enter the new bytes.");
    }
    if digits.len() % 2 == 1 {
        return Err("Each byte needs two digits.");
    }
    let byte = |pair: &[u8; 2]| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok();
    let bytes: Option<Vec<u8>> = digits.as_chunks::<2>().0.iter().map(byte).collect();
    bytes.ok_or("Only hexadecimal digits can be used.")
}

pub fn hex_text(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(" ")
}

impl Main {
    pub fn show_memory(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.at_start() {
            return;
        }
        if self.view != View::Memory {
            self.notice = self.notice.take().filter(|n| n.error);
        }
        self.view = View::Memory;
        if self.memory.hex.spot().is_none()
            && let Some((addr, kind)) = self.subject_address()
        {
            self.memory.hex.show(addr, kind.size());
        }
        if self.memory.code.spot().is_none() {
            self.show_main_module(window, cx);
        }
        self.focus_memory(window, cx);
        self.refresh();
        cx.notify();
    }

    /// Something to start from: the code of the program itself.
    fn show_main_module(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(file) = self.status.as_ref().filter(|s| s.running).map(|s| s.process.file.clone()) else { return };
        self.run(Command::ListModules, window, cx, move |this, reply, window, cx| {
            let Reply::Modules(all) = reply else { return };
            let own = all.iter().find(|m| m.name.eq_ignore_ascii_case(&file)).or(all.first());
            if let Some(module) = own.filter(|_| this.memory.code.spot().is_none()) {
                // Behind the headers.
                let start = module.base + 0x1000;
                this.memory.code.jump(start, start);
                if this.memory.hex.spot().is_none() {
                    this.memory.hex.show(module.base, 1);
                }
                this.refresh();
                let _ = window;
                cx.notify();
            }
        });
    }

    pub fn focus_memory(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.memory.code.focus.focus(window, cx);
    }

    /// The part of the view with the focus is about bytes, not about code.
    pub fn in_bytes(&self, window: &Window, cx: &App) -> bool {
        self.memory.hex.focus.is_focused(window) || self.memory.hex.input.read(cx).focus_handle(cx).is_focused(window)
    }

    fn leave_spot(&mut self) {
        let spot = self.memory.spot();
        if self.memory.back.last() != Some(&spot) {
            self.memory.back.push(spot);
            let surplus = self.memory.back.len().saturating_sub(MAX_HISTORY);
            self.memory.back.drain(..surplus);
        }
        self.memory.forward.clear();
    }

    pub fn can_go(&self, back: bool) -> bool {
        if back { !self.memory.back.is_empty() } else { !self.memory.forward.is_empty() }
    }

    pub fn go_back(&mut self, back: bool, cx: &mut Context<Self>) {
        if self.view != View::Memory || self.modal.is_some() {
            return;
        }
        let now = self.memory.spot();
        let (from, to) = if back {
            (&mut self.memory.back, &mut self.memory.forward)
        } else {
            (&mut self.memory.forward, &mut self.memory.back)
        };
        let Some(spot) = from.pop() else { return };
        to.push(now);
        if let Some((top, cursor)) = spot.code {
            self.memory.code.jump(top, cursor);
        }
        if let Some((top, cursor, anchor)) = spot.bytes {
            self.memory.hex.jump(top, cursor, anchor);
        }
        self.refresh();
        cx.notify();
    }

    /// Shows an instruction with a few lines above it.
    pub fn show_code(&mut self, addr: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.leave_spot();
        self.view = View::Memory;
        let above = self.memory.code.rows() / 3;
        self.run(Command::Disassemble { addr, before: above, after: 0 }, window, cx, move |this, reply, _, cx| {
            let Reply::Code(view) = reply else { return };
            // Memory without anything in it is not worth lines above.
            let start = view.lines[..view.at].iter().position(CodeLine::readable).unwrap_or(view.at);
            let cursor = view.lines.get(view.at).map_or(addr, |l| l.addr);
            this.memory.code.jump(view.lines.get(start).map_or(addr, |l| l.addr), cursor);
            cx.notify();
        });
    }

    pub fn show_bytes(&mut self, addr: u64, len: usize, cx: &mut Context<Self>) {
        self.leave_spot();
        self.view = View::Memory;
        self.memory.hex.show(addr, len);
        self.refresh();
        cx.notify();
    }

    /// From a result or an entry to its bytes.
    pub fn show_subject(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal.is_some() || self.view == View::Memory {
            return;
        }
        let Some((addr, kind)) = self.subject_address() else {
            self.warn("Select a result or an entry of the table first.", cx);
            return;
        };
        self.show_bytes(addr, kind.size(), cx);
        self.show_memory(window, cx);
        self.memory.hex.focus.focus(window, cx);
    }

    /// An address typed into the field of a panel or into the list of commands.
    pub fn go_to_typed(&mut self, address: String, bytes: bool, window: &mut Window, cx: &mut Context<Self>) {
        let kind = ValueKind::Number(Kind::Byte);
        let fields = Fields { description: String::new(), address, offsets: Vec::new(), kind };
        self.run(Command::Evaluate { fields, parent: None }, window, cx, move |this, reply, window, cx| {
            let Reply::Evaluated(addr, value) = reply else { return };
            if value.is_none() {
                this.warn(format!("Nothing can be read at {addr:X}."), cx);
            }
            if bytes {
                this.show_bytes(addr, 1, cx);
                this.memory.hex.focus.focus(window, cx);
            } else {
                this.show_code(addr, window, cx);
                this.memory.code.focus.focus(window, cx);
            }
        });
    }

    pub fn focus_address(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = if self.in_bytes(window, cx) { &self.memory.hex.input } else { &self.memory.code.input };
        crate::dialogs::focus_all(&input.clone(), window, cx);
    }

    /// Enter. Returns whether something here took it.
    pub fn confirm_memory(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for (input, bytes) in [(self.memory.code.input.clone(), false), (self.memory.hex.input.clone(), true)] {
            if input.read(cx).focus_handle(cx).is_focused(window) {
                let text = input.read(cx).value().trim().to_owned();
                self.go_to_typed(text, bytes, window, cx);
                return;
            }
        }
        if self.memory.hits.list.focus.is_focused(window) {
            self.open_hit(window, cx);
            self.memory.code.focus.focus(window, cx);
        } else if self.memory.hex.focus.is_focused(window) {
            self.follow_pointer(window, cx);
        } else if self.memory.code.focus.is_focused(window) {
            self.follow_line(window, cx);
        }
    }

    /// Goes where the selected instruction leads, or shows the memory it works with.
    pub fn follow_line(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(line) = self.memory.code.current().cloned() else { return };
        match (line.target, line.memory) {
            (Some(target), _) => self.show_code(target, window, cx),
            (None, Some(memory)) => self.show_bytes(memory, 4, cx),
            _ => self.say("This instruction leads to no fixed address.", cx),
        }
    }

    fn follow_pointer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let wide = self.status.as_ref().is_none_or(|s| s.bits == stopar_app::Bits::B64);
        let Some(addr) = self.memory.hex.pointer(if wide { 8 } else { 4 }) else { return };
        let kind = ValueKind::Number(Kind::Byte);
        let fields = Fields { description: String::new(), address: format!("{addr:X}"), offsets: Vec::new(), kind };
        self.run(Command::Evaluate { fields, parent: None }, window, cx, move |this, reply, _, cx| match reply {
            Reply::Evaluated(addr, Some(_)) => this.show_bytes(addr, 1, cx),
            _ => this.say("The selected bytes are not an address of readable memory.", cx),
        });
    }

    /// Up, Down, Page Up and the like. Returns whether the view took it.
    pub fn move_in_memory(&mut self, step: Step, extend: bool, window: &Window, cx: &mut Context<Self>) -> bool {
        if self.view != View::Memory || self.modal.is_some() {
            return false;
        }
        if self.memory.code.focus.is_focused(window) {
            self.memory.code.step(step, extend);
        } else if self.memory.hex.focus.is_focused(window) {
            self.memory.hex.step(step, extend);
        } else {
            return false;
        }
        self.refresh();
        cx.notify();
        true
    }

    pub fn copy_memory(&mut self, window: &Window, cx: &mut Context<Self>) -> bool {
        if self.view != View::Memory {
            return false;
        }
        let (text, what) = if self.memory.code.focus.is_focused(window) {
            let lines = self.memory.code.selected();
            let count = lines.len();
            let text = lines.iter().map(|l| copied(l)).collect::<Vec<_>>().join("\n");
            (text, if count == 1 { "The instruction".to_owned() } else { format!("{count} instructions") })
        } else if self.memory.hex.focus.is_focused(window) {
            let (_, bytes) = self.memory.hex.selected();
            let text = hex_text(&bytes);
            (text, if bytes.len() == 1 { "1 byte".to_owned() } else { format!("{} bytes", bytes.len()) })
        } else if let Some(row) = self.current_hit() {
            (copied(&row.line), "The instruction".to_owned())
        } else {
            return true;
        };
        if text.is_empty() {
            return true;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.say(format!("{what} copied."), cx);
        true
    }

    // What writes and accesses

    /// The address in question, its type, and what it is called.
    fn watch_subject(&self, window: &Window, cx: &App) -> Option<(u64, ValueKind, String)> {
        if self.view == View::Memory {
            let named = |addr: u64| self.name_of(addr).unwrap_or_else(|| format!("{addr:X}"));
            if self.memory.code.focus.is_focused(window) {
                let addr = self.memory.code.current()?.memory?;
                return Some((addr, ValueKind::Number(Kind::Bytes4), named(addr)));
            }
            if self.in_bytes(window, cx) || self.memory.hits.list.focus.is_focused(window) {
                let (addr, bytes) = self.memory.hex.selected();
                // A single byte is mostly just where the cursor is.
                let columns = self.memory.hex.columns;
                let (addr, kind) = match bytes.len() {
                    0 | 1 => (addr - addr % columns.size() as u64, ValueKind::Number(columns)),
                    n if n == columns.size() => (addr, ValueKind::Number(columns)),
                    2 => (addr, ValueKind::Number(Kind::Bytes2)),
                    4 => (addr, ValueKind::Number(Kind::Bytes4)),
                    8 => (addr, ValueKind::Number(Kind::Bytes8)),
                    n => (addr, ValueKind::Bytes(n)),
                };
                return Some((addr, kind, named(addr)));
            }
            return None;
        }
        let (addr, kind) = self.subject_address()?;
        let name = match self.subject? {
            Subject::Entry(key) => {
                self.table.as_ref()?.entries.iter().find(|e| e.key == key).map(|e| e.description.clone())
            }
            Subject::Address(..) => self.name_of(addr),
        };
        let name = name.filter(|n| !n.is_empty() && n != NO_DESCRIPTION).unwrap_or_else(|| format!("{addr:X}"));
        Some((addr, kind, name))
    }

    /// Name of the entry of the table with the address.
    fn name_of(&self, addr: u64) -> Option<String> {
        let key = self.values.values().find(|v| v.address == Some(addr))?.key;
        let entry = self.table.as_ref()?.entries.iter().find(|e| e.key == key)?;
        Some(entry.description.clone()).filter(|d| !d.is_empty() && d != NO_DESCRIPTION)
    }

    pub fn find_access(&mut self, access: Watching, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal.is_some() || self.at_start() {
            return;
        }
        if !self.status.as_ref().is_some_and(|s| s.running) {
            self.warn("Choose a running game first.", cx);
            return;
        }
        let Some((addr, kind, name)) = self.watch_subject(window, cx) else {
            self.warn(
                if self.view == View::Memory {
                    "Select bytes in the memory below first, or an instruction with a fixed address."
                } else {
                    "Select a result or an entry of the table first."
                },
                cx,
            );
            return;
        };
        self.watch(addr, kind, name, access, window, cx);
    }

    pub fn watch(
        &mut self,
        addr: u64,
        kind: ValueKind,
        name: String,
        access: Watching,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let len = kind.size();
        let command = Command::Watch { addr, len, access, name };
        self.run(command, window, cx, move |this, reply, window, cx| {
            let Reply::Watching(id) = reply else { return };
            this.memory.hits.started(id, kind);
            if this.view != View::Memory {
                this.leave_spot();
                this.memory.hex.show(addr, len);
                this.show_memory(window, cx);
            }
            this.memory.hits.list.focus.focus(window, cx);
        });
    }

    // Editing

    /// Selected bytes, or those of the selected instructions. With `text`, instructions can be typed.
    pub fn edit_bytes(&mut self, text: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.view != View::Memory || self.modal.is_some() {
            return;
        }
        let (addr, bytes) = if self.memory.hex.focus.is_focused(window) && !text {
            self.memory.hex.selected()
        } else {
            let lines = self.memory.code.selected();
            let bytes: Vec<u8> = lines.iter().flat_map(|l| l.bytes.clone()).collect();
            (lines.first().map_or(0, |l| l.addr), bytes)
        };
        if bytes.is_empty() {
            self.warn("There is nothing to change, this memory cannot be read.", cx);
            return;
        }
        let command = Command::PreviewCode { addr, bytes: bytes.clone() };
        self.run(command, window, cx, move |this, reply, window, cx| {
            let Reply::Code(view) = reply else { return };
            if view.lines.first().is_some_and(|l| l.code) && bytes.len() > MAX_CODE {
                this.warn(sentence(&Error::TooMuchCode.to_string()), cx);
                return;
            }
            let shown = match text {
                true => view.lines.iter().map(CodeLine::text).collect::<Vec<_>>().join("; "),
                false => hex_text(&bytes),
            };
            let input = cx.new(|cx| InputState::new(window, cx).default_value(shown));
            let changes = cx.subscribe_in(&input, window, |this, _, event, window, cx| {
                if matches!(event, component::input::InputEvent::Change) {
                    this.bytes_changed(window, cx);
                }
            });
            let form = BytesForm {
                focus: cx.focus_handle(),
                addr,
                before: bytes.clone(),
                after: Vec::new(),
                now: view.lines,
                input: input.clone(),
                text,
                translated: text.then(|| bytes.clone()),
                error: None,
                _changes: changes,
            };
            this.open_modal(Modal::Bytes(form), window, cx);
            crate::dialogs::focus_all(&input, window, cx);
        });
    }

    /// What would be written: shorter code is filled up with instructions that do nothing.
    fn new_bytes(form: &BytesForm, cx: &App) -> Result<Vec<u8>, SharedString> {
        const NOP: u8 = 0x90;
        let mut bytes = match form.text {
            true => form.translated.clone().ok_or("The instructions are not translated yet.")?,
            false => parse_bytes(&form.input.read(cx).value())?,
        };
        if form.text && bytes.len() > form.before.len() {
            let (needed, room) = (bytes.len(), count(form.before.len(), "byte"));
            return Err(format!("This needs {needed} bytes and there is room for {room}. Select more lines.").into());
        }
        if bytes.len() > form.before.len() {
            return Err(format!("There is room for {}.", count(form.before.len(), "byte")).into());
        }
        if form.code() {
            bytes.resize(form.before.len(), NOP);
        }
        Ok(bytes)
    }

    fn bytes_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Modal::Bytes(form)) = &mut self.modal else { return };
        form.error = None;
        if form.text {
            form.translated = None;
            let (addr, typed) = (form.addr, form.input.read(cx).value().to_string());
            let command = Command::Assemble { addr, text: typed.replace(';', "\n") };
            self.attempt(command, window, cx, move |this, reply, window, cx| {
                let Some(Modal::Bytes(form)) = &mut this.modal else { return };
                if form.addr != addr || form.input.read(cx).value() != typed.as_str() {
                    return;
                }
                match reply {
                    Ok(Reply::Bytes(bytes)) => form.translated = Some(bytes),
                    Err(Error::Script(problems)) => {
                        form.after.clear();
                        form.error = problems.first().map(|p| sentence(&p.text).into());
                        return;
                    }
                    Err(e) => form.error = Some(sentence(&e.to_string()).into()),
                    Ok(_) => {}
                }
                this.preview_bytes(window, cx);
            });
            return;
        }
        self.preview_bytes(window, cx);
    }

    fn preview_bytes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Modal::Bytes(form)) = &mut self.modal else { return };
        match Self::new_bytes(form, cx) {
            Err(e) => {
                form.after.clear();
                form.error = Some(e);
                cx.notify();
            }
            Ok(bytes) if form.code() => {
                let addr = form.addr;
                self.run(Command::PreviewCode { addr, bytes }, window, cx, move |this, reply, _, _| {
                    if let (Some(Modal::Bytes(form)), Reply::Code(view)) = (&mut this.modal, reply)
                        && form.addr == addr
                    {
                        form.after = view.lines;
                    }
                });
            }
            Ok(_) => cx.notify(),
        }
    }

    pub fn save_bytes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Modal::Bytes(form)) = &mut self.modal else { return };
        let (addr, code) = (form.addr, form.code());
        let bytes = match Self::new_bytes(form, cx) {
            Ok(bytes) => bytes,
            Err(e) => {
                form.error = Some(e);
                cx.notify();
                return;
            }
        };
        self.attempt(Command::WriteMemory { addr, bytes }, window, cx, move |this, reply, window, cx| match reply {
            Ok(_) => {
                this.close_modal(window, cx);
                this.say(
                    if code {
                        "The code is changed. Ctrl Z takes it back, and so does the end of Stopar."
                    } else {
                        "The bytes are written. Ctrl Z reverts them."
                    },
                    cx,
                );
            }
            Err(e) => {
                if let Some(Modal::Bytes(form)) = &mut this.modal {
                    form.error = Some(sentence(&e.to_string()).into());
                }
            }
        });
    }

    pub fn bytes_view(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let Some(Modal::Bytes(form)) = &self.modal else { return div() };
        let code = form.code();
        let lines = |title: &'static str, lines: &[CodeLine], color: u32| {
            const SHOWN: usize = 8;
            let more = lines.len().saturating_sub(SHOWN);
            column()
                .gap(px(3.))
                .child(div().text_size(px(12.)).text_color(rgb(TEXT_2)).child(title))
                .children(lines.iter().take(SHOWN).map(|l| mono(crate::code::short_text(l)).text_color(rgb(color))))
                .when(more > 0, |this| this.child(div().text_color(rgb(TEXT_3)).child(format!("and {more} more"))))
        };
        let warning = code.then(|| {
            row().items_start().gap(px(8.)).child(icon("triangle-alert").mt(px(2.)).text_color(rgb(CHANGED))).child(
                div().flex_1().min_w_0().text_color(rgb(TEXT_2)).child(
                    "This is code of the game. Wrong bytes can crash it, so save the game first. Stopar holds the \
                     game for a moment, writes them, and puts the old ones back when it ends.",
                ),
            )
        });
        let title = match (form.text, code) {
            (true, _) => "Assemble",
            (false, true) => "Change code",
            (false, false) => "Edit bytes",
        };
        let label = if form.text { "New instructions, separated by semicolons" } else { "New bytes" };
        let changed = !form.after.is_empty();
        column()
            .key_context("Form")
            .w(px(520.))
            .child(Self::head(title, Some(format!("{:X}", form.addr))))
            .child(
                column()
                    .p(px(14.))
                    .gap(px(12.))
                    .children(warning)
                    .child(field(label, crate::dialogs::text_input(&form.input, label, true, window, cx)))
                    .when(code, |this| {
                        let half = |this: Div| this.flex_1().flex_basis(px(0.)).min_w_0();
                        this.child(div().flex().gap(px(16.)).child(half(lines("Now", &form.now, TEXT_2))).child(half(
                            lines(
                                "After",
                                match () {
                                    () if form.error.is_some() => &[],
                                    () if changed => &form.after,
                                    () => &form.now,
                                },
                                TEXT,
                            ),
                        )))
                    })
                    .children(form.error.clone().map(|e| div().text_color(rgb(ERROR)).child(e))),
            )
            .child(
                crate::picker::dialog_foot().child(space()).child(Self::cancel_button(cx).build()).child(
                    Button::new("save-bytes", if code { "Change code" } else { "Write" })
                        .primary()
                        .keys("Enter")
                        .build(cx.listener(|this, _, window, cx| this.save_bytes(window, cx))),
                ),
            )
    }

    // Drawing

    pub fn memory_keys(&self, window: &Window, cx: &App) -> &'static [(&'static str, &'static str)] {
        if self.script.editor.read(cx).focus_handle(cx).is_focused(window) {
            &[("Ctrl Enter", "Enable or disable"), ("Ctrl S", "Save table"), ("Esc", "Back to the code")]
        } else if self.memory.hits.list.focus.is_focused(window) {
            &[("Enter", "Show instruction"), ("Ctrl B", "Find pointer paths"), ("Ctrl C", "Copy"), ("Alt 1", "Scan")]
        } else if self.memory.hex.focus.is_focused(window) {
            &[
                ("G", "Go to address"),
                ("F6", "What writes"),
                ("F5", "What accesses"),
                ("Ctrl E", "Edit bytes"),
                ("Enter", "Follow pointer"),
                ("Alt ←", "Back"),
            ]
        } else {
            &[
                ("G", "Go to address"),
                ("Enter", "Follow"),
                ("Alt ←", "Back"),
                ("Ctrl E", "Edit bytes"),
                ("Ctrl I", "Create script"),
            ]
        }
    }

    pub fn memory_view(&mut self, narrow: bool, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let low = window.viewport_size().height < LOW;
        let code = self.code_panel(narrow, window, cx).flex_1();
        let bytes = self.hex_panel(narrow, window, cx).h(px(if low { 180. } else { 258. })).flex_shrink_0();
        let left = column().flex_1().min_w_0().gap(px(6.)).child(code).child(bytes);
        let right = column().w(px(if narrow { 300. } else { 372. })).flex_shrink_0().gap(px(6.));
        let open = self.script.key.is_some();
        // The script needs most of the room, the list of instructions is mostly short.
        let hits = self.hits_panel(narrow, window, cx);
        let right = if !open {
            right.child(hits.flex_1().min_h(px(150.))).child(self.registers_panel(narrow, window, cx).flex_shrink_1())
        } else if narrow || low {
            let side =
                if self.script.in_front { self.script_panel(true, cx) } else { self.registers_panel(true, window, cx) };
            right.child(hits.h(px(142.)).flex_shrink_0()).child(side.flex_1())
        } else {
            let registers = self.current_hit().is_some();
            right
                .child(hits.h(px(142.)).flex_shrink_0())
                .when(registers, |this| this.child(self.registers_panel(narrow, window, cx).flex_shrink_0()))
                .child(self.script_panel(false, cx).flex_1())
        };
        div().flex().flex_1().min_h_0().gap(px(6.)).px(px(6.)).child(left).child(right)
    }
}

fn copied(line: &CodeLine) -> String {
    let place = match &line.module {
        Some((module, offset)) => format!("{module}+{offset:X}"),
        None => format!("{:X}", line.addr),
    };
    format!("{place}  {}  {}", hex_text(&line.bytes), line.text())
}

pub fn count(n: usize, what: &str) -> String {
    if n == 1 { format!("1 {what}") } else { format!("{n} {what}s") }
}

/// How the keys move in code and bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Rows(isize),
    Pages(isize),
    /// Left and right.
    Cells(isize),
}

#[cfg(test)]
mod tests {
    use super::{hex_text, parse_bytes};

    #[test]
    fn typed_bytes() {
        assert_eq!(parse_bytes("90 90\t0f1F"), Ok(vec![0x90, 0x90, 0x0f, 0x1f]));
        assert!(parse_bytes("9").is_err() && parse_bytes(" ").is_err());
        assert!(parse_bytes("zz").is_err() && parse_bytes("ž").is_err());
        assert_eq!(hex_text(&[0, 0xab]), "00 AB");
    }
}
