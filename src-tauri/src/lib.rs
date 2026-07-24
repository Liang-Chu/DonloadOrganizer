mod commands;
mod condition;
mod config;
#[cfg(windows)]
mod context_menu;
mod db;
mod logging;
mod rules;
mod scheduler;
mod watcher;

use std::sync::{Arc, Mutex};

use commands::AppState;
use tauri::{Emitter, Manager};

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // Must come first: sets up file logging + a panic hook so any crash is
    // recorded, even for a transient second instance that exits early.
    logging::init();

    let app_config = config::load_config();
    let config_arc = Arc::new(Mutex::new(app_config));

    // Only the single-instance plugin callback (which runs in the PRIMARY
    // instance) needs a config handle before `.setup()`.
    let single_instance_config = config_arc.clone();

    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            None,
        ))
        .plugin(tauri_plugin_single_instance::init(move |app, args, _cwd| {
            // A second instance was launched — handle its args here. This runs
            // in the ALREADY-RUNNING instance; the new process forwards its
            // args and then exits (see the note in `.setup()` below).
            if let Some(w) = app.get_webview_window("main") {
                let _ = w.show();
                let _ = w.unminimize();
                let _ = w.set_focus();
            }

            // Check if the second instance passed --watch-folder
            if let Some(pos) = args.iter().position(|a| a == "--watch-folder") {
                if let Some(folder_path) = args.get(pos + 1) {
                    let folder_path = folder_path.clone();
                    let cfg = single_instance_config.clone();
                    let app_handle = app.clone();

                    std::thread::spawn(move || {
                        let path = std::path::PathBuf::from(&folder_path);
                        if path.exists() {
                            let folder_id = {
                                let mut config = match cfg.lock() {
                                    Ok(c) => c,
                                    Err(e) => {
                                        log::error!("Config lock poisoned in single-instance handler: {}", e);
                                        return;
                                    }
                                };
                                let existing = config.folders.iter().find(|f| f.path == path).map(|f| f.id.clone());
                                match existing {
                                    Some(id) => id,
                                    None => {
                                        let folder = config::WatchedFolder {
                                            id: uuid::Uuid::new_v4().to_string(),
                                            path,
                                            enabled: true,
                                            rules: Vec::new(),
                                            whitelist: Vec::new(),
                                            watch_subdirectories: false,
                                        };
                                        let id = folder.id.clone();
                                        config.folders.push(folder);
                                        let _ = config::save_config(&config);
                                        id
                                    }
                                }
                            };
                            std::thread::sleep(std::time::Duration::from_millis(500));
                            let _ = app_handle.emit("navigate-to-folder", &folder_id);
                        }
                    });
                }
            }
        }))
        .invoke_handler(tauri::generate_handler![
            commands::get_config,
            commands::save_config_cmd,
            commands::export_config,
            commands::import_config,
            commands::get_config_path,
            commands::get_watched_folders,
            commands::add_watched_folder,
            commands::remove_watched_folder,
            commands::toggle_watched_folder,
            commands::toggle_watch_subdirectories,
            commands::get_folder_whitelist,
            commands::set_folder_whitelist,
            commands::get_rules,
            commands::add_rule,
            commands::update_rule,
            commands::delete_rule,
            commands::get_rule_metadata,
            commands::reorder_rules,
            commands::copy_rules_to_folder,
            commands::move_rule_to_folder,
            commands::get_activity_log,
            commands::get_pending_actions,
            commands::get_undo_entries,
            commands::undo_action,
            commands::get_scheduled_deletions,
            commands::cancel_scheduled_deletion,
            commands::run_deletions,
            commands::delete_scheduled_now,
            commands::get_rule_execution_stats,
            commands::scan_now,
            commands::scan_folder,
            commands::ensure_dir,
            commands::open_in_explorer,
            commands::restart_watcher,
            commands::stop_watcher,
            commands::get_watcher_status,
            commands::parse_condition_text,
            commands::condition_to_text,
            commands::validate_condition_text,
            commands::test_condition,
            commands::get_db_stats,
            commands::query_db_table,
            commands::get_column_values,
            commands::clear_db_table,
            commands::enforce_storage_limit,
            commands::get_db_path,
        ])
        .setup(move |app| {
            // ── PRIMARY-INSTANCE-ONLY INITIALISATION ──
            // A duplicate instance (e.g. launched by the Explorer context menu
            // while the app is already running) forwards its args and exits
            // inside the single-instance plugin's own setup, which runs BEFORE
            // this closure. So everything below runs in exactly one process —
            // no second DB connection, no second watcher, no double file scan.
            let startup_cfg = { config_arc.lock().unwrap().clone() };

            let database = db::Database::new().expect("Failed to initialize database");
            let db_arc = Arc::new(database);

            let mut file_watcher = watcher::FileWatcher::new();
            if let Err(e) = file_watcher.start(&startup_cfg, db_arc.clone(), config_arc.clone()) {
                log::warn!("Failed to start file watcher on launch: {}", e);
            }

            // Initial scan for files added while the app was closed.
            scheduler::scan_existing_files(&startup_cfg, &db_arc);

            let state = AppState {
                config: config_arc.clone(),
                db: db_arc.clone(),
                watcher: Arc::new(Mutex::new(file_watcher)),
                scan_running: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            };
            let _ = app.manage(state);

            // ── Start periodic scheduler (maintenance + process due actions + daily scan) ──
            {
                let scheduler_config = config_arc.clone();
                let scheduler_db = db_arc.clone();
                let app_handle = app.handle().clone();
                std::thread::spawn(move || {
                    let mut last_full_scan_day: Option<u32> = None;
                    loop {
                        let interval = {
                            let cfg = scheduler_config.lock().unwrap();
                            // Enforce minimum 1 minute interval
                            cfg.settings.scan_interval_minutes.max(1)
                        };

                        // Track wall-clock time to detect system sleep/standby.
                        // If thread::sleep(5 min) actually takes >> 5 min, the system
                        // was likely asleep and we should process immediately.
                        let sleep_duration = std::time::Duration::from_secs((interval as u64) * 60);
                        let before_sleep = std::time::Instant::now();
                        std::thread::sleep(sleep_duration);
                        let actual_elapsed = before_sleep.elapsed();

                        let system_was_sleeping = actual_elapsed > sleep_duration + std::time::Duration::from_secs(60);
                        if system_was_sleeping {
                            log::info!(
                                "System appears to have been sleeping (slept {}s instead of {}s), processing immediately",
                                actual_elapsed.as_secs(), sleep_duration.as_secs()
                            );
                        }

                        // Run maintenance (log pruning, undo cleanup, storage enforcement)
                        {
                            let cfg = scheduler_config.lock().unwrap();
                            scheduler::run_scheduled_cleanup(&cfg, &scheduler_db);
                        }

                        // Process due scheduled actions (deletions & moves) on EVERY cycle.
                        // Each entry's `due_at` timestamp gates when it actually executes,
                        // so running this frequently is safe and ensures timely processing.
                        {
                            let cfg = scheduler_config.lock().unwrap().clone();
                            let processed = scheduler::process_due_deletions_with_config(&scheduler_db, Some(&cfg));
                            if processed > 0 {
                                log::info!("Processed {} due scheduled actions", processed);
                                let _ = app_handle.emit("dashboard-data-changed", ());
                            }
                        }

                        // Daily full scan at midnight — catches anything the watcher missed
                        // (e.g. files added during sleep, network drives reconnecting, etc.)
                        // Also triggers immediately after system wake from sleep.
                        let now = chrono::Local::now();
                        let today = now.format("%j").to_string().parse::<u32>().unwrap_or(0);
                        let should_daily_scan = last_full_scan_day != Some(today) || system_was_sleeping;
                        if should_daily_scan {
                            log::info!("Running daily full scan (day {})", today);
                            let cfg = scheduler_config.lock().unwrap().clone();
                            let scanned = scheduler::scan_existing_files(&cfg, &scheduler_db);
                            if scanned > 0 {
                                log::info!("Daily scan: {} files matched rules", scanned);
                            }
                            let _ = app_handle.emit("dashboard-data-changed", ());
                            last_full_scan_day = Some(today);
                        }
                    }
                });
            }

            // ── Sync autostart with config on launch ──
            {
                use tauri_plugin_autostart::ManagerExt;
                let autostart = app.autolaunch();
                let start_with_os = config_arc.lock().map(|c| c.settings.start_with_os).unwrap_or(true);
                if start_with_os {
                    let _ = autostart.enable();
                } else {
                    let _ = autostart.disable();
                }
            }

            // ── Sync Explorer context menu with config on launch ──
            // Self-heals regardless of installer (MSI installs never had the
            // NSIS hook, and updates must not override the user's choice).
            #[cfg(windows)]
            {
                let (enabled, prompted) = config_arc
                    .lock()
                    .map(|c| (c.settings.context_menu_enabled, c.settings.context_menu_prompted))
                    .unwrap_or((true, false));
                // Leave the registry alone until the user has answered the
                // first-run prompt — their choice is applied via save_config_cmd.
                if prompted {
                    if let Err(e) = context_menu::sync(enabled) {
                        log::warn!("Failed to sync context menu registration: {}", e);
                    }
                }
            }

            // ── System tray ──
            let show_i = tauri::menu::MenuItem::with_id(app, "show", "Show Window", true, None::<&str>)?;
            let quit_i = tauri::menu::MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
            let tray_menu = tauri::menu::MenuBuilder::new(app)
                .item(&show_i)
                .separator()
                .item(&quit_i)
                .build()?;

            let _tray = tauri::tray::TrayIconBuilder::new()
                .icon(app.default_window_icon().cloned().unwrap())
                .menu(&tray_menu)
                .tooltip("Folder Organizer")
                .on_tray_icon_event(|tray, event| {
                    if let tauri::tray::TrayIconEvent::Click {
                        button: tauri::tray::MouseButton::Left,
                        button_state: tauri::tray::MouseButtonState::Up,
                        ..
                    } = event
                    {
                        if let Some(w) = tray.app_handle().get_webview_window("main") {
                            let _ = w.show();
                            let _ = w.unminimize();
                            let _ = w.set_focus();
                        }
                    }
                })
                .on_menu_event(|app_handle, event| {
                    match event.id.as_ref() {
                        "show" => {
                            if let Some(w) = app_handle.get_webview_window("main") {
                                let _ = w.show();
                                let _ = w.set_focus();
                            }
                        }
                        "quit" => {
                            app_handle.exit(0);
                        }
                        _ => {}
                    }
                })
                .build(app)?;

            // ── Minimize-to-tray: intercept window close ──
            let cfg_for_close = config_arc.clone();
            if let Some(window) = app.get_webview_window("main") {
                let win_handle = window.clone();
                window.on_window_event(move |event| {
                    if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                        let should_minimize = {
                            cfg_for_close.lock().map(|c| c.settings.minimize_to_tray).unwrap_or(false)
                        };
                        if should_minimize {
                            api.prevent_close();
                            let _ = win_handle.hide();
                        }
                    }
                });
            }

            // ── Handle --watch-folder CLI argument (this instance launched via context menu) ──
            let args: Vec<String> = std::env::args().collect();
            if let Some(pos) = args.iter().position(|a| a == "--watch-folder") {
                if let Some(folder_path) = args.get(pos + 1) {
                    let folder_path = folder_path.clone();
                    let cfg = config_arc.clone();
                    let app_handle = app.handle().clone();

                    // Show window immediately when launched via context menu
                    if let Some(w) = app.get_webview_window("main") {
                        let _ = w.show();
                        let _ = w.unminimize();
                        let _ = w.set_focus();
                    }

                    // Add the folder (if not already watched) and emit event after a short delay
                    std::thread::spawn(move || {
                        let path = std::path::PathBuf::from(&folder_path);
                        if path.exists() {
                            let folder_id = {
                                let mut config = match cfg.lock() {
                                    Ok(c) => c,
                                    Err(e) => {
                                        log::error!("Config lock poisoned in --watch-folder handler: {}", e);
                                        return;
                                    }
                                };
                                let existing = config.folders.iter().find(|f| f.path == path).map(|f| f.id.clone());
                                match existing {
                                    Some(id) => id,
                                    None => {
                                        let folder = config::WatchedFolder {
                                            id: uuid::Uuid::new_v4().to_string(),
                                            path,
                                            enabled: true,
                                            rules: Vec::new(),
                                            whitelist: Vec::new(),
                                            watch_subdirectories: false,
                                        };
                                        let id = folder.id.clone();
                                        config.folders.push(folder);
                                        let _ = config::save_config(&config);
                                        id
                                    }
                                }
                            };

                            // Wait for frontend to be ready, then emit navigation event
                            std::thread::sleep(std::time::Duration::from_millis(1500));
                            let _ = app_handle.emit("navigate-to-folder", &folder_id);
                        }
                    });
                }
            }

            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
