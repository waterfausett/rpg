use crate::{DailySteps, Error, Granted, Result, Status};
use serde::de::DeserializeOwned;
use tauri::{plugin::PluginApi, AppHandle, Runtime};

pub fn init<R: Runtime, C: DeserializeOwned>(app: &AppHandle<R>, _api: PluginApi<R, C>) -> Result<Health<R>> {
    Ok(Health(app.clone()))
}

/// Desktop stand-in: Health Connect is Android-only.
pub struct Health<R: Runtime>(#[allow(dead_code)] AppHandle<R>);

impl<R: Runtime> Health<R> {
    pub fn status(&self) -> Result<Status> {
        Ok(Status { available: false, sdk_status: "unavailable".into(), granted: false })
    }
    pub fn request_permission(&self) -> Result<Granted> {
        Err(Error::Unsupported)
    }
    pub fn daily_steps(&self, _days: u32) -> Result<DailySteps> {
        Err(Error::Unsupported)
    }
    pub fn insert_test_steps(&self, _date: &str, _steps: u64) -> Result<()> {
        Err(Error::Unsupported)
    }
}
