//! Detail of the selected address.

use crate::{
    theme::*,
    widgets::*,
    window::{Main, Subject},
};
use gpui_kit::{prelude::*, *};
use stopar_app::{Entry, EntryKind, Live, ValueKind, Watching, core::Kind};

fn section() -> Div {
    column().flex_shrink_0().p(px(12.)).border_b_1().border_color(rgb(LINE))
}

fn label(text: &'static str) -> Div {
    div().mb(px(8.)).text_size(px(12.)).text_color(rgb(TEXT_2)).child(text)
}

impl Main {
    fn subject_entry(&self) -> Option<&Entry> {
        let Some(Subject::Entry(key)) = self.subject else { return None };
        self.table.as_ref()?.entries.iter().find(|e| e.key == key)
    }

    pub fn detail_panel(&mut self, cx: &mut Context<Self>) -> Div {
        let entry = self.subject_entry().cloned();
        let address = self.subject_address();
        let title = match (&entry, address) {
            (Some(entry), _) if !entry.description.is_empty() => entry.description.clone(),
            (Some(_), _) => "Entry".into(),
            (None, Some(_)) => "Address".into(),
            _ => "Detail".into(),
        };
        let head = panel_head(title)
            .child(space())
            .children(address.map(|(addr, _)| mono(format!("{addr:X}")).flex_shrink_0().text_color(rgb(TEXT_2))));
        if self.subject.is_none() || entry.is_none() && address.is_none() {
            return panel()
                .child(head)
                .child(div().p(px(12.)).text_color(rgb(TEXT_2)).child("Select a result or an entry of the table."));
        }
        let detail = self.detail.as_ref().filter(|d| Some(d.addr) == address.map(|(a, _)| a));
        let values = detail.map(|d| {
            section().gap(px(6.)).children(d.values.iter().map(|(name, value)| {
                row()
                    .gap(px(12.))
                    .child(div().flex_shrink_0().text_color(rgb(TEXT_2)).child(name.clone()))
                    .child(mono(value.clone()).flex_1().text_right())
            }))
        });
        let reason = entry.as_ref().and_then(|e| self.table.as_ref()?.unsupported(e));
        let problem = entry.as_ref().and_then(|e| match &self.values.get(&e.key)?.live {
            Live::Problem(text) => Some(text.clone()),
            _ => None,
        });
        let message = reason
            .clone()
            .map(|r| (CHANGED, format!("{r}. The entry stays in the file as it is.")))
            .or(problem.map(|p| (ERROR, crate::window::sentence(&p))))
            .or((detail.is_none() && address.is_some() && self.status.is_some())
                .then(|| (ERROR, "Nothing can be read at this address.".to_owned())));
        let message = message.map(|(color, text)| section().text_color(rgb(color)).child(text));
        let path = entry.as_ref().filter(|e| matches!(e.kind, EntryKind::Value(_))).map(|e| {
            let offsets: Vec<String> =
                e.offsets.iter().rev().map(|o| format!("+{}", o.trim_start_matches('+'))).collect();
            section()
                .child(label(if offsets.is_empty() { "Address" } else { "Pointer path" }))
                .child(mono(e.address.replace('"', "")))
                .when(!offsets.is_empty(), |this| {
                    this.child(mono(offsets.join(" ").replace("+-", "-")).text_color(rgb(TEXT_2)))
                })
        });
        let place = detail.map(|d| {
            let fixed = d.place.module.is_some();
            let pointer = entry.as_ref().is_some_and(|e| !e.offsets.is_empty());
            section()
                .child(label("Region"))
                .child(line(if d.place.region.is_empty() { "unknown".into() } else { d.place.region.clone() }))
                .child(
                    div()
                        .pt(px(4.))
                        .text_size(px(12.))
                        .text_color(rgb(if fixed || pointer { OK } else { TEXT_3 }))
                        .child(if pointer {
                            "Found through pointers, also after a restart."
                        } else if fixed {
                            "In a module, the address stays valid after a restart."
                        } else {
                            "Not in a module, the address changes after a restart."
                        }),
                )
        });
        let nearby = detail.map(|d| {
            let kind = address.map(|(_, kind)| kind);
            let title = match kind {
                Some(ValueKind::Number(Kind::Float)) => "Nearby floats",
                Some(ValueKind::Number(Kind::Double)) => "Nearby doubles",
                _ => "Nearby values",
            };
            section().child(label(title)).children(d.nearby.iter().map(|(distance, value, name)| {
                let sign = if *distance < 0 { '-' } else { '+' };
                row()
                    .h(px(22.))
                    .gap(px(8.))
                    .when(*distance == 0, |this| this.text_color(rgb(ACCENT)))
                    .child(
                        mono(format!("{sign}{:X}", distance.unsigned_abs()))
                            .w(px(36.))
                            .flex_shrink_0()
                            .text_color(rgb(TEXT_3)),
                    )
                    .child({
                        let value = value.clone().unwrap_or("??".into());
                        // Hardly ever a real float.
                        let noise = value.contains('e');
                        mono(value).w(px(100.)).flex_shrink_0().when(noise, |v| v.text_color(rgb(TEXT_3)))
                    })
                    .child(line(name.clone().unwrap_or_default()).flex_1().text_color(rgb(TEXT_2)))
            }))
        });
        let tab = self.tab();
        let action = |id: &'static str, text: &'static str, keys: &'static str| {
            row()
                .id(id)
                .role(Role::Button)
                .aria_label(text)
                .h(px(26.))
                .px(px(12.))
                .hover(|s| s.bg(rgb(HOVER)))
                .when(tab, |this| this.tab_index(0).focus_visible(|s| s.bg(rgb(SELECTED))))
                .child(text)
                .child(space())
                .child(kbd(keys))
        };
        let is_script = entry.as_ref().is_some_and(|e| matches!(e.kind, EntryKind::Script { .. }));
        let is_value = entry.as_ref().is_some_and(|e| matches!(e.kind, EntryKind::Value(_)));
        let frozen = entry.as_ref().and_then(|e| self.values.get(&e.key)).is_some_and(|v| v.frozen);
        // An address in a module needs no pointers.
        let running = self.status.as_ref().is_some_and(|s| s.running);
        let moves = detail.is_some_and(|d| d.place.module.is_none()) && running;
        let actions = column()
            .py(px(4.))
            .when(is_value, |this| {
                this.child(action("detail-freeze", if frozen { "Release" } else { "Freeze" }, "Space").on_click(
                    cx.listener(|this, _, window, cx| {
                        if let Some(entry) = this.subject_entry().cloned() {
                            this.freeze(&entry, window, cx);
                        }
                    }),
                ))
            })
            .when(is_script, |this| {
                this.when(reason.is_none(), |this| {
                    let text = if frozen { "Disable" } else { "Enable" };
                    this.child(action("detail-toggle", text, "Space").on_click(cx.listener(|this, _, window, cx| {
                        if let Some(entry) = this.subject_entry().cloned() {
                            this.freeze(&entry, window, cx);
                        }
                    })))
                })
                .child(action("detail-script", "Show script", "Enter").on_click(cx.listener(
                    |this, _, window, cx| {
                        if let Some(entry) = this.subject_entry().cloned() {
                            this.open_script(entry.key, window, cx);
                        }
                    },
                )))
            })
            .when(detail.is_some(), |this| {
                this.child(action("detail-value", "Edit value", "F2").on_click(cx.listener(|this, _, window, cx| {
                    this.focus_subject(window, cx);
                    this.edit_value(window, cx);
                })))
            })
            .map(|this| match entry {
                Some(_) => this.child(
                    action("detail-entry", if is_script { "Rename" } else { "Edit entry" }, "Shift F2").on_click(
                        cx.listener(|this, _, window, cx| {
                            this.focus_subject(window, cx);
                            this.edit_entry(window, cx);
                        }),
                    ),
                ),
                None => this.child(action("detail-add", "Add to table", "Enter").on_click(cx.listener(
                    |this, _, window, cx| {
                        if let Some(address) = this.subject_address() {
                            this.add_addresses(vec![address], window, cx);
                        }
                    },
                ))),
            })
            .when(moves, |this| {
                this.child(
                    action("detail-paths", "Find pointer paths", "Ctrl B")
                        .on_click(cx.listener(|this, _, window, cx| this.find_paths(window, cx))),
                )
            })
            .when(running && detail.is_some(), |this| {
                this.child(
                    action("detail-writes", "Find what writes", "F6")
                        .on_click(cx.listener(|this, _, window, cx| this.find_access(Watching::Write, window, cx))),
                )
                .child(
                    action("detail-accesses", "Find what accesses", "F5")
                        .on_click(cx.listener(|this, _, window, cx| this.find_access(Watching::ReadWrite, window, cx))),
                )
                .child(
                    action("detail-memory", "Show in memory", "Ctrl M")
                        .on_click(cx.listener(|this, _, window, cx| this.show_subject(window, cx))),
                )
            })
            .when(address.is_some(), |this| {
                this.child(
                    action("detail-copy", "Copy address", "Ctrl C")
                        .on_click(cx.listener(|this, _, _, cx| this.copy_address(cx))),
                )
            });
        panel().child(head).child(
            column()
                .id("detail")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .children(message)
                .children(values)
                .children(path)
                .children(place)
                .children(nearby)
                .child(actions),
        )
    }

    /// Shortcuts work on the list the detail belongs to.
    fn focus_subject(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let list = if matches!(self.subject, Some(Subject::Entry(_))) { &self.entries } else { &self.results };
        list.focus.focus(window, cx);
    }
}
