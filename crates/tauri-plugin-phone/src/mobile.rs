use crate::{AccessStatus, BannerStatus, DailyData, Granted, LocationGranted, PairedDevice, PairedDevices, Places, RecentApp, RecentApps, Result, Status};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use tauri::{
    plugin::{PluginApi, PluginHandle},
    AppHandle, Runtime,
};

pub fn init<R: Runtime, C: DeserializeOwned>(_app: &AppHandle<R>, api: PluginApi<R, C>) -> Result<Phone<R>> {
    #[cfg(target_os = "android")]
    let handle = api.register_android_plugin("dev.rpg.phone", "PhonePlugin")?;
    #[cfg(target_os = "ios")]
    let handle: PluginHandle<R> = {
        let _ = api;
        return Err(crate::Error::Unsupported);
    };
    Ok(Phone(handle))
}

/// Calls block until the Kotlin side resolves, so make them off the main thread
/// (from an async command, for example).
pub struct Phone<R: Runtime>(PluginHandle<R>);

#[derive(Serialize)]
struct DaysArgs {
    days: u32,
}

#[derive(Serialize)]
struct InsertArgs<'a> {
    date: &'a str,
    steps: u64,
}

#[derive(Serialize)]
struct ModeArgs<'a> {
    mode: &'a str,
}

#[derive(Serialize)]
struct HomeArgs<'a> {
    home: &'a str,
}

#[derive(Serialize)]
struct QuestArgs<'a> {
    quest: Option<&'a str>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DelayArgs<'a> {
    delay_seconds: u32,
    sound: Option<&'a str>,
    volume: f32,
}

#[derive(Serialize)]
struct SoundArgs<'a> {
    path: &'a str,
    volume: f32,
    preview: bool,
}

#[derive(Deserialize)]
struct Played {
    played: bool,
}

#[derive(Deserialize)]
struct Picked {
    path: Option<String>,
}

#[derive(Deserialize)]
struct Empty {}

#[derive(Serialize)]
struct PlaceArgs<'a> {
    ssid: &'a str,
    tag: Option<&'a str>,
}

#[derive(Serialize)]
struct TagArgs<'a> {
    address: &'a str,
    tag: Option<&'a str>,
}

