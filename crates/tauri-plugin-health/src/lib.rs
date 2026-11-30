//! Android Health Connect access for the rpg mobile app: availability, the read-steps
//! permission, and daily step totals. On desktop every call returns [`Error::Unsupported`].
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
pub use desktop::Health;
#[cfg(mobile)]
pub use mobile::Health;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Health Connect is only available on Android")]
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

/// Whether Health Connect can be used and whether the app may read steps.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub available: bool,
    /// `available`, `unavailable` or `update_required` (the Health Connect app needs installing or updating).
    pub sdk_status: String,
    pub granted: bool,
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

pub trait HealthExt<R: Runtime> {
    fn health(&self) -> &Health<R>;
}

impl<R: Runtime, T: Manager<R>> HealthExt<R> for T {
    fn health(&self) -> &Health<R> {
        self.state::<Health<R>>().inner()
    }
}

pub fn init<R: Runtime>() -> TauriPlugin<R> {
    Builder::new("health")
        .setup(|app, api| {
            #[cfg(mobile)]
            let health = mobile::init(app, api)?;
            #[cfg(desktop)]
            let health = desktop::init(app, api)?;
            app.manage(health);
            Ok(())
        })
        .build()
}
