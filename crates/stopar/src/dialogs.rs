//! Dialogs. They are drawn in the main window over a dark layer, one at a time.

use crate::{
    form,
    palette::Palette,
    picker::{Picker, dialog_foot},
    pointers::Wanted,
    table::file_name,
    theme::*,
    widgets::*,
    window::{Main, MenuOf, sentence},
};
use gpui_kit::{
    component::input::{Input, InputEvent, InputState},
    prelude::*,
    *,
};
use std::path::PathBuf;
use stopar_app::{Command, Details, EntryKind, Fields, Key, Reply, Runtime, ValueKind, cheat_table::MAX_LEN};

pub const ENTRY_TYPES: [&str; 9] =
    ["4 Bytes", "Float", "Double", "Byte", "2 Bytes", "8 Bytes", "Text", "Text UTF-16", "Array of bytes"];
/// A type only tables from elsewhere have; it can be kept but not chosen.
const BITS: &str = "Binary";

/// What to do once the question about unsaved changes is answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum After {
    Open(PathBuf),
    New,
    Quit,
}

pub enum Modal {
    Picker(Picker),
    Palette(Palette),
    Entry(EntryForm),
    /// Rename a group or a script, or name a new group.
    Name {
        focus: FocusHandle,
        key: Option<Key>,
        parent: Option<Key>,
        input: Entity<InputState>,
    },
    /// Write a value to an address that is not in the table.
    Value {
        focus: FocusHandle,
        addr: u64,
        kind: ValueKind,
        input: Entity<InputState>,
        error: Option<SharedString>,
    },
    /// A script from somebody else is to be turned on.
    Consent(crate::script::Consent),
    /// Lua of the table wants to run.
    Lua(crate::lua::LuaConsent),
    /// Access for AI agents.
    Agents(crate::agents::AccessForm),
    /// A search that the player leads with two keys.
    Guided(crate::guided::GuidedForm),
    /// A change that an agent wants.
    Change(crate::agents::ChangeForm),
    /// The speed of time in the game.
    Speed(crate::speed::SpeedForm),
    /// Write bytes, or change code.
    Bytes(crate::memory::BytesForm),
    /// A path typed by hand, when the system has no file dialog.
    Path {
        focus: FocusHandle,
        input: Entity<InputState>,
        /// Saves a table; otherwise opens one.
        save: bool,
        after: Option<After>,
        error: Option<SharedString>,
    },
    AntiCheat {
        focus: FocusHandle,
        first: FocusHandle,
        details: Details,
        product: &'static str,
        remember: bool,
    },
    Access {
        focus: FocusHandle,
        first: FocusHandle,
        details: Details,
    },
    Unsaved {
        focus: FocusHandle,
        first: FocusHandle,
        after: After,
    },
    Overwrite {
        focus: FocusHandle,
        first: FocusHandle,
        after: Option<After>,
    },
    /// Paths that took restarts of the game to check would be lost.
    DropPaths {
        focus: FocusHandle,
        first: FocusHandle,
        /// What to look for instead.
        then: Option<Wanted>,
    },
}

pub struct EntryForm {
    focus: FocusHandle,
    pub key: Option<Key>,
    pub parent: Option<Key>,
    pub type_name: &'static str,
    /// For types that cannot be chosen.
    original: Option<ValueKind>,
    description: Entity<InputState>,
    address: Entity<InputState>,
    offsets: Entity<InputState>,
    length: Entity<InputState>,
    /// Where the address leads and what is there now, or what is wrong with it.
    preview: Result<SharedString, SharedString>,
    error: Option<SharedString>,
    _changes: Vec<Subscription>,
}

impl Modal {
    pub fn focus(&self) -> &FocusHandle {
        match self {
            Modal::Picker(p) => &p.focus,
            Modal::Palette(p) => &p.focus,
            Modal::Entry(e) => &e.focus,
            Modal::Bytes(b) => &b.focus,
            Modal::Speed(s) => &s.focus,
            Modal::Agents(a) => &a.focus,
            Modal::Change(c) => &c.focus,
            Modal::Guided(g) => &g.focus,
            Modal::Consent(c) => &c.focus,
            Modal::Lua(l) => &l.focus,
            Modal::Name { focus, .. }
            | Modal::Value { focus, .. }
            | Modal::Path { focus, .. }
            | Modal::AntiCheat { focus, .. }
            | Modal::Access { focus, .. }
            | Modal::Unsaved { focus, .. }
            | Modal::Overwrite { focus, .. }
            | Modal::DropPaths { focus, .. } => focus,
        }
    }

    pub fn anti_cheat(details: Details, product: &'static str, cx: &mut App) -> Self {
        Modal::AntiCheat { focus: cx.focus_handle(), first: cx.focus_handle(), details, product, remember: false }
    }

