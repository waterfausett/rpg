//! rpg for Android: daily steps (Health Connect), screen time (usage access), call time (the
//! call log) and photos become `steps_daily`, `screen_daily`, `calls_daily` and `photos_daily`
//! events (plus live ones as things happen) that run through
//! rpg-core's engine, with phone-only starter achievements.
//!
//! Two ways in: the Tauri app (commands below, while it's on screen) and background sync,
//! which calls [`jni_bridge`] from Kotlin without Tauri. [`ENGINE`] keeps them from recording
//! at the same time.
pub mod game;
pub mod quests;
pub mod settings;
#[cfg(target_os = "android")]
mod jni_bridge;

use game::{Game, QuestsPage, Sheet, SoundsView, SyncReport};
use rpg_core::rules::Tier;
use rpg_core::sound::SoundKey;
use serde::Serialize;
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

/// The phone's local date.
fn today() -> chrono::NaiveDate {
    chrono::Local::now().date_naive()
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
    let report = {
        let _engine = ENGINE.lock().map_err(err)?;
        state.0.lock().map_err(err)?.record(&data, chrono::Utc::now()).map_err(err)?
    };
    show_quest(&app, report.active.as_ref());
    Ok(report)
}

/// The active quest's ongoing notification follows what the app shows. Best effort: a
/// notification failing to post never fails the command.
fn show_quest(app: &tauri::AppHandle, active: Option<&quests::ActiveQuest>) {
    let json = active.and_then(|a| serde_json::to_string(a).ok());
    let _ = app.phone().show_quest(json.as_deref());
}

/// Async (off the main thread) so it can update the active quest's notification.
#[tauri::command]
async fn quests(app: tauri::AppHandle, state: State<'_, AppState>) -> Result<QuestsPage, String> {
    let page = {
        let _engine = ENGINE.lock().map_err(err)?;
        state.0.lock().map_err(err)?.quests_page(today()).map_err(err)?
    };
    show_quest(&app, page.active.as_ref());
    Ok(page)
}

/// Async (off the main thread) so it can drop the offer's notification.
#[tauri::command]
async fn accept_quest(app: tauri::AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    let active = {
        let _engine = ENGINE.lock().map_err(err)?;
        let game = state.0.lock().map_err(err)?;
        game.accept_quest(chrono::Utc::now()).map_err(err)?;
        game.active_quest().map_err(err)?
    };
    let _ = app.phone().cancel_offer();
    show_quest(&app, active.as_ref());
    Ok(())
}

/// Returns whether passing broke the quest chain.
#[tauri::command]
async fn pass_quest(app: tauri::AppHandle, state: State<'_, AppState>) -> Result<bool, String> {
    let broke = {
        let _engine = ENGINE.lock().map_err(err)?;
        state.0.lock().map_err(err)?.pass_quest().map_err(err)?
    };
    let _ = app.phone().cancel_offer();
    Ok(broke)
}

#[derive(Serialize)]
struct SettingsView {
    name: String,
    quests_enabled: bool,
    apps: Vec<AppRow>,
}

/// An app used in the last week, and how its time counts.
#[derive(Serialize)]
struct AppRow {
    id: String,
    label: String,
    minutes: u64,
    /// The category the app declares.
    declared: String,
    /// The category its time counts toward (an override, or `declared`).
    category: String,
    overridden: bool,
    ignored: bool,
}

#[tauri::command]
async fn settings_view(app: tauri::AppHandle, state: State<'_, AppState>) -> Result<SettingsView, String> {
    // No usage access (or desktop): just no app list.
    let recent = app.phone().recent_apps().unwrap_or_default();
    let game = state.0.lock().map_err(err)?;
    let s = game.settings();
    let apps = recent
        .into_iter()
        .map(|a| {
            let over = s.categories.get(&a.id);
            AppRow {
                category: over.cloned().unwrap_or_else(|| a.category.clone()),
                overridden: over.is_some(),
                ignored: s.ignore.contains(&a.id),
                declared: a.category,
                minutes: a.minutes,
                label: a.label,
                id: a.id,
            }
        })
        .collect();
    Ok(SettingsView { name: game.name().to_string(), quests_enabled: game.quests_enabled(), apps })
}

