//! rpg for Android: daily step totals from Health Connect become `steps_daily` events that run
//! through rpg-core's engine, with phone-only starter achievements.
pub mod game;

use game::{Game, Sheet, SyncReport};
use std::sync::Mutex;
use tauri::{Manager, State};
use tauri_plugin_health::{Granted, HealthExt, Status};

/// How many days back a sync reads. Health Connect only shows apps 30 days of history from
/// before they were granted access.
const SYNC_DAYS: u32 = 30;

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
    app.health().status().map_err(err)
}

#[tauri::command]
async fn connect_health(app: tauri::AppHandle) -> Result<Granted, String> {
    app.health().request_permission().map_err(err)
}

/// Read the last `SYNC_DAYS` days and record every finished day not recorded yet.
#[tauri::command]
async fn sync(app: tauri::AppHandle, state: State<'_, AppState>) -> Result<SyncReport, String> {
    let steps = app.health().daily_steps(SYNC_DAYS).map_err(err)?;
    state.0.lock().map_err(err)?.record_days(&steps).map_err(err)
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
    let health = app.health();
    let today = health.daily_steps(1).map_err(err)?.today;
    let today = chrono::NaiveDate::parse_from_str(&today, "%Y-%m-%d").map_err(err)?;
    for (back, steps) in (1..).zip(game::TEST_WEEK) {
        let day = today - chrono::Days::new(back);
        health.insert_test_steps(&day.to_string(), steps).map_err(err)?;
    }
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_health::init())
        .setup(|app| {
            let home = app.path().app_data_dir()?;
            let game = Game::open(&home)?;
            app.manage(AppState(Mutex::new(game)));
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![sheet, health_status, connect_health, sync, is_debug, add_test_steps])
        .run(tauri::generate_context!())
        .expect("error while running rpg");
}
