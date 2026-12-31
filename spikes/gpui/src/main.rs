//! GPUI spike: a virtualized table with 100,000 rows, a text filter and shortcuts.
//! It tries out the stack and is not a base for the app. The data is synthetic.

extern crate gpui_kit as gpui;

use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

use gpui_kit::component::{
    ActiveTheme as _, Sizable as _, Size, Theme, ThemeMode, TitleBar, h_flex,
    input::{Input, InputEvent, InputState},
    table::{Column, DataTable, TableDelegate, TableState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

const ROWS: usize = 100_000;
const BENCH_WARMUP: usize = 10;

actions!(spike, [FocusFilter, ToggleFreeze, ClearFilter, Quit]);

struct Row {
    address: u64,
    value: i32,
    previous: i32,
    frozen: bool,
}

struct Results {
    rows: Vec<Row>,
    /// Indexes into `rows` that pass the filter.
    visible: Vec<u32>,
    filter: String,
    columns: [Column; 4],
}

impl Results {
    fn new() -> Self {
        let rows = (0..ROWS as u64)
            .map(|i| {
                // Knuth's multiplicative hash, only so that the data does not look regular.
                let noise = i.wrapping_mul(2_654_435_761) >> 7;
                Row {
                    address: 0x7f3a_1c00_0000 + i * 0x140 + (noise & 0x3c),
                    value: (noise % 500) as i32,
                    previous: (noise % 500) as i32,
                    frozen: false,
                }
            })
            .collect();
        let mut this = Self {
            rows,
            visible: Vec::new(),
            filter: String::new(),
            columns: [
                Column::new("address", "Address").width(px(190.)),
                Column::new("value", "Value").width(px(120.)).text_right(),
                Column::new("previous", "Previous")
                    .width(px(120.))
                    .text_right(),
                Column::new("state", "State").width(px(120.)),
            ],
        };
        this.apply_filter();
        this
    }

    fn apply_filter(&mut self) {
        let needle = self.filter.trim().to_ascii_lowercase();
        self.visible = (0..self.rows.len() as u32)
            .filter(|&ix| {
                let row = &self.rows[ix as usize];
                needle.is_empty()
                    || format!("{:x}", row.address).contains(&needle)
                    || row.value.to_string() == needle
            })
            .collect();
    }

    /// Simulates live values: each tick changes about 1 % of the rows that are not frozen.
    fn tick(&mut self, n: u64) {
        for (ix, row) in self.rows.iter_mut().enumerate() {
            row.previous = row.value;
            if !row.frozen && (ix as u64 * 31 + n * 17) % 97 == 0 {
                row.value = (row.value + 1 + (n % 5) as i32) % 500;
            }
        }
    }
}

impl TableDelegate for Results {
    fn columns_count(&self, _: &App) -> usize {
        self.columns.len()
    }

    fn rows_count(&self, _: &App) -> usize {
        self.visible.len()
    }

    fn column(&self, ix: usize, _: &App) -> Column {
        self.columns[ix].clone()
    }

    fn fill_column(&self, ix: usize, _: &App) -> bool {
        ix == 3
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let row = &self.rows[self.visible[row_ix] as usize];
        let changed = row.value != row.previous;
        let theme = cx.theme();
        let cell = div()
            .font_family(theme.mono_font_family.clone())
            .text_size(px(12.));
        match col_ix {
            0 => cell.child(format!("{:012X}", row.address)),
            1 => cell
                .when(changed, |cell| cell.text_color(theme.warning))
                .child(row.value.to_string()),
            2 => cell
                .text_color(theme.muted_foreground)
                .child(row.previous.to_string()),
            _ => cell
                .text_color(theme.primary)
                .child(if row.frozen { "frozen" } else { "" }),
        }
    }

    fn cell_label(&self, row_ix: usize, col_ix: usize, _: &App) -> Option<SharedString> {
        let row = &self.rows[self.visible[row_ix] as usize];
        Some(match col_ix {
            0 => format!("{:012X}", row.address).into(),
            1 => row.value.to_string().into(),
            2 => row.previous.to_string().into(),
            _ => if row.frozen { "frozen" } else { "" }.into(),
        })
    }
}

struct Spike {
    table: Entity<TableState<Results>>,
    filter: Entity<InputState>,
    gpu: SharedString,
    _subscriptions: Vec<Subscription>,
}

impl Spike {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let table = cx.new(|cx| TableState::new(Results::new(), window, cx).col_movable(false));
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Address or exact value"));
        let subscription = cx.subscribe(&filter, |this, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                let text = input.read(cx).value().to_string();
                this.table.update(cx, |table, cx| {
                    table.delegate_mut().filter = text;
                    table.delegate_mut().apply_filter();
                    table.refresh(cx);
                });
                cx.notify();
            }
        });
        let gpu = window.gpu_specs().map_or("unknown GPU".into(), |g| {
            format!("{} ({})", g.device_name, g.driver_info)
        });
        eprintln!("compositor: {}, GPU: {gpu}", cx.compositor_name());
        window.set_window_title("Stopar GPUI spike");

        cx.spawn(async move |this, cx| {
            for n in 0u64.. {
                cx.background_executor()
                    .timer(Duration::from_millis(500))
                    .await;
                let alive = this.update(cx, |this, cx| {
                    this.table.update(cx, |table, cx| {
                        table.delegate_mut().tick(n);
                        cx.notify();
                    })
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();

        if is_bench() {
            bench(table.clone(), window, cx);
        }

        table.read(cx).focus_handle(cx).focus(window, cx);
        Self {
            table,
            filter,
            gpu: gpu.into(),
            _subscriptions: vec![subscription],
        }
    }

    fn focus_filter(&mut self, _: &FocusFilter, window: &mut Window, cx: &mut Context<Self>) {
        self.filter.read(cx).focus_handle(cx).focus(window, cx);
    }

    fn clear_filter(&mut self, _: &ClearFilter, window: &mut Window, cx: &mut Context<Self>) {
        self.filter
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.table.update(cx, |table, cx| {
            table.delegate_mut().filter.clear();
            table.delegate_mut().apply_filter();
            table.refresh(cx);
        });
        self.table.read(cx).focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    fn toggle_freeze(&mut self, _: &ToggleFreeze, _: &mut Window, cx: &mut Context<Self>) {
        self.table.update(cx, |table, cx| {
            if let Some(row_ix) = table.selected_row() {
                let results = table.delegate_mut();
                if let Some(&ix) = results.visible.get(row_ix) {
                    let row = &mut results.rows[ix as usize];
                    row.frozen = !row.frozen;
                    cx.notify();
                }
            }
        });
    }
}

fn is_bench() -> bool {
    std::env::args().any(|arg| arg == "--bench")
}

/// Moves the table by 83 rows each frame and measures the time between frames. After 4 s it prints
/// what it gathered: the compositor stops sending frames to a covered window, so the count varies.
fn bench(table: Entity<TableState<Results>>, window: &mut Window, cx: &mut App) {
    let frames = Rc::new(RefCell::new(Vec::new()));
    scroll_next_frame(table, frames.clone(), Instant::now(), window);
    cx.spawn(async move |cx| {
        cx.background_executor().timer(Duration::from_secs(4)).await;
        let mut ms: Vec<f64> = frames.borrow().iter().skip(BENCH_WARMUP).copied().collect();
        ms.sort_by(f64::total_cmp);
        match ms.len() {
            0 => println!("bench: the window did not get enough frames (is it covered?)"),
            n => println!(
                "bench: {n} frames, p50 {:.2} ms, p95 {:.2} ms, max {:.2} ms",
                ms[n / 2],
                ms[n * 95 / 100],
                ms[n - 1]
            ),
        }
        cx.update(|cx| cx.quit());
    })
    .detach();
}

fn scroll_next_frame(
    table: Entity<TableState<Results>>,
    frames: Rc<RefCell<Vec<f64>>>,
    last: Instant,
    window: &mut Window,
) {
    window.on_next_frame(move |window, cx| {
        let now = Instant::now();
        let count = {
            let mut frames = frames.borrow_mut();
            frames.push((now - last).as_secs_f64() * 1e3);
            frames.len()
        };
        table.update(cx, |table, cx| {
            table.scroll_to_row(count * 83 % ROWS, cx);
            cx.notify();
        });
        scroll_next_frame(table, frames, now, window);
    });
}

impl Render for Spike {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shown = self.table.read(cx).delegate().visible.len();
        let theme = cx.theme();
        v_flex()
            .key_context("Spike")
            .on_action(cx.listener(Self::focus_filter))
            .on_action(cx.listener(Self::clear_filter))
            .on_action(cx.listener(Self::toggle_freeze))
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground)
            .text_size(px(13.))
            .child(TitleBar::new().child("Stopar GPUI spike"))
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .m_2()
                    .border_1()
                    .border_color(theme.border)
                    .rounded(px(6.))
                    .overflow_hidden()
                    .child(
                        h_flex()
                            .h(px(40.))
                            .px_2()
                            .gap_3()
                            .border_b_1()
                            .border_color(theme.border)
                            .child(div().font_weight(FontWeight::MEDIUM).child("Results"))
                            .child(
                                div()
                                    .text_color(theme.muted_foreground)
                                    .child(format!("{shown} of {ROWS}")),
                            )
                            .child(div().flex_1())
                            .child(div().w(px(260.)).child(Input::new(&self.filter).small())),
                    )
                    .child(
                        div().flex_1().min_h_0().child(
                            DataTable::new(&self.table)
                                .bordered(false)
                                .with_size(Size::Size(px(24.))),
                        ),
                    ),
            )
            .child(
                h_flex()
                    .h(px(26.))
                    .px_3()
                    .gap_4()
                    .text_size(px(11.))
                    .text_color(theme.muted_foreground)
                    .child("Ctrl+F filter   Esc clear   F freeze   Ctrl+Q quit")
                    .child(div().flex_1())
                    .child(self.gpu.clone()),
            )
    }
}

fn apply_theme(cx: &mut App) {
    Theme::change(ThemeMode::Dark, None, cx);
    Theme::update(cx, |theme| {
        theme.font_family = "Inter".into();
        theme.mono_font_family = "JetBrains Mono".into();
        theme.font_size = px(13.);
        theme.radius = px(5.);
        theme.background = rgb(0x0c0d0f).into();
        theme.title_bar = rgb(0x0c0d0f).into();
        theme.table = rgb(0x131416).into();
        theme.table_head = rgb(0x131416).into();
        theme.border = rgb(0x26282c).into();
        theme.table_row_border = rgb(0x1b1c1f).into();
        theme.foreground = rgb(0xe3e4e6).into();
        theme.muted_foreground = rgb(0x8f939b).into();
        theme.primary = rgb(0x7c9cf5).into();
        theme.warning = rgb(0xe0a84e).into();
    });
}

fn main() {
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(|cx| {
            gpui_kit::init(cx);
            cx.text_system()
                .add_fonts(vec![
                    include_bytes!("../../../assets/fonts/Inter-Regular.ttf")
                        .as_slice()
                        .into(),
                    include_bytes!("../../../assets/fonts/Inter-Medium.ttf")
                        .as_slice()
                        .into(),
                    include_bytes!("../../../assets/fonts/JetBrainsMono-Regular.ttf")
                        .as_slice()
                        .into(),
                ])
                .expect("the embedded fonts load");
            apply_theme(cx);
            cx.bind_keys([
                KeyBinding::new("ctrl-f", FocusFilter, Some("Spike")),
                KeyBinding::new("escape", ClearFilter, Some("Spike")),
                KeyBinding::new("f", ToggleFreeze, Some("Spike && !Input")),
                KeyBinding::new("ctrl-q", Quit, None),
            ]);
            cx.on_action(|_: &Quit, cx| cx.quit());
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();

            let mut options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(1100.), px(700.)),
                    cx,
                ))),
                ..TitleBar::window_options()
            };
            if is_bench() {
                // Otherwise GPUI limits a window without focus to 30 fps.
                options.inactive_frame_interval = None;
            }
            gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| Spike::new(window, cx))
            })
            .detach_and_log_err(cx);
        });
}