    pub fn access(details: Details, cx: &mut App) -> Self {
        Modal::Access { focus: cx.focus_handle(), first: cx.focus_handle(), details }
    }

    pub fn overwrite(after: Option<After>, cx: &mut App) -> Self {
        Modal::Overwrite { focus: cx.focus_handle(), first: cx.focus_handle(), after }
    }
}

impl Main {
    pub fn open_modal(&mut self, modal: Modal, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        self.editing = None;
        if self.modal.is_none() {
            self.before_modal = window.focused(cx);
        }
        match &modal {
            // The safe choice has the focus, so that Enter cannot do harm.
            Modal::Consent(consent) => consent.first.focus(window, cx),
            Modal::Lua(consent) => consent.first.focus(window, cx),
            Modal::Agents(form) => form.first.focus(window, cx),
            Modal::Change(form) => form.first.focus(window, cx),
            Modal::AntiCheat { first, .. }
            | Modal::Access { first, .. }
            | Modal::Unsaved { first, .. }
            | Modal::Overwrite { first, .. }
            | Modal::DropPaths { first, .. } => first.focus(window, cx),
            other => other.focus().focus(window, cx),
        }
        self.modal = Some(modal);
        cx.notify();
    }

    pub fn close_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.modal = None;
        self.menu = None;
        match self.before_modal.take() {
            Some(before) => before.focus(window, cx),
            None => self.focus.focus(window, cx),
        }
        cx.notify();
    }

    /// Enter in a text field of a dialog or in its list.
    pub fn confirm_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match &self.modal {
            Some(Modal::Picker(_)) => self.pick(window, cx),
            Some(Modal::Palette(_)) => self.run_command(window, cx),
            Some(Modal::Entry(_)) => self.save_entry(window, cx),
            Some(Modal::Name { .. }) => self.save_name(window, cx),
            Some(Modal::Value { .. }) => self.save_value(window, cx),
            Some(Modal::Path { .. }) => self.use_path(window, cx),
            Some(Modal::Bytes(_)) => self.save_bytes(window, cx),
            Some(Modal::Speed(_)) => self.set_typed_speed(window, cx),
            // In the field with the reason.
            Some(Modal::Change(_)) => self.answer_change(false, window, cx),
            // Buttons react to Enter themselves.
            _ => {}
        }
    }

    // Tables and files

    pub fn choose_table(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal.is_some() {
            return;
        }
        let options = PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Open cheat table".into()),
        };
        let chosen = cx.prompt_for_paths(options);
        cx.spawn_in(window, async move |this, cx| {
            let chosen = chosen.await;
            let _ = this.update_in(cx, |this, window, cx| match chosen {
                Ok(Ok(Some(paths))) => {
                    if let Some(path) = paths.into_iter().next() {
                        this.leave_table(After::Open(path), window, cx);
                    }
                }
                Ok(Err(_)) => this.type_path(PathBuf::new(), false, None, window, cx),
                _ => {}
            });
        })
        .detach();
    }

    pub fn choose_new_path(&mut self, after: Option<After>, window: &mut Window, cx: &mut Context<Self>) {
        let old = self.table.as_ref().and_then(|t| t.path.clone());
        let home = || std::env::var_os("HOME").map_or_else(|| PathBuf::from("/"), PathBuf::from);
        let dir = old.as_ref().and_then(|p| p.parent()).map_or_else(home, PathBuf::from);
        let name = match (&old, &self.status) {
            (Some(path), _) => file_name(path),
            (None, Some(status)) => format!("{}.CT", status.process.title.replace('/', "-")),
            _ => "table.CT".into(),
        };
        let chosen = cx.prompt_for_new_path(&dir, Some(&name));
        cx.spawn_in(window, async move |this, cx| {
            let chosen = chosen.await;
            let _ = this.update_in(cx, |this, window, cx| match chosen {
                Ok(Ok(Some(mut path))) => {
                    // The system dialog has asked about a file with the name the user saw, not about this one.
                    let mut overwrite = true;
                    if path.extension().is_none() {
                        path.set_extension("CT");
                        overwrite = !path.exists();
                    }
                    if overwrite {
                        this.save_to(Some(path), true, after, window, cx);
                    } else {
                        this.warn(format!("{} already exists, choose another name.", file_name(&path)), cx);
                    }
                }
                Ok(Err(_)) => this.type_path(dir.join(&name), true, after, window, cx),
                _ => {}
            });
        })
        .detach();
    }

    fn type_path(
        &mut self,
        path: PathBuf,
        save: bool,
        after: Option<After>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = path.to_string_lossy().into_owned();
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("/path/to/table.CT").default_value(text));
        let modal = Modal::Path { focus: cx.focus_handle(), input: input.clone(), save, after, error: None };
        self.open_modal(modal, window, cx);
        focus_all(&input, window, cx);
    }

    fn use_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Modal::Path { input, save, after, error, .. }) = &mut self.modal else { return };
        let path = PathBuf::from(input.read(cx).value().trim());
        let problem = match (path.is_absolute(), *save, path.exists()) {
            (false, ..) => Some("Enter the whole path, from / on."),
            (_, false, false) => Some("There is no such file."),
            (_, true, true) => Some("This file already exists, choose another name."),
            _ => None,
        };
        if let Some(problem) = problem {
            *error = Some(problem.into());
            cx.notify();
            return;
        }
        let (save, after) = (*save, after.take());
        self.close_modal(window, cx);
        if save {
            self.save_to(Some(path), false, after, window, cx);
        } else {
            self.leave_table(After::Open(path), window, cx);
        }
    }

    fn path_view(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let Some(Modal::Path { input, save, error, .. }) = &self.modal else { return div() };
        let (title, label) = if *save { ("Save table", "Save") } else { ("Open table", "Open") };
        column()
            .key_context("Form")
            .w(px(560.))
            .child(Self::head(title, None))
            .child(
                column()
                    .p(px(14.))
                    .gap(px(8.))
                    .child(field("Path", text_input(input, "Path", true, window, cx)))
                    .child(match error {
                        Some(e) => div().text_color(rgb(ERROR)).child(e.clone()),
                        None => div()
                            .text_color(rgb(TEXT_2))
                            .child("The system file dialog is not available, so the path is typed here."),
                    }),
            )
            .child(
                dialog_foot().child(space()).child(Self::cancel_button(cx).build()).child(
                    Button::new("use-path", label)
                        .primary()
                        .keys("Enter")
                        .build(cx.listener(|this, _, window, cx| this.use_path(window, cx))),
                ),
            )
    }

    /// Asks about unsaved changes, if there are any.
    pub fn leave_table(&mut self, after: After, window: &mut Window, cx: &mut Context<Self>) {
        let typed = self.script_is_typed(cx);
        self.save_script_text(window, cx);
        if typed || self.table.as_ref().is_some_and(|t| t.modified) {
            self.ask_about_changes(after, window, cx);
        } else {
            self.go_on(after, window, cx);
        }
    }

    pub fn ask_about_changes(&mut self, after: After, window: &mut Window, cx: &mut Context<Self>) {
        let modal = Modal::Unsaved { focus: cx.focus_handle(), first: cx.focus_handle(), after };
        self.open_modal(modal, window, cx);
    }

    pub fn go_on(&mut self, after: After, window: &mut Window, cx: &mut Context<Self>) {
        match after {
            After::Open(path) => self.open_table(path, window, cx),
            After::New => self.run(Command::NewTable, window, cx, |this, _, window, cx| {
                this.subject = None;
                this.entries.reset();
                this.focus_scan(window, cx);
            }),
            After::Quit => {
                self.closing = true;
                self.quit(window, cx);
            }
        }
    }

    // Entries

    pub fn add_entry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal.is_none() {
            self.open_entry(None, String::new(), window, cx);
        }
    }

    pub fn add_group(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal.is_none() {
            let parent = self.current_group();
            self.open_name(None, parent, String::new(), window, cx);
        }
    }

    pub fn edit_entry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal.is_some() || !self.entries.focus.is_focused(window) {
            return;
        }
        let Some(entry) = self.current_entry() else { return };
        match entry.kind {
            EntryKind::Value(_) => self.open_entry(Some(entry.key), String::new(), window, cx),
            _ => self.open_name(Some(entry.key), None, entry.description, window, cx),
        }
    }

    fn open_name(
        &mut self,
        key: Option<Key>,
        parent: Option<Key>,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Name").default_value(name));
        let focus = cx.focus_handle();
        self.open_modal(Modal::Name { focus, key, parent, input: input.clone() }, window, cx);
        focus_all(&input, window, cx);
    }

    fn save_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Modal::Name { key, parent, input, .. }) = &self.modal else { return };
        let description = input.read(cx).value().trim().to_owned();
        let command = match *key {
            Some(key) => Command::RenameEntry { key, description },
            None => Command::AddGroup { parent: *parent, description },
        };
        self.close_modal(window, cx);
        self.run(command, window, cx, |this, reply, _, _| {
            if let Reply::Added(keys) = reply {
                this.reveal_entry(keys.first().copied());
            }
        });
    }

    /// A form for a new entry, or for an existing one.
    pub fn open_entry(&mut self, key: Option<Key>, address: String, window: &mut Window, cx: &mut Context<Self>) {
        let table = self.table.clone();
        let entry = key.and_then(|key| table.as_ref()?.entries.iter().find(|e| e.key == key).cloned());
        let parent = match &entry {
            Some(entry) => entry.parent.and_then(|p| table.as_ref().map(|t| t.entries[p].key)),
            None => self.current_group(),
        };
        let kind = entry.as_ref().and_then(|e| if let EntryKind::Value(kind) = e.kind { Some(kind) } else { None });
        let (type_name, length) = match kind {
            None => (form::kind(self.type_name).map_or("4 Bytes", |_| self.type_name), 16),
            Some(ValueKind::Number(kind)) => {
                (ENTRY_TYPES.into_iter().find(|n| *n == kind.to_string()).unwrap_or("4 Bytes"), 16)
            }
            Some(ValueKind::Text { len, wide: false }) => ("Text", len),
            Some(ValueKind::Text { len, wide: true }) => ("Text UTF-16", len),
            Some(ValueKind::Bytes(len)) => ("Array of bytes", len),
            Some(ValueKind::Bits { .. }) => (BITS, 1),
        };
        // The one applied first is written first, as pointer paths are read.
        let offsets = entry.as_ref().map(|e| e.offsets.iter().rev().cloned().collect::<Vec<_>>().join(" "));
        let address = entry.as_ref().map_or(address, |e| e.address.clone());
        let description = entry.map(|e| e.description).unwrap_or_default();
        let mut input = |placeholder: &'static str, value: String| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder).default_value(value))
        };
        let description = input("What the value is", description);
        let address = input("game.exe+1A2B or 1F4A86C2F20", address);
        let offsets = input("None, or for example 38 2B0 1A0", offsets.unwrap_or_default());
        let length = input("16", length.to_string());
        let changes = [&address, &offsets, &length].map(|input| {
            cx.subscribe_in(input, window, |this, _, event, window, cx| {
                if matches!(event, InputEvent::Change) {
                    this.entry_changed(window, cx);
                }
            })
        });
        let first = if key.is_none() && address.read(cx).value().is_empty() { &address } else { &description }.clone();
        self.open_modal(
            Modal::Entry(EntryForm {
                focus: cx.focus_handle(),
                key,
                parent,
                type_name,
                original: kind.filter(|k| matches!(k, ValueKind::Bits { .. })),
                description,
                address,
                offsets,
                length,
                preview: Ok("".into()),
                error: None,
                _changes: changes.into(),
            }),
            window,
            cx,
        );
        focus_all(&first, window, cx);
        self.entry_changed(window, cx);
    }

    fn entry_fields(form: &EntryForm, cx: &App) -> Result<Fields, SharedString> {
        let len = || {
            let text = form.length.read(cx).value();
            let length = text.trim().parse::<usize>().ok().filter(|l| (1..=MAX_LEN).contains(l));
            length.ok_or_else(|| SharedString::from(format!("The length must be from 1 to {MAX_LEN}.")))
        };
        let kind = match form.type_name {
            "Text" => ValueKind::Text { len: len()?, wide: false },
            "Text UTF-16" => ValueKind::Text { len: len()?, wide: true },
            "Array of bytes" => ValueKind::Bytes(len()?),
            BITS => form.original.ok_or("Choose a type.")?,
            name => ValueKind::Number(form::kind(name).ok_or("Choose a type.")?),
        };
        let offsets = form.offsets.read(cx).value();
        // Offsets may be written as +38 as well.
        let offsets = offsets.split([' ', ',']).map(|o| o.trim().trim_start_matches('+')).filter(|o| !o.is_empty());
        Ok(Fields {
            description: form.description.read(cx).value().trim().to_owned(),
            address: form.address.read(cx).value().trim().to_owned(),
            offsets: offsets.map(str::to_owned).rev().collect(),
            kind,
        })
    }

    /// Shows where the address leads while it is being typed.
    pub fn entry_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let attached = self.status.is_some();
        let Some(Modal::Entry(form)) = &mut self.modal else { return };
        form.error = None;
        let fields = match Self::entry_fields(form, cx) {
            Ok(fields) => fields,
            Err(e) => {
                form.preview = Err(e);
                cx.notify();
                return;
            }
        };
        if fields.address.is_empty() || !attached {
            form.preview = Ok("".into());
            cx.notify();
            return;
        }
        let (typed, parent) = (fields.clone(), form.parent);
        self.attempt(Command::Evaluate { fields, parent }, window, cx, move |this, reply, _, cx| {
            let Some(Modal::Entry(form)) = &mut this.modal else { return };
            if Self::entry_fields(form, cx).as_ref() != Ok(&typed) || form.parent != parent {
                return;
            }
            form.preview = match reply {
                Ok(Reply::Evaluated(addr, Some(value))) => Ok(format!("{addr:X} holds {value}").into()),
                Ok(Reply::Evaluated(addr, None)) => Err(format!("Nothing can be read at {addr:X} now.").into()),
                Err(e) => Err(sentence(&e.to_string()).into()),
                _ => Ok("".into()),
            };
        });
    }

    fn save_entry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Modal::Entry(form)) = &mut self.modal else { return };
        let (key, parent) = (form.key, form.parent);
        let mut fields = match Self::entry_fields(form, cx) {
            Ok(fields) => fields,
            Err(e) => {
                form.error = Some(e);
                cx.notify();
                return;
            }
        };
        if key.is_none() && fields.description.is_empty() {
            fields.description = crate::results::NO_DESCRIPTION.into();
        }
        let old_parent = key.and_then(|key| {
            let entries = &self.table.as_ref()?.entries;
            entries.iter().find(|e| e.key == key)?.parent.map(|p| entries[p].key)
        });
        let command = match key {
            Some(key) => Command::EditEntry { key, fields },
            None => Command::AddEntry { parent, fields },
        };
        self.attempt(command, window, cx, move |this, reply, window, cx| match reply {
            Ok(reply) => {
                this.close_modal(window, cx);
                if let Reply::Added(keys) = reply {
                    this.reveal_entry(keys.first().copied());
                    this.entries.focus.focus(window, cx);
                }
                if let Some(key) = key.filter(|_| parent != old_parent) {
                    this.run(Command::MoveEntry { key, parent }, window, cx, move |this, _, _, _| {
                        this.reveal_entry(Some(key));
                    });
                }
            }
            Err(e) => {
                if let Some(Modal::Entry(form)) = &mut this.modal {
                    form.error = Some(sentence(&e.to_string()).into());
                }
            }
        });
    }

    pub fn ask_value(&mut self, addr: u64, kind: ValueKind, now: String, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| InputState::new(window, cx).default_value(now));
        let modal = Modal::Value { focus: cx.focus_handle(), addr, kind, input: input.clone(), error: None };
        self.open_modal(modal, window, cx);
        focus_all(&input, window, cx);
    }

    fn save_value(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Modal::Value { addr, kind, input, .. }) = &self.modal else { return };
        let command = Command::WriteValue { addr: *addr, kind: *kind, text: input.read(cx).value().to_string() };
        self.attempt(command, window, cx, |this, reply, window, cx| match reply {
            Ok(_) => {
                this.close_modal(window, cx);
                this.say("The value is written. Ctrl Z reverts it.", cx);
            }
            Err(e) => {
                if let Some(Modal::Value { error, .. }) = &mut this.modal {
                    *error = Some(sentence(&e.to_string()).into());
                }
            }
        });
    }

    // Drawing

    pub fn modal_layer(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let modal = self.modal.as_ref()?;
        let focus = modal.focus().clone();
        let top = match modal {
            Modal::Palette(_) => 96.,
            Modal::Speed(_) | Modal::Agents(_) => 42.,
            // There may be a lot to read, and it is below the title bar.
            Modal::Change(_) | Modal::Guided(_) => 16.,
            _ => 120.,
        };
        let content = match modal {
            Modal::Picker(_) => self.picker_view(cx),
            Modal::Palette(_) => self.palette_view(cx),
            Modal::Entry(_) => self.entry_view(window, cx),
            Modal::Name { .. } => self.name_view(window, cx),
            Modal::Value { .. } => self.value_view(window, cx),
            Modal::Path { .. } => self.path_view(window, cx),
            Modal::Bytes(_) => self.bytes_view(window, cx),
            Modal::Speed(_) => self.speed_view(window, cx),
            Modal::Agents(_) => self.agents_view(window, cx),
            Modal::Change(_) => self.change_view(window, cx),
            Modal::Guided(_) => self.guided_view(cx),
            Modal::Consent(_) => self.consent_view(window, cx),
            Modal::Lua(_) => self.lua_consent_view(window, cx),
            Modal::AntiCheat { .. } => self.anti_cheat_view(cx),
            Modal::Access { .. } => self.access_view(cx),
            Modal::Unsaved { .. } => self.unsaved_view(cx),
            Modal::Overwrite { .. } => self.overwrite_view(cx),
            Modal::DropPaths { .. } => self.drop_paths_view(cx),
        };
        let dialog = div()
            .id("dialog")
            .role(Role::Dialog)
            .key_context("Dialog")
            .track_focus(&focus)
            .occlude()
            .max_w(relative(0.96))
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(LINE_STRONG))
            .rounded(px(8.))
            .overflow_hidden()
            .shadow(vec![BoxShadow {
                color: Hsla { a: 0.5, ..black() },
                offset: point(px(0.), px(12.)),
                blur_radius: px(32.),
                spread_radius: px(0.),
                inset: false,
            }])
            .child(content);
        let cheap =
            matches!(self.modal, Some(Modal::Picker(_) | Modal::Palette(_) | Modal::Speed(_) | Modal::Agents(_)));
        // The speed belongs to its button, and values in the window show what it does.
        let hangs = matches!(self.modal, Some(Modal::Speed(_) | Modal::Agents(_)));
        let layer = div()
            .id("scrim")
            .absolute()
            .inset_0()
            // The title bar stays free while an agent asks or searches, so that one click ends the access.
            .when(matches!(self.modal, Some(Modal::Change(_) | Modal::Guided(_))), |this| this.top(px(TITLE)))
            .occlude()
            .when(!hangs, |this| this.bg(scrim()))
            .flex()
            .flex_col()
            .map(|this| if hangs { this.items_end().pr(Self::speed_place(window)) } else { this.items_center() })
            .pt(px(top))
            .on_click(cx.listener(move |this, _, window, cx| {
                // A click beside a dialog must not throw away what was typed.
                if cheap {
                    this.close_modal(window, cx);
                }
            }))
            .child(dialog.on_click(|_, _, cx| cx.stop_propagation()));
        Some(deferred(layer).with_priority(10).into_any_element())
    }

    pub fn head(title: impl Into<SharedString>, note: Option<String>) -> Div {
        row()
            .flex_shrink_0()
            .h(px(46.))
            .px(px(14.))
            .gap(px(12.))
            .border_b_1()
            .border_color(rgb(LINE))
            .child(line(title).flex_shrink_0().font_weight(FontWeight::SEMIBOLD))
            .child(space())
            .children(note.map(|note| mono(note).text_color(rgb(TEXT_2))))
    }

    pub fn cancel_button(cx: &mut Context<Self>) -> Prepared {
        let click = cx.listener(|this, _: &ClickEvent, window, cx| this.close_modal(window, cx));
        Prepared(Button::new("cancel", "Cancel").keys("Esc"), Box::new(click))
    }

    fn entry_view(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let kind = self.select(MenuOf::EntryType, "Type", true, cx);
        let group = self.select(MenuOf::EntryGroup, "Group", true, cx);
        let Some(Modal::Entry(form)) = &self.modal else { return div() };
        let has_length = matches!(form.type_name, "Text" | "Text UTF-16" | "Array of bytes");
        let (color, text) = match (&form.error, &form.preview) {
            (Some(e), _) => (ERROR, e.clone()),
            (None, Err(e)) => (CHANGED, e.clone()),
            (None, Ok(text)) => (TEXT_2, text.clone()),
        };
        let new = form.key.is_none();
        let grow = |this: Div| this.flex_1().flex_basis(px(0.));
        column()
            .key_context("Form")
            .w(px(520.))
            .child(Self::head(if new { "Add address" } else { "Edit entry" }, None))
            .child(
                column()
                    .p(px(14.))
                    .gap(px(12.))
                    .child(field("Description", text_input(&form.description, "Description", false, window, cx)))
                    .child(field("Address", text_input(&form.address, "Address", true, window, cx)))
                    .child(field(
                        "Pointer offsets, the first one is applied first",
                        text_input(&form.offsets, "Offsets", true, window, cx),
                    ))
                    .child(
                        div()
                            .flex()
                            .gap(px(8.))
                            .child(grow(field("Type", kind)))
                            .when(has_length, |this| {
                                this.child(
                                    field("Length", text_input(&form.length, "Length", true, window, cx)).w(px(80.)),
                                )
                            })
                            .child(grow(field("Group", group))),
                    )
                    .child(div().min_h(px(18.)).text_color(rgb(color)).child(text)),
            )
            .child(
                dialog_foot().child(space()).child(Self::cancel_button(cx).build()).child(
                    Button::new("save-entry", if new { "Add" } else { "Save" })
                        .primary()
                        .keys("Enter")
                        .build(cx.listener(|this, _, window, cx| this.save_entry(window, cx))),
                ),
            )
    }

    fn name_view(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let Some(Modal::Name { key, input, .. }) = &self.modal else { return div() };
        let entry = key.and_then(|key| self.table.as_ref()?.entries.iter().find(|e| e.key == key));
        let note = entry.and_then(|e| self.table.as_ref()?.unsupported(e));
        column()
            .key_context("Form")
            .w(px(440.))
            .child(Self::head(if key.is_none() { "Add group" } else { "Rename" }, None))
            .child(
                column()
                    .p(px(14.))
                    .gap(px(12.))
                    .child(field("Description", text_input(input, "Description", false, window, cx)))
                    .children(note.map(|note| {
                        div().text_color(rgb(TEXT_2)).child(format!("{note}, so only the name can be changed."))
                    })),
            )
            .child(
                dialog_foot().child(space()).child(Self::cancel_button(cx).build()).child(
                    Button::new("save-name", if key.is_none() { "Add" } else { "Rename" })
                        .primary()
                        .keys("Enter")
                        .build(cx.listener(|this, _, window, cx| this.save_name(window, cx))),
                ),
            )
    }

    fn value_view(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let Some(Modal::Value { addr, kind, input, error, .. }) = &self.modal else { return div() };
        column()
            .key_context("Form")
            .w(px(400.))
            .child(Self::head("Edit value", Some(format!("{addr:X}"))))
            .child(
                column()
                    .p(px(14.))
                    .gap(px(8.))
                    .child(
                        column()
                            .gap(px(5.))
                            .child(div().text_size(px(12.)).text_color(rgb(TEXT_2)).child(kind.to_string()))
                            .child(text_input(input, "Value", true, window, cx)),
                    )
                    .children(error.clone().map(|e| div().text_color(rgb(ERROR)).child(e))),
            )
            .child(
                dialog_foot().child(space()).child(Self::cancel_button(cx).build()).child(
                    Button::new("save-value", "Write")
                        .primary()
                        .keys("Enter")
                        .build(cx.listener(|this, _, window, cx| this.save_value(window, cx))),
                ),
            )
    }

    fn anti_cheat_view(&mut self, cx: &mut Context<Self>) -> Div {
        let Some(Modal::AntiCheat { first, details, product, remember, .. }) = &self.modal else { return div() };
        column()
            .w(px(540.))
            .child(Self::head("This game uses anti-cheat", Some(details.file.clone())))
            .child(
                column()
                    .p(px(14.))
                    .gap(px(8.))
                    .child(
                        row()
                            .items_start()
                            .gap(px(8.))
                            .child(icon("triangle-alert").mt(px(2.)).text_color(rgb(CHANGED)))
                            .child(div().min_w_0().child(format!(
                                "{product} was found in {}. Your account may be banned, or the game may crash.",
                                details.title
                            ))),
                    )
                    .child(div().pl(px(22.)).text_color(rgb(TEXT_2)).child(
                        "Stopar is made for single-player games. It does not hide from anti-cheat or get around it.",
                    )),
            )
            .child(
                dialog_foot()
                    .child(checkbox(
                        "remember",
                        "Remember for this game",
                        *remember,
                        true,
                        true,
                        cx.listener(|this, _, _, cx| {
                            if let Some(Modal::AntiCheat { remember, .. }) = &mut this.modal {
                                *remember = !*remember;
                            }
                            cx.notify();
                        }),
                    ))
                    .child(space())
                    .child(Button::new("risk", "Attach anyway").build(cx.listener(|this, _, window, cx| {
                        let Some(Modal::AntiCheat { details, remember, .. }) = &this.modal else { return };
                        let (details, remember) = (details.clone(), *remember);
                        this.close_modal(window, cx);
                        if remember {
                            this.settings.anti_cheat_accepted.push(details.program.clone());
                            this.settings_changed(cx);
                        }
                        this.attach_now(details, window, cx);
                    })))
                    .child({
                        let Prepared(button, click) = Self::cancel_button(cx);
                        button.primary().focus(first).build(click)
                    }),
            )
    }

    fn access_view(&mut self, cx: &mut Context<Self>) -> Div {
        let Some(Modal::Access { first, details, .. }) = &self.modal else { return div() };
        let what = if details.runtime == Runtime::Native { "native programs" } else { "programs in plain Wine" };
        let why = format!("The system does not let programs read each other, which affects {what} such as this one.");
        let missing = self.password_missing.clone();
        let more = match &missing {
            None => {
                "The Stopar helper can open this one game after you enter your password. The window itself never runs \
                 as root."
                    .to_owned()
            }
            Some(reason) => format!(
                "The Stopar helper can open it after you enter your password, but it is not ready: {}. \
                 packaging/README.md describes how to install it.",
                reason.trim_start_matches("the helper is not installed for use with a password: ")
            ),
        };
        let body = column().p(px(14.)).gap(px(8.)).child(why).child(div().text_color(rgb(TEXT_2)).child(more));
        let Prepared(button, click) = Self::cancel_button(cx);
        let foot = dialog_foot().child(space());
        let foot = if missing.is_some() {
            foot.child(button.focus(first).build(click))
        } else {
            foot.child(button.build(click)).child(
                Button::new("password", "Enter password").primary().keys("Enter").focus(first).build(cx.listener(
                    |this, _, window, cx| {
                        let Some(Modal::Access { details, .. }) = &this.modal else { return };
                        let details = details.clone();
                        this.close_modal(window, cx);
                        this.attach_with_password(details, window, cx);
                    },
                )),
            )
        };
        let note = Some(details.file.clone());
        column().w(px(540.)).child(Self::head("Access is needed", note)).child(body).child(foot)
    }

    fn unsaved_view(&mut self, cx: &mut Context<Self>) -> Div {
        let Some(Modal::Unsaved { first, .. }) = &self.modal else { return div() };
        let first = first.clone();
        let name = self.table.as_ref().and_then(|t| t.path.as_deref()).map_or("The new table".into(), file_name);
        let after = |this: &Main| match &this.modal {
            Some(Modal::Unsaved { after, .. }) => Some(after.clone()),
            _ => None,
        };
        let text = format!("{name} has changes that are not saved. Without saving they are lost.");
        column().w(px(480.)).child(Self::head("Save changes?", None)).child(div().p(px(14.)).child(text)).child(
            dialog_foot()
                .child(Self::cancel_button(cx).build())
                .child(space())
                .child(Button::new("discard", "Do not save").build(cx.listener(move |this, _, window, cx| {
                    let Some(after) = after(this) else { return };
                    this.close_modal(window, cx);
                    this.go_on(after, window, cx);
                })))
                .child(Button::new("save-changes", "Save").primary().keys("Enter").focus(&first).build(cx.listener(
                    move |this, _, window, cx| {
                        let after = after(this);
                        this.close_modal(window, cx);
                        this.save_then(false, after, window, cx);
                    },
                ))),
        )
    }

    fn drop_paths_view(&mut self, cx: &mut Context<Self>) -> Div {
        let Some(Modal::DropPaths { first, .. }) = &self.modal else { return div() };
        let first = first.clone();
        let (name, restarts) =
            self.paths.info.as_ref().map(|p| (p.name.clone(), p.rounds.len() - 1)).unwrap_or_default();
        let restarts = if restarts == 1 { "a restart".to_owned() } else { format!("{restarts} restarts") };
        let text = format!("The paths to {name} were checked after {restarts} of the game. They would be deleted.");
        let Prepared(cancel, click) = Self::cancel_button(cx);
        column().w(px(480.)).child(Self::head("Delete these paths?", None)).child(div().p(px(14.)).child(text)).child(
            dialog_foot()
                .child(space())
                .child(Button::new("drop-paths", "Delete").build(cx.listener(|this, _, window, cx| {
                    let Some(Modal::DropPaths { then, .. }) = &this.modal else { return };
                    let then = then.clone();
                    this.close_modal(window, cx);
                    this.drop_paths(then, window, cx);
                })))
                .child(cancel.primary().focus(&first).build(click)),
        )
    }

    fn overwrite_view(&mut self, cx: &mut Context<Self>) -> Div {
        let Some(Modal::Overwrite { first, .. }) = &self.modal else { return div() };
        let first = first.clone();
        let after = |this: &Main| match &this.modal {
            Some(Modal::Overwrite { after, .. }) => after.clone(),
            _ => None,
        };
        let name = self.table.as_ref().and_then(|t| t.path.as_deref()).map(file_name).unwrap_or_default();
        column()
            .w(px(520.))
            .child(Self::head("The file has changed", Some(name)))
            .child(div().p(px(14.)).child(
                "Another program has changed the file since it was opened. Saving here would replace those changes.",
            ))
            .child(
                dialog_foot()
                    .child(Self::cancel_button(cx).build())
                    .child(space())
                    .child(Button::new("overwrite", "Replace the file").build(cx.listener(
                        move |this, _, window, cx| {
                            let after = after(this);
                            this.close_modal(window, cx);
                            this.save_to(None, true, after, window, cx);
                        },
                    )))
                    .child(Button::new("save-as", "Save as").primary().keys("Enter").focus(&first).build(cx.listener(
                        move |this, _, window, cx| {
                            let after = after(this);
                            this.close_modal(window, cx);
                            this.choose_new_path(after, window, cx);
                        },
                    ))),
            )
    }
}

/// A button with what it does, before it is drawn.
pub struct Prepared(Button, Click);
type Click = Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

impl Prepared {
    pub fn build(self) -> Stateful<Div> {
        self.0.build(self.1)
    }
}

pub fn text_input(state: &Entity<InputState>, label: &'static str, code: bool, window: &Window, cx: &App) -> Div {
    let focused = state.read(cx).focus_handle(cx).is_focused(window);
    let input = Input::new(state).appearance(false).aria_label(label).p_0();
    input_frame(focused).child(if code { input.font_family(MONO).text_size(px(12.)) } else { input.text_size(px(13.)) })
}

/// Focuses a field and selects its text, so that typing replaces it.
pub fn focus_all(input: &Entity<InputState>, window: &mut Window, cx: &mut App) {
    input.update(cx, |input, cx| input.focus(window, cx));
    let input = input.clone();
    // Actions only reach what has been drawn, and that happens after the next frame starts.
    window.on_next_frame(move |window, _| {
        window.on_next_frame(move |window, cx| {
            if input.read(cx).focus_handle(cx).is_focused(window) {
                window.dispatch_action(Box::new(gpui_kit::component::input::SelectAll), cx);
            }
        });
    });
}
