//! The window of Stopar. All logic is in `stopar-app`; this only calls its commands and shows what
//! they return.

mod actions;
mod agents;
mod code;
mod detail;
mod dialogs;
mod form;
mod game_keys;
mod gpu;
mod guided;
mod hex;
mod hits;
mod keys;
mod list;
mod lua;
mod memory;
mod palette;
mod picker;
mod pointers;
mod results;
mod scan;
mod script;
mod sound;
mod speed;
mod start;
mod strip;
mod table;
mod theme;
mod title;
mod widgets;
mod window;

use gpui_kit::{component::TitleBar, *};
use std::{path::PathBuf, process::ExitCode, time::Duration};
use stopar_app::Settings;
use window::Main;

const HELP: &str = "Usage: stopar [TABLE.CT]\n\nOpens the window of Stopar, optionally with a cheat table.\n";

fn main() -> ExitCode {
    let mut table = None;
    for arg in std::env::args_os().skip(1) {
        match arg.to_str() {
            Some("-h" | "--help") => {
                print!("{HELP}");
                return ExitCode::SUCCESS;
            }
            Some("-V" | "--version") => {
                println!("stopar {}", env!("CARGO_PKG_VERSION"));
                return ExitCode::SUCCESS;
            }
            Some(option) if option.starts_with('-') => {
                eprint!("unknown option {option}\n\n{HELP}");
                return ExitCode::FAILURE;
            }
            _ => table = Some(PathBuf::from(arg)),
        }
    }
    // SAFETY: only returns a number.
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("Stopar does not run as root. Start it as your user, it asks for a password when a game needs it.");
        return ExitCode::FAILURE;
    }
    gpu::prefer_vulkan();
    let path = Settings::default_path();
    let (settings, message) = path.as_deref().map(Settings::load).unwrap_or_default();
    gpui_kit::application().with_assets(theme::Icons).run(move |cx| {
        gpui_kit::init(cx);
        theme::apply(cx);
        actions::bind(cx);
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        let bounds = Bounds::centered(None, size(px(settings.window.width), px(settings.window.height)), cx);
        let options = WindowOptions {
            window_bounds: Some(if settings.window.maximized {
                WindowBounds::Maximized(bounds)
            } else {
                WindowBounds::Windowed(bounds)
            }),
            window_min_size: Some(size(px(900.), px(560.))),
            window_decorations: Some(WindowDecorations::Client),
            app_id: Some("io.github.eingorz.stopar".into()),
            ..TitleBar::window_options()
        };
        let opened = gpui_kit::open_window(options, cx, move |window, cx| {
            let gpu = window.gpu_specs().map_or("unknown".into(), |g| format!("{} ({})", g.device_name, g.driver_info));
            eprintln!("stopar: display {}, GPU {gpu}", cx.compositor_name());
            if window.gpu_specs().is_some_and(|g| g.is_software_emulated) {
                gpu::retry_with_opengl();
            }
            cx.new(|cx| {
                let mut main = Main::new(settings, path, window, cx);
                if let Some(message) = message {
                    main.warn(message, cx);
                }
                if let Some(table) = table {
                    main.open_table(table, window, cx);
                }
                main
            })
        });
        cx.spawn(async move |cx| {
            if let Err(e) = opened.await {
                gpu::retry_with_opengl();
                eprintln!("The window cannot be opened: {e}");
                cx.update(|cx| cx.quit());
            }
            // Fonts and shaders are loaded by now, and what that took would never be given back.
            cx.background_executor().timer(Duration::from_secs(3)).await;
            // SAFETY: only returns unused memory to the system.
            unsafe { libc::malloc_trim(0) };
        })
        .detach();
    });
    ExitCode::SUCCESS
}
