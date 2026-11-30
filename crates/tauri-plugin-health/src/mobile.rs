use crate::{DailySteps, Granted, Result, Status};
use serde::{de::DeserializeOwned, Serialize};
use tauri::{
    plugin::{PluginApi, PluginHandle},
    AppHandle, Runtime,
};

pub fn init<R: Runtime, C: DeserializeOwned>(_app: &AppHandle<R>, api: PluginApi<R, C>) -> Result<Health<R>> {
    #[cfg(target_os = "android")]
    let handle = api.register_android_plugin("dev.rpg.health", "HealthPlugin")?;
    #[cfg(target_os = "ios")]
    let handle: PluginHandle<R> = {
        let _ = api;
        return Err(crate::Error::Unsupported);
    };
    Ok(Health(handle))
}

/// Calls block until the Kotlin side resolves, so call them off the main thread
/// (from an async command, for example).
pub struct Health<R: Runtime>(PluginHandle<R>);

#[derive(Serialize)]
struct DaysArgs {
    days: u32,
}

#[derive(Serialize)]
struct InsertArgs<'a> {
    date: &'a str,
    steps: u64,
}

#[derive(serde::Deserialize)]
struct Empty {}

impl<R: Runtime> Health<R> {
    pub fn status(&self) -> Result<Status> {
        Ok(self.0.run_mobile_plugin("status", ())?)
    }
    /// Shows Health Connect's permission screen.
    pub fn request_permission(&self) -> Result<Granted> {
        Ok(self.0.run_mobile_plugin("requestPermission", ())?)
    }
    /// Step totals for the last `days` local days, today included.
    pub fn daily_steps(&self, days: u32) -> Result<DailySteps> {
        Ok(self.0.run_mobile_plugin("dailySteps", DaysArgs { days })?)
    }
    /// Debug builds only: writes a manual steps record across `date` (asks for write access first).
    pub fn insert_test_steps(&self, date: &str, steps: u64) -> Result<()> {
        let _: Empty = self.0.run_mobile_plugin("insertTestSteps", InsertArgs { date, steps })?;
        Ok(())
    }
}
