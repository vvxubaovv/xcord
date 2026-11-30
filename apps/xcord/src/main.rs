#![cfg_attr(windows, windows_subsystem = "windows")]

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
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("xcord.log");
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .ok()?;
    if file.metadata().map(|meta| meta.len()).unwrap_or(0) > 5 * 1024 * 1024 {
        let _ = file.set_len(0);
    }
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"))
        .target(env_logger::Target::Pipe(Box::new(file)))
        .format_timestamp_millis()
        .init();
    Some(path)
}

fn append_crash_log(path: Option<&Path>, text: &str) {
    if let Some(path) = path {
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = writeln!(file, "{text}");
            let _ = file.flush();
        }
    }
    eprintln!("{text}");
}

fn install_panic_log(path: Option<PathBuf>) {
    let path = path.map(std::sync::Arc::new);
    std::panic::set_hook(Box::new(move |info| {
        let backtrace = std::backtrace::Backtrace::force_capture();
        let message = format!("PANIC: {info}\n\n{backtrace}");
        log::error!("{message}");
        append_crash_log(path.as_deref().map(|path| path.as_path()), &message);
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
    if let Some(path) = &log_path {
        log::info!("log file: {}", path.display());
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
