use crate::{AccessStatus, BannerStatus, DailyData, Error, Granted, LocationGranted, Places, RecentApp, Result, Status};
use serde::de::DeserializeOwned;
use tauri::{plugin::PluginApi, AppHandle, Runtime};

pub fn init<R: Runtime, C: DeserializeOwned>(app: &AppHandle<R>, _api: PluginApi<R, C>) -> Result<Phone<R>> {
    Ok(Phone(app.clone()))
}

/// Desktop stand-in: everything here is Android-only.
pub struct Phone<R: Runtime>(#[allow(dead_code)] AppHandle<R>);

impl<R: Runtime> Phone<R> {
    pub fn status(&self) -> Result<Status> {
        Ok(Status { available: false, sdk_status: "unavailable".into(), granted: false, background_granted: false, sleep_granted: false, exercise_granted: false })
    }
    pub fn request_permission(&self) -> Result<Granted> {
        Err(Error::Unsupported)
    }
    pub fn daily_data(&self, _days: u32) -> Result<DailyData> {
        Err(Error::Unsupported)
    }
    pub fn recent_apps(&self) -> Result<Vec<RecentApp>> {
        Err(Error::Unsupported)
    }
    pub fn access_status(&self) -> Result<AccessStatus> {
        Ok(AccessStatus { usage: false, call_log: false, photos: false, photos_partial: false, bluetooth: false, location: false, background_location: false, location_on: false, motion: false })
    }
    pub fn request_usage(&self) -> Result<Granted> {
        Err(Error::Unsupported)
    }
    pub fn request_call_log(&self) -> Result<Granted> {
        Err(Error::Unsupported)
    }
    pub fn request_photos(&self) -> Result<Granted> {
        Err(Error::Unsupported)
    }
    pub fn request_bluetooth(&self) -> Result<Granted> {
        Err(Error::Unsupported)
    }
    pub fn paired_devices(&self) -> Result<Vec<crate::PairedDevice>> {
        Ok(Vec::new())
    }
    pub fn set_device_tag(&self, _address: &str, _tag: Option<&str>) -> Result<()> {
        Err(Error::Unsupported)
    }
    pub fn request_location(&self) -> Result<LocationGranted> {
        Err(Error::Unsupported)
    }
    pub fn request_motion(&self) -> Result<Granted> {
        Err(Error::Unsupported)
    }
    pub fn places(&self) -> Result<Places> {
        Ok(Places::default())
    }
    pub fn set_place_tag(&self, _ssid: &str, _tag: Option<&str>) -> Result<()> {
        Err(Error::Unsupported)
    }
    pub fn insert_test_steps(&self, _date: &str, _steps: u64) -> Result<()> {
        Err(Error::Unsupported)
    }
    pub fn insert_test_workout(&self, _date: &str) -> Result<()> {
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
    pub fn test_banner(&self, _delay_seconds: u32, _sound: Option<&str>, _volume: f32) -> Result<()> {
        Err(Error::Unsupported)
    }
    pub fn play_sound(&self, _path: &str, _volume: f32, _preview: bool) -> Result<bool> {
        Err(Error::Unsupported)
    }
    pub fn cancel_offer(&self) -> Result<()> {
        Ok(())
    }
    pub fn show_quest(&self, _quest: Option<&str>) -> Result<()> {
        Ok(())
    }
    pub fn pick_sound(&self) -> Result<Option<String>> {
        Err(Error::Unsupported)
    }
}
