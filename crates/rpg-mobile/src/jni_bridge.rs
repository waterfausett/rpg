//! Background sync's way into the engine: `dev.rpg.phone.Native.recordDays`, called from
//! Kotlin (a WorkManager job or the always-on service) when the Tauri app may not be running.
use crate::game::Game;
use jni::objects::{JClass, JString};
use jni::sys::jstring;
use jni::JNIEnv;
use std::path::Path;
use tauri_plugin_phone::DailyData;

/// Records the finished days in `data_json` (`DailyData`) under `home`; returns the
/// `SyncReport` as JSON, or `{"error": "..."}`. Never throws into the JVM.
#[no_mangle]
pub extern "system" fn Java_dev_rpg_phone_Native_recordDays<'l>(
    mut env: JNIEnv<'l>,
    _class: JClass<'l>,
    home: JString<'l>,
    data_json: JString<'l>,
) -> jstring {
    let result = (|| -> anyhow::Result<String> {
        let home: String = env.get_string(&home)?.into();
        let data: String = env.get_string(&data_json)?.into();
        let data: DailyData = serde_json::from_str(&data)?;
        let report = record(Path::new(&home), &data)?;
        Ok(serde_json::to_string(&report)?)
    })();
    let out = result.unwrap_or_else(|e| serde_json::json!({ "error": format!("{e:#}") }).to_string());
    match env.new_string(out) {
        Ok(s) => s.into_raw(),
        Err(_) => std::ptr::null_mut(),
    }
}

/// The quest offer notification's buttons: `action` is `accept` or `pass`. Returns
/// `{"ok": true, "broke": bool, "active": ActiveQuest | null}` or `{"error": "..."}`. Never
/// throws into the JVM.
#[no_mangle]
pub extern "system" fn Java_dev_rpg_phone_Native_questAction<'l>(
    mut env: JNIEnv<'l>,
    _class: JClass<'l>,
    home: JString<'l>,
    action: JString<'l>,
) -> jstring {
    let result = (|| -> anyhow::Result<serde_json::Value> {
        let home: String = env.get_string(&home)?.into();
        let action: String = env.get_string(&action)?.into();
        let _engine = crate::ENGINE.lock().map_err(|e| anyhow::anyhow!("{e}"))?;
        let game = Game::open(Path::new(&home))?;
        let broke = match action.as_str() {
            "accept" => game.accept_quest(chrono::Utc::now()).map(|_| false)?,
            "pass" => game.pass_quest()?,
            other => anyhow::bail!("unknown quest action `{other}`"),
        };
        Ok(serde_json::json!({ "ok": true, "broke": broke, "active": game.active_quest()? }))
    })();
    let out = result.unwrap_or_else(|e| serde_json::json!({ "error": format!("{e:#}") })).to_string();
    match env.new_string(out) {
        Ok(s) => s.into_raw(),
        Err(_) => std::ptr::null_mut(),
    }
}

fn record(home: &Path, data: &DailyData) -> anyhow::Result<crate::game::SyncReport> {
    let _engine = crate::ENGINE.lock().map_err(|e| anyhow::anyhow!("{e}"))?;
    Game::open(home)?.record(data, chrono::Utc::now())
}
