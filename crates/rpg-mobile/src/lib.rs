//! rpg for Android: daily steps (Health Connect), screen time (usage access) and call time (the
//! call log) become `steps_daily`, `screen_daily` and `calls_daily` events that run through
//! rpg-core's engine, with phone-only starter achievements.
//!
//! Two ways in: the Tauri app (commands below, while it's on screen) and background sync,
//! which calls [`jni_bridge`] from Kotlin without Tauri. [`ENGINE`] keeps them from recording
//! at the same time.
pub mod game;
pub mod settings;
#[cfg(target_os = "android")]
mod jni_bridge;

use game::{Game, Sheet, SyncReport};
use std::sync::Mutex;
use tauri::{Manager, State};
use tauri_plugin_phone::{AccessStatus, BannerStatus, Granted, PhoneExt, Status};

/// How many days back a sync reads. Health Connect only shows apps 30 days of history from
/// before they were granted access.
const SYNC_DAYS: u32 = 30;

/// Held while recording days, by the app and by background sync alike.
pub static ENGINE: Mutex<()> = Mutex::new(());

struct AppState(Mutex<Game>);

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

#[tauri::command]
fn sheet(state: State<'_, AppState>) -> Result<Sheet, String> {
    state.0.lock().map_err(err)?.sheet().map_err(err)
}

#[tauri::command]
async fn health_status(app: tauri::AppHandle) -> Result<Status, String> {
    app.phone().status().map_err(err)
}

#[tauri::command]
async fn connect_health(app: tauri::AppHandle) -> Result<Granted, String> {
    app.phone().request_permission().map_err(err)
}

/// Read the last `SYNC_DAYS` days and record every finished day not recorded yet.
#[tauri::command]
async fn sync(app: tauri::AppHandle, state: State<'_, AppState>) -> Result<SyncReport, String> {
    let data = app.phone().daily_data(SYNC_DAYS).map_err(err)?;
    let _engine = ENGINE.lock().map_err(err)?;
    state.0.lock().map_err(err)?.record(&data).map_err(err)
}

#[tauri::command]
async fn access_status(app: tauri::AppHandle) -> Result<AccessStatus, String> {
    app.phone().access_status().map_err(err)
}

#[tauri::command]
async fn request_usage(app: tauri::AppHandle) -> Result<Granted, String> {
    app.phone().request_usage().map_err(err)
}

#[tauri::command]
async fn request_call_log(app: tauri::AppHandle) -> Result<Granted, String> {
    app.phone().request_call_log().map_err(err)
}

#[tauri::command]
async fn banner_status(app: tauri::AppHandle) -> Result<BannerStatus, String> {
    app.phone().banner_status().map_err(err)
}

#[tauri::command]
async fn request_overlay(app: tauri::AppHandle) -> Result<Granted, String> {
    app.phone().request_overlay().map_err(err)
}

#[tauri::command]
async fn request_notifications(app: tauri::AppHandle) -> Result<Granted, String> {
    app.phone().request_notifications().map_err(err)
}

#[tauri::command]
async fn set_background_mode(app: tauri::AppHandle, mode: String) -> Result<(), String> {
    app.phone().set_background_mode(&mode).map_err(err)
}

#[tauri::command]
async fn test_banner(app: tauri::AppHandle, delay_seconds: u32) -> Result<(), String> {
    app.phone().test_banner(delay_seconds).map_err(err)
}

#[tauri::command]
fn is_debug() -> bool {
    cfg!(debug_assertions)
}

/// Debug builds: write a week of sample steps to Health Connect (on an emulator with no data).
#[tauri::command]
async fn add_test_steps(app: tauri::AppHandle) -> Result<(), String> {
    if !cfg!(debug_assertions) {
        return Err("test steps are only available in debug builds".into());
    }
    let phone = app.phone();
    let today = phone.daily_data(1).map_err(err)?.today;
    let today = chrono::NaiveDate::parse_from_str(&today, "%Y-%m-%d").map_err(err)?;
    for (back, steps) in (1..).zip(game::TEST_WEEK) {
        let day = today - chrono::Days::new(back);
        phone.insert_test_steps(&day.to_string(), steps).map_err(err)?;
    }
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_phone::init())
        .setup(|app| {
            let home = app.path().app_data_dir()?;
            let game = Game::open(&home)?;
            let home = home.to_string_lossy().into_owned();
            app.manage(AppState(Mutex::new(game)));
            if cfg!(mobile) {
                // Plugin calls block on the Kotlin side, which needs the main thread free.
                let handle = app.handle().clone();
                std::thread::spawn(move || {
                    if let Err(e) = handle.phone().start_background(&home) {
                        eprintln!("rpg: starting background sync failed: {e}");
                    }
                });
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            sheet,
            health_status,
            connect_health,
            sync,
            access_status,
            request_usage,
            request_call_log,
            banner_status,
            request_overlay,
            request_notifications,
            set_background_mode,
            test_banner,
            is_debug,
            add_test_steps
        ])
        .run(tauri::generate_context!())
        .expect("error while running rpg");
}
