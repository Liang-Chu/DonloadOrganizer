//! Crash-proof logging.
//!
//! The app runs under `windows_subsystem = "windows"`, so there is no console
//! and anything written to stderr (where `env_logger` sends output by default)
//! is silently discarded. This module instead writes logs to a file in the app
//! data directory and installs a panic hook so that *every* panic — on any
//! thread, in any instance — is recorded before the process dies.
//!
//! Files (in `%APPDATA%/folder-organizer/`):
//!   - `folder-organizer.log` — rolling info+ log (rotated at 5 MB)
//!   - `crash.log`            — append-only panic records, independent of the logger

use std::io::Write;
use std::sync::Once;

static INIT: Once = Once::new();

const MAX_LOG_BYTES: u64 = 5 * 1024 * 1024;

/// Initialise file logging and the panic hook. Safe to call more than once.
pub fn init() {
    INIT.call_once(|| {
        install_file_logger();
        install_panic_hook();
    });
}

fn log_path() -> std::path::PathBuf {
    crate::config::app_data_dir().join("folder-organizer.log")
}

fn crash_path() -> std::path::PathBuf {
    crate::config::app_data_dir().join("crash.log")
}

fn install_file_logger() {
    let path = log_path();

    // Rotate a single generation so the log can't grow without bound.
    if let Ok(meta) = std::fs::metadata(&path) {
        if meta.len() > MAX_LOG_BYTES {
            let _ = std::fs::rename(&path, path.with_extension("log.old"));
        }
    }

    let mut builder = env_logger::Builder::from_env(
        env_logger::Env::default().default_filter_or("info"),
    );
    builder.format(|buf, record| {
        writeln!(
            buf,
            "[{}] [{:<5}] {}: {}",
            chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f"),
            record.level(),
            record.target(),
            record.args()
        )
    });

    match std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        Ok(file) => {
            builder.target(env_logger::Target::Pipe(Box::new(file)));
        }
        Err(e) => {
            // Fall back to stderr (visible in `tauri dev`); nothing else we can do.
            eprintln!("Failed to open log file {}: {}", path.display(), e);
        }
    }

    // `try_init` never panics if a logger is somehow already set.
    let _ = builder.try_init();

    log::info!(
        "=== Folder Organizer v{} starting (pid {}) ===",
        env!("CARGO_PKG_VERSION"),
        std::process::id()
    );
}

fn install_panic_hook() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let backtrace = std::backtrace::Backtrace::force_capture();
        let thread = std::thread::current();
        let thread_name = thread.name().unwrap_or("<unnamed>");

        // 1. Through the logger (folder-organizer.log).
        log::error!(
            "PANIC on thread '{}' (pid {}): {}\n{}",
            thread_name,
            std::process::id(),
            info,
            backtrace
        );

        // 2. Directly to crash.log — independent of the logger, in case the
        //    logger itself is the thing that failed.
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(crash_path())
        {
            let _ = writeln!(
                f,
                "\n[{}] PANIC on thread '{}' (pid {})\n  {}\n{}",
                chrono::Local::now().format("%Y-%m-%d %H:%M:%S"),
                thread_name,
                std::process::id(),
                info,
                backtrace
            );
        }

        // Preserve default behaviour (prints to stderr, aborts if configured).
        default_hook(info);
    }));
}