impl<R: Runtime> Phone<R> {
    pub fn status(&self) -> Result<Status> {
        Ok(self.0.run_mobile_plugin("status", ())?)
    }
    /// Shows Health Connect's permission screen (read steps, and read in the background where
    /// Health Connect supports it).
    pub fn request_permission(&self) -> Result<Granted> {
        Ok(self.0.run_mobile_plugin("requestPermission", ())?)
    }
    /// Steps, screen time and calls for the last `days` local days, today included, from
    /// whatever access is granted.
    pub fn daily_data(&self, days: u32) -> Result<DailyData> {
        Ok(self.0.run_mobile_plugin("dailyData", DaysArgs { days })?)
    }
    /// Apps used in the last week, most used first (needs usage access).
    pub fn recent_apps(&self) -> Result<Vec<RecentApp>> {
        let r: RecentApps = self.0.run_mobile_plugin("recentApps", ())?;
        Ok(r.apps)
    }
    pub fn access_status(&self) -> Result<AccessStatus> {
        Ok(self.0.run_mobile_plugin("accessStatus", ())?)
    }
    /// Opens the system "Usage access" screen and reports the setting on return.
    pub fn request_usage(&self) -> Result<Granted> {
        Ok(self.0.run_mobile_plugin("requestUsage", ())?)
    }
    /// Asks for read access to the call log.
    pub fn request_call_log(&self) -> Result<Granted> {
        Ok(self.0.run_mobile_plugin("requestCallLog", ())?)
    }
    /// Asks for read access to photos (Android 13+: "Photos and videos"; older: storage).
    pub fn request_photos(&self) -> Result<Granted> {
        Ok(self.0.run_mobile_plugin("requestPhotos", ())?)
    }
    /// Asks for "Nearby devices" (Android 12+), to list paired Bluetooth devices.
    pub fn request_bluetooth(&self) -> Result<Granted> {
        Ok(self.0.run_mobile_plugin("requestBluetooth", ())?)
    }
    /// Paired Bluetooth devices with their tags (empty without access).
    pub fn paired_devices(&self) -> Result<Vec<PairedDevice>> {
        let r: PairedDevices = self.0.run_mobile_plugin("pairedDevices", ())?;
        Ok(r.devices)
    }
    /// Tags a paired device (`None` stops tracking it).
    pub fn set_device_tag(&self, address: &str, tag: Option<&str>) -> Result<()> {
        let _: Empty = self.0.run_mobile_plugin("setDeviceTag", TagArgs { address, tag })?;
        Ok(())
    }
    /// Asks for precise location, or once that's in, "Allow all the time" (to read the Wi-Fi
    /// network's name while rpg is closed).
    pub fn request_location(&self) -> Result<LocationGranted> {
        Ok(self.0.run_mobile_plugin("requestLocation", ())?)
    }
    /// Asks for physical activity (Android 10+), for walks, runs, rides and drives.
    pub fn request_motion(&self) -> Result<Granted> {
        Ok(self.0.run_mobile_plugin("requestMotion", ())?)
    }
    /// Tagged Wi-Fi networks, and the connected one.
    pub fn places(&self) -> Result<Places> {
        Ok(self.0.run_mobile_plugin("places", ())?)
    }
    /// Tags a Wi-Fi network as a place (`None` stops tracking it).
    pub fn set_place_tag(&self, ssid: &str, tag: Option<&str>) -> Result<()> {
        let _: Empty = self.0.run_mobile_plugin("setPlaceTag", PlaceArgs { ssid, tag })?;
        Ok(())
    }
    /// Debug builds only: writes a manual steps record across `date`.
    pub fn insert_test_steps(&self, date: &str, steps: u64) -> Result<()> {
        let _: Empty = self.0.run_mobile_plugin("insertTestSteps", InsertArgs { date, steps })?;
        Ok(())
    }
    /// Debug builds: a 5.2 km test run on `date`.
    pub fn insert_test_workout(&self, date: &str) -> Result<()> {
        let _: Empty = self.0.run_mobile_plugin("insertTestWorkout", InsertArgs { date, steps: 0 })?;
        Ok(())
    }
    pub fn banner_status(&self) -> Result<BannerStatus> {
        Ok(self.0.run_mobile_plugin("bannerStatus", ())?)
    }
    /// Opens the system "Display over other apps" screen and reports the setting on return.
    pub fn request_overlay(&self) -> Result<Granted> {
        Ok(self.0.run_mobile_plugin("requestOverlay", ())?)
    }
    /// Asks for the notification permission (Android 13+).
    pub fn request_notifications(&self) -> Result<Granted> {
        Ok(self.0.run_mobile_plugin("requestNotifications", ())?)
    }
    /// `scheduled` or `service`; saved, and applied right away.
    pub fn set_background_mode(&self, mode: &str) -> Result<()> {
        let _: Empty = self.0.run_mobile_plugin("setBackgroundMode", ModeArgs { mode })?;
        Ok(())
    }
    /// Saves `home` (the app's data folder, for background sync), schedules the background job
    /// (idempotent) and starts the service when that mode is on.
    pub fn start_background(&self, home: &str) -> Result<()> {
        let _: Empty = self.0.run_mobile_plugin("startBackground", HomeArgs { home })?;
        Ok(())
    }
    /// Queues a sample unlock and presents it after `delay_seconds`, through the same path as a
    /// real one (so it waits for an unlocked screen).
    pub fn test_banner(&self, delay_seconds: u32, sound: Option<&str>, volume: f32) -> Result<()> {
        let _: Empty = self.0.run_mobile_plugin("testBanner", DelayArgs { delay_seconds, sound, volume })?;
        Ok(())
    }
    /// A banner's buzz and sound (`preview` false; an empty `path` just buzzes), as the ringer and
    /// Do Not Disturb allow; or a preview of `path` at `volume` (0 to 1), which always plays.
    pub fn play_sound(&self, path: &str, volume: f32, preview: bool) -> Result<bool> {
        let r: Played = self.0.run_mobile_plugin("playSound", SoundArgs { path, volume, preview })?;
        Ok(r.played)
    }
    /// Removes the quest offer notification (the offer was answered in the app).
    pub fn cancel_offer(&self) -> Result<()> {
        let _: Empty = self.0.run_mobile_plugin("cancelOffer", ())?;
        Ok(())
    }
    /// Shows the quest under way (`ActiveQuest` as JSON) in its ongoing notification, or
    /// removes that notification when `quest` is `None`.
    pub fn show_quest(&self, quest: Option<&str>) -> Result<()> {
        let _: Empty = self.0.run_mobile_plugin("showQuest", QuestArgs { quest })?;
        Ok(())
    }
    /// Lets the player pick an audio file; returns a copy of it in the app's cache, or `None`
    /// when they backed out.
    pub fn pick_sound(&self) -> Result<Option<String>> {
        let r: Picked = self.0.run_mobile_plugin("pickSound", ())?;
        Ok(r.path)
    }
}
