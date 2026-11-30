use crate::{BannerStatus, DailySteps, Error, Granted, Result, Status};
use serde::de::DeserializeOwned;
use tauri::{plugin::PluginApi, AppHandle, Runtime};

pub fn init<R: Runtime, C: DeserializeOwned>(app: &AppHandle<R>, _api: PluginApi<R, C>) -> Result<Phone<R>> {
    Ok(Phone(app.clone()))
}

/// Desktop stand-in: everything here is Android-only.
pub struct Phone<R: Runtime>(#[allow(dead_code)] AppHandle<R>);

impl<R: Runtime> Phone<R> {
    pub fn status(&self) -> Result<Status> {
        Ok(Status { available: false, sdk_status: "unavailable".into(), granted: false, background_granted: false })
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
    pub fn banner_status(&self) -> Result<BannerStatus> {
        Ok(BannerStatus { overlay: false, notifications: false, mode: "scheduled".into() })
    }
    pub fn request_overlay(&self) -> Result<Granted> {
        Err(Error::Unsupported)
    }
    pub fn request_notifications(&self) -> Result<Granted> {
        Err(Error::Unsupported)
    }
    pub fn set_background_mode(&self, _mode: &str) -> Result<()> {
        Err(Error::Unsupported)
    }
    pub fn start_background(&self, _home: &str) -> Result<()> {
        Err(Error::Unsupported)
    }
    pub fn test_banner(&self, _delay_seconds: u32) -> Result<()> {
        Err(Error::Unsupported)
    }
}
