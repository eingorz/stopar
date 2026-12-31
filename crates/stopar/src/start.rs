//! The first screen: open a table, or find a value.

use crate::{dialogs::After, results::Which, scan::local, theme::*, title::runtime, widgets::*, window::Main};
use gpui_kit::{prelude::*, *};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use stopar_app::{Access, Details, Runtime};

/// Rows of one list without scrolling.
const ROWS: f32 = 4.;
const HEIGHT: f32 = 52.;

pub fn access(details: &Details) -> (&'static str, u32) {
    match (details.access, details.anti_cheat) {
        (Access::OtherUser, _) => ("Another user", TEXT_3),
        (_, Some(_)) => ("Anti-cheat, ban risk", CHANGED),
        (Access::Direct, None) => ("Ready", OK),
        (Access::Denied, None) => ("Needs access", CHANGED),
    }
}

impl Main {
    pub fn game_list(&self) -> Vec<&Details> {
        self.processes.iter().flatten().filter(|d| d.is_game).collect()
    }

    pub fn processes_changed(&mut self, cx: &mut Context<Self>) {
        let count = self.game_list().len();
        self.games.set_count(count);
        self.picker_changed(cx);
    }

    pub fn attach_to_game(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        match self.game_list().get(index).map(|d| (*d).clone()) {
            Some(details) => self.attach(details, window, cx),
            None => self.open_picker(window, cx),
        }
    }

    pub fn open_recent(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        match self.settings.recent.get(index).map(|r| r.path.clone()) {
            Some(path) => self.leave_table(After::Open(path), window, cx),
            None => self.choose_table(window, cx),
        }
    }

    fn start_row(&self, which: Which, index: usize, focused: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        let (list, id) = if which == Which::Games { (&self.games, "game") } else { (&self.recent, "recent-table") };
        table_row((id, index), index == list.cursor, index == list.cursor, focused).h(px(HEIGHT)).on_click(cx.listener(
            move |this, event: &ClickEvent, window, cx| {
                if let Some(list) = this.list_of(which) {
                    list.focus.focus(window, cx);
                    list.select(index, false);
                }
                // The left list opens tables like a menu, the right one has a button.
                if which == Which::Recent {
                    this.open_recent(index, window, cx);
                } else if event.click_count() == 2 {
                    this.attach_to_game(index, window, cx);
                }
                cx.notify();
            },
        ))
    }