#[tauri::command]
fn set_name(state: State<'_, AppState>, name: String) -> Result<(), String> {
    state.0.lock().map_err(err)?.set_config("profile.name", serde_json::Value::String(name)).map_err(err)
}

#[tauri::command]
fn set_quests_enabled(state: State<'_, AppState>, enabled: bool) -> Result<(), String> {
    state.0.lock().map_err(err)?.set_config("quests.enabled", serde_json::Value::Bool(enabled)).map_err(err)
}

/// `category` null drops the override (the app's own category counts again).
#[tauri::command]
fn set_app(state: State<'_, AppState>, id: String, category: Option<String>, ignored: bool) -> Result<(), String> {
    state.0.lock().map_err(err)?.set_app(&id, category.as_deref(), ignored).map_err(err)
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
async fn request_photos(app: tauri::AppHandle) -> Result<Granted, String> {
    app.phone().request_photos().map_err(err)
}

#[tauri::command]
async fn request_bluetooth(app: tauri::AppHandle) -> Result<Granted, String> {
    app.phone().request_bluetooth().map_err(err)
}

#[tauri::command]
async fn paired_devices(app: tauri::AppHandle) -> Result<Vec<tauri_plugin_phone::PairedDevice>, String> {
    app.phone().paired_devices().map_err(err)
}

/// `tag` null stops tracking the device.
#[tauri::command]
async fn set_device_tag(app: tauri::AppHandle, address: String, tag: Option<String>) -> Result<(), String> {
    app.phone().set_device_tag(&address, tag.as_deref()).map_err(err)
}

/// Precise location, then "Allow all the time" (Wi-Fi places).
#[tauri::command]
async fn request_location(app: tauri::AppHandle) -> Result<tauri_plugin_phone::LocationGranted, String> {
    app.phone().request_location().map_err(err)
}

/// Physical activity (walks, runs, rides and drives).
#[tauri::command]
async fn request_motion(app: tauri::AppHandle) -> Result<Granted, String> {
    app.phone().request_motion().map_err(err)
}

#[tauri::command]
async fn places(app: tauri::AppHandle) -> Result<tauri_plugin_phone::Places, String> {
    app.phone().places().map_err(err)
}

/// `tag` null stops tracking the network.
#[tauri::command]
async fn set_place_tag(app: tauri::AppHandle, ssid: String, tag: Option<String>) -> Result<(), String> {
    app.phone().set_place_tag(&ssid, tag.as_deref()).map_err(err)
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

/// A sample gold unlock, with the sound a gold unlock plays.
#[tauri::command]
async fn test_banner(app: tauri::AppHandle, state: State<'_, AppState>, delay_seconds: u32) -> Result<(), String> {
    let (sound, volume) = {
        let game = state.0.lock().map_err(err)?;
        (game.sound(&SoundKey::Achievement { rule_id: String::new(), tier: Tier::Gold }), game.sounds_view().volume)
    };
    app.phone().test_banner(delay_seconds, sound.as_deref(), volume).map_err(err)
}

// ---- Sounds ----

#[tauri::command]
fn sounds(state: State<'_, AppState>) -> Result<SoundsView, String> {
    Ok(state.0.lock().map_err(err)?.sounds_view())
}

#[tauri::command]
fn set_sound_muted(state: State<'_, AppState>, muted: bool) -> Result<SoundsView, String> {
    let mut game = state.0.lock().map_err(err)?;
    game.set_config("sound.muted", serde_json::Value::Bool(muted)).map_err(err)?;
    Ok(game.sounds_view())
}

#[tauri::command]
fn set_sound_volume(state: State<'_, AppState>, volume: f64) -> Result<SoundsView, String> {
    let mut game = state.0.lock().map_err(err)?;
    game.set_config("sound.volume", serde_json::json!(volume)).map_err(err)?;
    Ok(game.sounds_view())
}

/// Pick an audio file for `slot`, copy it into the sounds folder and pin it. Backing out of
/// the picker changes nothing.
#[tauri::command]
async fn choose_sound(app: tauri::AppHandle, state: State<'_, AppState>, slot: String) -> Result<SoundsView, String> {
    // The picker blocks until the player is done: don't hold the game meanwhile.
    let picked = app.phone().pick_sound().map_err(err)?;
    let mut game = state.0.lock().map_err(err)?;
    if let Some(path) = picked {
        let path = std::path::PathBuf::from(path);
        let r = game.import_sound(&slot, &path);
        let _ = std::fs::remove_file(&path);
        r.map_err(|e| format!("{e:#}"))?;
    }
    Ok(game.sounds_view())
}

#[tauri::command]
fn clear_sound(state: State<'_, AppState>, slot: String) -> Result<SoundsView, String> {
    let mut game = state.0.lock().map_err(err)?;
    game.clear_sound(&slot).map_err(err)?;
    Ok(game.sounds_view())
}

/// ▶: what the slot plays now, even when muted. Errors when it has nothing to play.
#[tauri::command]
async fn preview_sound(app: tauri::AppHandle, state: State<'_, AppState>, slot: String) -> Result<(), String> {
    let (path, volume) = {
        let game = state.0.lock().map_err(err)?;
        (game.slot_sound(&slot).map_err(err)?, game.sounds_view().volume)
    };
    let path = path.ok_or("No sound for this yet: choose one.")?;
    app.phone().play_sound(&path, volume, true).map_err(err)?;
    Ok(())
}

/// An in-app banner's buzz and sound (from the sync report; none just buzzes), as the ringer
/// and Do Not Disturb allow.
#[tauri::command]
async fn play_sound(app: tauri::AppHandle, path: Option<String>, volume: f32) -> Result<bool, String> {
    app.phone().play_sound(path.as_deref().unwrap_or(""), volume, false).map_err(err)
}

/// Whether Settings shows the Debug card: debug builds on an emulator, or any debug build made
/// with `RPG_DEBUG_TOOLS` set. Its test steps would be fake data on a real phone.
#[tauri::command]
fn debug_tools() -> bool {
    cfg!(debug_assertions) && (option_env!("RPG_DEBUG_TOOLS").is_some() || on_emulator())
}

/// The Android emulator sets `ro.boot.qemu` (older images `ro.kernel.qemu`) and runs on the
/// ranchu or goldfish board.
fn on_emulator() -> bool {
    let prop = |name: &str| {
        std::process::Command::new("getprop")
            .arg(name)
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
            .unwrap_or_default()
    };
    prop("ro.boot.qemu") == "1"
        || prop("ro.kernel.qemu") == "1"
        || matches!(prop("ro.hardware").as_str(), "ranchu" | "goldfish")
}

/// Debug tools: write a week of sample steps and a run to Health Connect (on an emulator with no data).
#[tauri::command]
async fn add_test_steps(app: tauri::AppHandle) -> Result<(), String> {
    if !debug_tools() {
        return Err("test steps are only available in debug builds on an emulator".into());
    }
    let phone = app.phone();
    let today = phone.daily_data(1).map_err(err)?.today;
    let today = chrono::NaiveDate::parse_from_str(&today, "%Y-%m-%d").map_err(err)?;
    for (back, steps) in (1..).zip(game::TEST_WEEK) {
        let day = today - chrono::Days::new(back);
        phone.insert_test_steps(&day.to_string(), steps).map_err(err)?;
    }
    // A run yesterday morning. Skipped (not an error) without workout write access.
    let yesterday = today - chrono::Days::new(1);
    if let Err(e) = phone.insert_test_workout(&yesterday.to_string()) {
        eprintln!("rpg: test workout: {e}");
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
            quests,
            accept_quest,
            pass_quest,
            settings_view,
            set_name,
            set_quests_enabled,
            set_app,
            access_status,
            request_usage,
            request_call_log,
            request_photos,
            request_bluetooth,
            paired_devices,
            set_device_tag,
            request_location,
            request_motion,
            places,
            set_place_tag,
            banner_status,
            request_overlay,
            request_notifications,
            set_background_mode,
            test_banner,
            sounds,
            set_sound_muted,
            set_sound_volume,
            choose_sound,
            clear_sound,
            preview_sound,
            play_sound,
            debug_tools,
            add_test_steps
        ])
        .run(tauri::generate_context!())
        .expect("error while running rpg");
}
