//! The rpg mobile app's Android side, written in Kotlin (`android/`):
//! - Health Connect: availability, permissions and daily step totals.
//! - Background sync: a WorkManager job, or an always-on service that also syncs on unlock.
//!   Either one runs the engine through `rpg_mobile_lib`'s JNI entry point, not through Tauri.
//! - Unlock banners: drawn over other apps once the phone is unlocked, or posted as
//!   notifications when drawing over apps isn't allowed.
//!
//! On desktop every call returns [`Error::Unsupported`] (or an "unavailable" status).
use serde::{Deserialize, Serialize};
use tauri::{
    plugin::{Builder, TauriPlugin},
    Manager, Runtime,
};

#[cfg(desktop)]
mod desktop;
#[cfg(mobile)]
mod mobile;

#[cfg(desktop)]
pub use desktop::Phone;
#[cfg(mobile)]
pub use mobile::Phone;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("only available on Android")]
    Unsupported,
    #[cfg(mobile)]
    #[error(transparent)]
    PluginInvoke(#[from] tauri::plugin::mobile::PluginInvokeError),
}

impl Serialize for Error {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_string())
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// Whether Health Connect can be used and what the app may read.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub available: bool,
    /// `available`, `unavailable` or `update_required` (the Health Connect app needs installing or updating).
    pub sdk_status: String,
    pub granted: bool,
    /// Health Connect lets this app read while it isn't on screen (needed by background sync).
    pub background_granted: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Granted {
    pub granted: bool,
}

/// One local day's step total.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DaySteps {
    /// `YYYY-MM-DD`, in the phone's time zone.
    pub date: String,
    pub steps: u64,
    /// The zone's UTC offset on that day, in seconds.
    pub offset_seconds: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DailySteps {
    /// Today's date in the phone's time zone. Its entry in `days`, if any, is still growing.
    pub today: String,
    /// Days with any steps, oldest first. Days without data are left out.
    pub days: Vec<DaySteps>,
}

/// How unlock banners reach the player, and how background sync runs.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BannerStatus {
    /// "Display over other apps" is allowed, so banners are drawn over whatever is on screen.
    pub overlay: bool,
    /// Notifications are allowed (the fallback when `overlay` is off).
    pub notifications: bool,
    /// `scheduled` (a WorkManager job every ~15 minutes) or `service` (always on, shows banners
    /// the moment the phone is unlocked, with a permanent notification).
    pub mode: String,
}

pub trait PhoneExt<R: Runtime> {
    fn phone(&self) -> &Phone<R>;
}

impl<R: Runtime, T: Manager<R>> PhoneExt<R> for T {
    fn phone(&self) -> &Phone<R> {
        self.state::<Phone<R>>().inner()
    }
}

pub fn init<R: Runtime>() -> TauriPlugin<R> {
    Builder::new("phone")
        .setup(|app, api| {
            #[cfg(mobile)]
            let phone = mobile::init(app, api)?;
            #[cfg(desktop)]
            let phone = desktop::init(app, api)?;
            app.manage(phone);
            Ok(())
        })
        .build()
}