    pub fn start_screen(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let tab = self.tab();
        let footer = || row().flex_shrink_0().h(px(44.)).px(px(12.)).gap(px(8.)).border_t_1().border_color(rgb(LINE));
        let empty =
            |text: &'static str| div().flex_1().p(px(12.)).text_color(rgb(TEXT_2)).child(text).into_any_element();

        let focused = self.recent.focus.is_focused(window);
        let rows: Vec<AnyElement> = self
            .recent
            .visible()
            .filter_map(|i| {
                let recent = self.settings.recent.get(i)?;
                let entries =
                    if recent.entries == 1 { "1 entry".into() } else { format!("{} entries", recent.entries) };
                let row = self
                    .start_row(Which::Recent, i, focused, cx)
                    .child(
                        column()
                            .flex_1()
                            .min_w_0()
                            .child(mono(crate::table::file_name(&recent.path)))
                            .child(line(entries).text_color(rgb(TEXT_3))),
                    )
                    .child(div().flex_shrink_0().text_color(rgb(TEXT_2)).child(date(recent.opened)));
                Some(row.into_any_element())
            })
            .collect();
        let tables = if self.settings.recent.is_empty() {
            empty("Tables you open will be listed here.")
        } else {
            self.list_body(Which::Recent, rows, cx)
        };
        let left = panel()
            .flex_1()
            .flex_basis(px(0.))
            .child(panel_head("I have a cheat table"))
            .child(div().flex().h(px(ROWS * HEIGHT)).child(tables))
            .child(
                footer().child(line("Or drop a .CT file here.").flex_1().text_color(rgb(TEXT_2))).child(
                    Button::new("open", "Open table")
                        .icon("folder")
                        .keys("Ctrl O")
                        .tab(tab)
                        .build(cx.listener(|this, _, window, cx| this.choose_table(window, cx))),
                ),
            );

        let focused = self.games.focus.is_focused(window);
        let games: Vec<Details> = self.game_list().into_iter().cloned().collect();
        let rows = self
            .games
            .visible()
            .filter_map(|i| {
                let d = games.get(i)?;
                let (state, color) = access(d);
                let row = self
                    .start_row(Which::Games, i, focused, cx)
                    .child(
                        column()
                            .flex_1()
                            .min_w_0()
                            .child(line(d.title.clone()).font_weight(FontWeight::MEDIUM))
                            .child(mono(d.file.clone()).text_color(rgb(TEXT_3))),
                    )
                    .child(line(runtime(d.runtime, d.bits)).w(px(104.)).flex_shrink_0().text_color(rgb(TEXT_2)))
                    .child(line(state).w(px(124.)).flex_shrink_0().text_color(rgb(color)));
                Some(row.into_any_element())
            })
            .collect();
        let list = match &self.processes {
            None => empty("Looking for games"),
            Some(_) if games.is_empty() => empty("No running game was found. Start one, or choose from all processes."),
            Some(_) => self.list_body(Which::Games, rows, cx),
        };
        let right = panel()
            .flex_1()
            .flex_grow(1.25)
            .flex_basis(px(0.))
            .child(
                panel_head("I want to find a value")
                    .child(space())
                    .child(div().text_color(rgb(TEXT_3)).child("launchers hidden")),
            )
            .child(div().flex().h(px(ROWS * HEIGHT)).child(list))
            .child(
                footer()
                    .child(
                        Button::new("all-processes", "All processes")
                            .ghost()
                            .keys("Ctrl P")
                            .tab(tab)
                            .build(cx.listener(|this, _, window, cx| this.open_picker(window, cx))),
                    )
                    .child(space())
                    .child(
                        Button::new("attach", "Start scanning")
                            .primary()
                            .keys("Enter")
                            .enabled(!games.is_empty())
                            .tab(tab)
                            .build(
                                cx.listener(|this, _, window, cx| this.attach_to_game(this.games.cursor, window, cx)),
                            ),
                    ),
            );
        let denied = games.iter().any(|d| d.access == Access::Denied);
        let native = games.iter().any(|d| d.access == Access::Denied && d.runtime == Runtime::Native);
        let hint = denied.then(|| {
            let text = match (&self.password_missing, native) {
                (Some(_), _) => {
                    "Native and plain Wine games need the Stopar helper, which is not installed. \
                     How to install it is in packaging/README.md."
                }
                _ => {
                    "Native and plain Wine games need your password, because the system keeps programs from reading \
                     each other."
                }
            };
            panel().child(
                row()
                    .min_h(px(44.))
                    .px(px(12.))
                    .py(px(6.))
                    .gap(px(8.))
                    .child(icon("triangle-alert").text_color(rgb(CHANGED)))
                    .child(div().min_w_0().child(text)),
            )
        });
        column().flex_1().min_h_0().items_center().justify_center().p(px(6.)).child(
            column()
                .w_full()
                .max_w(px(1048.))
                .gap(px(6.))
                .child(div().flex().gap(px(6.)).child(left).child(right))
                .children(hint),
        )
    }
}

fn date(seconds: u64) -> String {
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let (then, now) = (local(UNIX_EPOCH + Duration::from_secs(seconds)), local(SystemTime::now()));
    match () {
        _ if (then.tm_year, then.tm_yday) == (now.tm_year, now.tm_yday) => {
            format!("Today {:02}:{:02}", then.tm_hour, then.tm_min)
        }
        _ if then.tm_year == now.tm_year => format!("{} {}", then.tm_mday, MONTHS[then.tm_mon as usize % 12]),
        _ => format!("{} {} {}", then.tm_mday, MONTHS[then.tm_mon as usize % 12], then.tm_year + 1900),
    }
}
