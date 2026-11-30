#![cfg_attr(windows, windows_subsystem = "windows")]

mod app_log;
mod detached_terminal;
mod ime;
mod markdown;
mod mermaid;
pub(crate) mod root;
mod script_editor;
mod selectable_text;
mod terminal_view;
mod text_input;
mod transfer;

use std::io::Write;
use std::path::{Path, PathBuf};

use gpui::{
    px, size, App, AppContext, Application, Bounds, TitlebarOptions, WindowBounds, WindowOptions,
};

fn log_dir() -> PathBuf {
    xcord_store::config_dir().join("logs")
}

fn init_logging() -> Option<PathBuf> {
    let dir = log_dir();
    let retention = xcord_store::Store::open()
        .settings()
        .log_retention_days
        .max(1);
    let log = app_log::RotatingLog::open(&dir, retention).ok()?;
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"))
        .target(env_logger::Target::Pipe(Box::new(log)))
        .format_timestamp_millis()
        .init();
    Some(dir)
}
fn append_crash_log(dir: Option<&Path>, text: &str) {
    if let Some(dir) = dir {
        let name = format!(
            "panic-{}.log",
            chrono::Local::now().format("%Y-%m-%d_%H-%M-%S")
        );
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join(name))
        {
            let _ = writeln!(file, "{text}");
            let _ = file.flush();
        }
    }
    eprintln!("{text}");
}

fn install_panic_log(dir: Option<PathBuf>) {
    let dir = dir.map(std::sync::Arc::new);
    std::panic::set_hook(Box::new(move |info| {
        let backtrace = std::backtrace::Backtrace::force_capture();
        let message = format!("PANIC: {info}\n\n{backtrace}");
        log::error!("{message}");
        append_crash_log(dir.as_deref().map(|dir| dir.as_path()), &message);
    }));
}
fn main() {
    let log_path = init_logging();
    install_panic_log(log_path.clone());
    log::info!(
        "Xcord {} starting (pid {})",
        env!("CARGO_PKG_VERSION"),
        std::process::id()
    );
    if let Some(dir) = &log_path {
        log::info!("log directory: {}", dir.display());
    }

    Application::new().run(|cx: &mut App| {
        // First launch: 75% of the actual display width, keeping the same
        // 5:3 window aspect (height = width * 0.6).
        let initial_size = cx
            .primary_display()
            .map(|display| {
                let display_size = display.bounds().size;
                let width = f32::from(display_size.width) * 0.75;
                let height = (width * 0.6).min(f32::from(display_size.height) * 0.85);
                size(px(width), px(height))
            })
            .unwrap_or_else(|| size(px(1440.0), px(864.0)));
        let bounds = Bounds::centered(None, initial_size, cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("Xcord — plugin-first SSH".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            |window, cx| cx.new(|cx| root::XcordApp::new(window, cx)),
        )
        .expect("could not open the Xcord window");
        cx.on_window_closed(|cx| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        cx.activate(true);
    });
}
