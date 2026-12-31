//! Choosing a process and getting access to it.

use crate::{
    dialogs::Modal, list::ListView, results::Which, start::access, theme::*, title::runtime, widgets::*, window::Main,
};
use gpui_kit::{
    component::input::{Input, InputEvent, InputState},
    prelude::*,
    *,
};
use stopar_app::{Access, Command, Details, Error, Runtime};

const ROW_HEIGHT: f32 = 32.;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Show {
    Games,
    Windows,
    All,
}

const TABS: [(Show, &str); 3] = [(Show::Games, "Games"), (Show::Windows, "Windows"), (Show::All, "All")];

pub struct Picker {
    pub search: Entity<InputState>,
    pub list: ListView,
    pub focus: FocusHandle,
    show: Show,
    /// PID under the cursor, so that a refresh does not move it to another process.
    chosen: Option<i32>,
    _changes: Subscription,
}

impl Main {
    pub fn open_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal.is_some() {
            return;
        }
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search by game, file or PID"));
        let changes = cx.subscribe(&search, |this, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                if let Some(Modal::Picker(picker)) = &mut this.modal {
                    picker.list.reset();
                    picker.chosen = None;
                }
                this.picker_changed(cx);
                cx.notify();
            }
        });
        let show = if self.game_list().is_empty() && self.processes.is_some() { Show::All } else { Show::Games };
        let picker = Picker {
            list: ListView::new(ROW_HEIGHT, cx),
            focus: cx.focus_handle(),
            show,
            chosen: None,
            _changes: changes,
            search: search.clone(),
        };
        self.open_modal(Modal::Picker(picker), window, cx);
        search.update(cx, |input, cx| input.focus(window, cx));
        self.picker_changed(cx);
        self.ask_processes_now();
    }

    fn picked(&self, picker: &Picker, cx: &App) -> Vec<&Details> {
        let text = picker.search.read(cx).value().trim().to_lowercase();
        let matches = |d: &Details| {
            let shown = match picker.show {
                Show::Games => d.is_game,
                Show::Windows => d.runtime != Runtime::Native,
                Show::All => true,
            };
            shown
                && (text.is_empty()
                    || d.title.to_lowercase().contains(&text)
                    || d.file.to_lowercase().contains(&text)
                    || d.pid.to_string().starts_with(&text))
        };
        self.processes.iter().flatten().filter(|d| matches(d)).collect()
    }

    /// The list of processes or the filter is new.
    pub fn picker_changed(&mut self, cx: &mut Context<Self>) {
        let Some(Modal::Picker(picker)) = &self.modal else { return };
        let picked = self.picked(picker, cx);
        let count = picked.len();
        let at = picker.chosen.and_then(|pid| picked.iter().position(|d| d.pid == pid));
        let Some(Modal::Picker(picker)) = &mut self.modal else { return };
        picker.list.set_count(count);
        if let Some(at) = at.filter(|at| *at != picker.list.cursor) {
            picker.list.select(at, false);
        }
    }

    pub fn picker_moved(&mut self, cx: &mut Context<Self>) {
        let Some(Modal::Picker(picker)) = &self.modal else { return };
        let pid = self.picked(picker, cx).get(picker.list.cursor).map(|d| d.pid);
        if let Some(Modal::Picker(picker)) = &mut self.modal {
            picker.chosen = pid;
        }
    }

    pub fn pick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Modal::Picker(picker)) = &self.modal else { return };
        let Some(details) = self.picked(picker, cx).get(picker.list.cursor).map(|d| (*d).clone()) else { return };
        self.close_modal(window, cx);
        self.attach(details, window, cx);
    }

    /// Asks about an anti-cheat first, unless the user has already decided for this program.
    pub fn attach(&mut self, details: Details, window: &mut Window, cx: &mut Context<Self>) {
        match details.anti_cheat {
            Some(product) if !self.settings.anti_cheat_accepted.contains(&details.program) => {
                let modal = Modal::anti_cheat(details, product, cx);
                self.open_modal(modal, window, cx);
            }
            _ => self.attach_now(details, window, cx),
        }
    }

    pub fn attach_now(&mut self, details: Details, window: &mut Window, cx: &mut Context<Self>) {
        if details.access == Access::OtherUser {
            self.warn("This process belongs to another user. Stopar only opens programs of yours.", cx);
            return;
        }
        self.attempt(Command::Attach { pid: details.pid }, window, cx, move |this, reply, window, cx| match reply {
            Ok(_) => this.attached(&details, window, cx),
            Err(Error::NeedsHelper) => {
                let modal = Modal::access(details, cx);
                this.open_modal(modal, window, cx);
            }
            Err(e) => this.fail(&e, cx),
        });
    }

    /// Lasts until the user enters the password; the window works meanwhile.
    pub fn attach_with_password(&mut self, details: Details, window: &mut Window, cx: &mut Context<Self>) {
        self.say("Waiting for the password.", cx);
        let command = Command::AttachWithHelper { pid: details.pid, privileged: true };
        self.attempt(command, window, cx, move |this, reply, window, cx| match reply {
            Ok(_) => this.attached(&details, window, cx),
            Err(Error::Helper(_)) => this.warn("The helper did not start. The password was not entered.", cx),
            Err(e) => this.fail(&e, cx),
        });
    }

    fn attached(&mut self, details: &Details, window: &mut Window, cx: &mut Context<Self>) {
        self.notice = None;
        self.results.reset();
        self.static_only = false;
        self.how = crate::form::How::Exact;
        self.filter.update(cx, |input, cx| input.set_value("", window, cx));
        self.say(format!("{} is open and keeps running.", details.title), cx);
        self.paths.attached();
        self.memory.attached();
        // The start screen goes away once the state is read.
        self.focus_after = true;
    }

    pub fn picker_view(&mut self, cx: &mut Context<Self>) -> Div {
        let Some(Modal::Picker(picker)) = &self.modal else { return div() };
        let picked: Vec<Details> = self.picked(picker, cx).into_iter().cloned().collect();
        let all = self.processes.as_ref().map_or(0, Vec::len);
        let show = picker.show;
        let search = picker.search.clone();
        let cursor = picker.list.cursor;
        let tabs = TABS.map(|(tab, label)| {
            let on = show == tab;
            div()
                .id(label)
                .role(Role::Tab)
                .aria_label(label)
                .flex()
                .flex_1()
                .items_center()
                .justify_center()
                .h(px(24.))
                .rounded(px(3.))
                .text_size(px(12.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(if on { TEXT } else { TEXT_2 }))
                .when(on, |this| this.bg(rgb(RAISED)))
                .hover(|s| s.text_color(rgb(TEXT)))
                .tab_index(0)
                .focus_visible(|s| s.shadow(ring()))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(Modal::Picker(picker)) = &mut this.modal {
                        picker.show = tab;
                        picker.list.reset();
                        picker.chosen = None;
                    }
                    this.picker_changed(cx);
                    cx.notify();
                }))
                .child(label)
        });
        let columns = [("Runtime", 104., false), ("PID", 60., true), ("Memory", 62., true), ("Access", 150., false)];
        let head =
            table_head().child(div().flex_1().child("Process")).children(columns.map(|(label, width, right)| {
                div().w(px(width)).flex_shrink_0().when(right, |this| this.text_right()).child(label)
            }));
        let rows = picker
            .list
            .visible()
            .filter_map(|i| {
                let d = picked.get(i)?;
                let (state, color) = access(d);
                let row = table_row(("process", i), i == cursor, i == cursor, true)
                    .h(px(ROW_HEIGHT))
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        if let Some(Modal::Picker(picker)) = &mut this.modal {
                            picker.list.select(i, false);
                        }
                        this.picker_moved(cx);
                        if event.click_count() == 2 {
                            this.pick(window, cx);
                        }
                        cx.notify();
                    }))
                    .child(
                        row()
                            .flex_1()
                            .min_w_0()
                            .gap(px(6.))
                            .child(line(d.title.clone()).font_weight(FontWeight::MEDIUM))
                            .when(d.title != d.file, |this| {
                                this.child(mono(d.file.clone()).flex_1().text_color(rgb(TEXT_3)))
                            }),
                    )
                    .child(line(runtime(d.runtime, d.bits)).w(px(104.)).flex_shrink_0().text_color(rgb(TEXT_2)))
                    .child(mono(d.pid.to_string()).w(px(60.)).flex_shrink_0().text_right().text_color(rgb(TEXT_2)))
                    .child(mono(megabytes(d.memory)).w(px(62.)).flex_shrink_0().text_right().text_color(rgb(TEXT_2)))
                    .child(line(state).w(px(150.)).flex_shrink_0().text_color(rgb(color)));
                Some(row.into_any_element())
            })
            .collect();
        let body = if picked.is_empty() {
            let text = match (&self.processes, show) {
                (None, _) => "Reading processes",
                (_, Show::Games) => "No game found. Windows and All show more processes.",
                _ => "No process matches.",
            };
            div().flex_1().p(px(12.)).text_color(rgb(TEXT_2)).child(text).into_any_element()
        } else {
            self.list_body(Which::Modal, rows, cx)
        };
        column()
            .key_context("Search")
            .w(px(760.))
            .h(px(372.))
            .child(search_row(&search))
            .child(
                row()
                    .flex_shrink_0()
                    .px(px(12.))
                    .py(px(8.))
                    .border_b_1()
                    .border_color(rgb(LINE))
                    .child(
                        row()
                            .w(px(250.))
                            .p(px(2.))
                            .gap(px(2.))
                            .border_1()
                            .border_color(rgb(LINE))
                            .rounded(px(5.))
                            .bg(rgb(BACKGROUND))
                            .children(tabs),
                    )
                    .child(space())
                    .child(div().text_color(rgb(TEXT_3)).child(format!("{} of {all} processes", picked.len()))),
            )
            .child(head)
            .child(div().flex().flex_1().min_h_0().child(body))
            .child(
                dialog_foot()
                    .child(line("Opening attaches without pausing the game.").flex_1().text_color(rgb(TEXT_2)))
                    .child(
                        Button::new("cancel", "Cancel")
                            .keys("Esc")
                            .build(cx.listener(|this, _, window, cx| this.close_modal(window, cx))),
                    )
                    .child(
                        Button::new("pick", "Open")
                            .primary()
                            .keys("Enter")
                            .enabled(!picked.is_empty())
                            .build(cx.listener(|this, _, window, cx| this.pick(window, cx))),
                    ),
            )
    }
}

pub fn search_row(search: &Entity<InputState>) -> Div {
    row()
        .flex_shrink_0()
        .h(px(46.))
        .px(px(12.))
        .gap(px(8.))
        .border_b_1()
        .border_color(rgb(LINE))
        .child(icon("search").text_color(rgb(TEXT_3)))
        .child(Input::new(search).appearance(false).aria_label("Search").text_size(px(13.)).p_0())
}

pub fn dialog_foot() -> Div {
    row().flex_shrink_0().px(px(12.)).py(px(8.)).gap(px(8.)).border_t_1().border_color(rgb(LINE))
}
