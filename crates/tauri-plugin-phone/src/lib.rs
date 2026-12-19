//! The rpg mobile app's Android side, written in Kotlin (`android/`):
//! - Health Connect: availability, permissions, daily step totals, sleep and workouts.
//! - Usage access and the call log: daily screen time, unlocks and call time.
//! - Photos: when camera photos were taken (never the images).
//! - Bluetooth: how long devices the player tagged (car, headphones, ...) were connected.
//! - Wi-Fi: time on networks the player tagged as places (home, work, ...).
//! - Battery: each day's lowest charge and how often it was plugged in.
//! - Motion: walks, runs, rides and drives, from Android's activity recognition.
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
    /// Sleep sessions can be read.
    #[serde(default)]
    pub sleep_granted: bool,
    /// Workouts (exercise sessions) can be read.
    #[serde(default)]
    pub exercise_granted: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Granted {
    pub granted: bool,
}

/// Location access: `granted` (precise, while rpg is open) and `background` ("Allow all the time").
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocationGranted {
    pub granted: bool,
    pub background: bool,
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

/// One local day of screen use, from Android's usage stats. Per-app detail is only passed
/// along to be totalled: rpg stores the day's totals, never which apps were used.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct DayScreen {
    pub date: String,
    pub offset_seconds: i32,
    /// Times the lock screen was dismissed. Left out where Android doesn't report it (before
    /// Android 9, or with no lock screen).
    pub unlocks: Option<u64>,
    /// Bytes the phone sent and received over Wi-Fi and mobile data that day (network stats,
    /// under usage access). Left out where Android doesn't report them.
    #[serde(default)]
    pub wifi_bytes: Option<u64>,
    #[serde(default)]
    pub mobile_bytes: Option<u64>,
    /// Apps in the foreground that day, the home screen and system UI not counted.
    #[serde(default)]
    pub apps: Vec<AppUse>,
}

/// One app's use on one day.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct AppUse {
    /// The package name (`com.google.android.youtube`).
    pub id: String,
    /// The category the app declares: `social`, `game`, `video`, `audio`, `image`, `news`,
    /// `maps`, `productivity`, `accessibility` or `other`.
    pub category: String,
    /// Time in the foreground.
    pub millis: u64,
    /// When its first use began and its last ended, in hours after local midnight (`7.5` is 07:30).
    pub first_use: f64,
    pub last_use: f64,
}

/// One night's main sleep (its longest session), dated the morning it ended.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct DaySleep {
    /// The local date it ended.
    pub date: String,
    pub offset_seconds: i32,
    /// Time asleep: the session minus its awake and out-of-bed stages.
    pub sleep_minutes: u64,
    /// When it began, in hours after the previous midnight (23:30 is 23.5, 00:30 is 24.5).
    pub bedtime: f64,
    /// When it ended, in hours after midnight.
    pub wake: f64,
    /// Only when the source records sleep stages.
    pub deep_minutes: Option<u64>,
    pub rem_minutes: Option<u64>,
}

/// One local day of phone calls, from the call log.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct DayCalls {
    pub date: String,
    pub offset_seconds: i32,
    /// Calls that connected, either way.
    pub calls: u64,
    /// Their total length, rounded to the minute.
    pub call_minutes: u64,
    pub missed: u64,
}

/// One call that connected (from the call log). Only its timing: no number or name.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct CallEnded {
    /// The call log's row id, so a call is recorded once.
    pub id: String,
    /// The local date it ended.
    pub date: String,
    pub offset_seconds: i32,
    pub end_millis: i64,
    pub seconds: u64,
    /// `incoming` or `outgoing`.
    pub direction: String,
}

/// One local day photos were read for (rpg-mobile counts its photos from `photo_log`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct DayPhotos {
    pub date: String,
    pub offset_seconds: i32,
}

/// One photo file from the camera. Only when it was taken: never the image, its place or name.
/// A burst is many of these; rpg-mobile groups them into shots.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct PhotoTaken {
    /// The photo library's row id, so a photo is recorded once.
    pub id: String,
    /// The local date it was taken.
    pub date: String,
    pub offset_seconds: i32,
    pub taken_millis: i64,
}

/// One workout (an exercise session in Health Connect). Only its type, timing and distance:
/// never its title, route or heart rate.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct WorkoutDone {
    /// Health Connect's record id, so a workout is recorded once.
    pub id: String,
    /// The local date it ended.
    pub date: String,
    pub offset_seconds: i32,
    pub start_millis: i64,
    pub end_millis: i64,
    pub minutes: u64,
    /// `running`, `cycling`, `walking`, `hiking`, `swimming`, `strength`, `yoga`, `pilates`,
    /// `stretching`, `dancing`, `rowing`, `elliptical`, `hiit`, `stairs`, `climbing`, `skiing`,
    /// `snowboarding`, `martial_arts`, `racket`, `team_sport`, `golf` or `other`.
    pub workout: String,
    /// Only when distance can be read and the session recorded some.
    pub distance_meters: Option<u64>,
}

/// One stretch a tagged Bluetooth device was connected. Only its tag and timing: never the
/// device's name or address.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct DeviceSession {
    /// The tag and when it connected, so a session is recorded once.
    pub id: String,
    /// The local date it disconnected.
    pub date: String,
    pub offset_seconds: i32,
    pub start_millis: i64,
    pub end_millis: i64,
    pub minutes: u64,
    /// The player's tag: `car`, `headphones`, `speaker`, `watch` or `other`.
    pub device: String,
}

/// One stay on a Wi-Fi network the player tagged as a place. Only its tag and timing: never the
/// network's name or the phone's location.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct Visit {
    /// The tag and when it began, so a visit is recorded once.
    pub id: String,
    /// The local date it began.
    pub date: String,
    pub offset_seconds: i32,
    pub start_millis: i64,
    pub end_millis: i64,
    pub minutes: u64,
    /// The player's tag: `home`, `work`, `gym`, `school` or `other`.
    pub place: String,
}

/// One stretch of walking, running, cycling or driving, from Android's activity recognition.
/// Only the kind and timing: never where.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct Move {
    /// The kind and when it began, so a stretch is recorded once.
    pub id: String,
    /// The local date it ended.
    pub date: String,
    pub offset_seconds: i32,
    pub start_millis: i64,
    pub end_millis: i64,
    pub minutes: u64,
    /// `walking`, `running`, `cycling` or `driving`.
    pub motion: String,
}

/// A tagged Wi-Fi network, for Settings.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct Place {
    pub ssid: String,
    pub tag: String,
}

/// Tagged networks, and the one connected now (when Android shows its name).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Places {
    pub current: Option<String>,
    pub places: Vec<Place>,
}

/// One local day of battery samples (taken at each sync and when charging starts).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct DayBattery {
    pub date: String,
    pub offset_seconds: i32,
    /// Lowest and highest charge seen, in percent.
    pub min: u32,
    pub max: u32,
    /// Times it was seen plugged in after being seen unplugged.
    pub charges: u32,
    /// How much of the day the samples span: below a full day, the lowest charge and the
    /// charges are only what was seen.
    pub hours: f64,
}

/// A paired Bluetooth device, for tagging in Settings.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct PairedDevice {
    pub address: String,
    pub name: String,
    pub tag: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PairedDevices {
    pub devices: Vec<PairedDevice>,
}

/// A stretch with the screen off, counted over waking hours (07:00 to 23:00) only. Stretches
/// with the phone switched off or dead aren't breaks.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct PhoneBreak {
    /// The local date it ended.
    pub date: String,
    pub offset_seconds: i32,
    pub start_millis: i64,
    pub end_millis: i64,
    pub minutes: u64,
}

/// One night of phone use, 04:00 to 04:00, by app (rpg-mobile applies the ignore list and
/// stores only the totals). Left out for a night the phone was switched off.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct NightUse {
    /// The evening it began.
    pub date: String,
    pub offset_seconds: i32,
    /// The 04:00 that ended it.
    pub at_millis: i64,
    #[serde(default)]
    pub apps: Vec<NightApp>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct NightApp {
    pub id: String,
    /// Use from 23:00 to 04:00.
    pub late_millis: u64,
    /// When its last use that night ended, in hours after the evening's midnight (00:30 is 24.5).
    pub last_use: f64,
}

/// A day's first unlock after 4 am. Left out for a morning the phone spent switched off.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct Morning {
    pub date: String,
    pub offset_seconds: i32,
    pub at_millis: i64,
    /// Hours after midnight.
    pub first_pickup: f64,
}

/// Everything the phone could read, by local day. Each list is empty when its access isn't
/// granted.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct DailyData {
    /// Today's date in the phone's time zone. Today's entries are still growing.
    pub today: String,
    /// Days with any steps, oldest first.
    #[serde(default)]
    pub steps: Vec<DaySteps>,
    /// Days fully covered by usage history (it only goes back about a week), oldest first,
    /// plus today.
    #[serde(default)]
    pub screen: Vec<DayScreen>,
    /// Every day in the range, oldest first, including days without calls.
    #[serde(default)]
    pub calls: Vec<DayCalls>,
    /// Nights that have ended, by the morning they ended, oldest first (today's included once
    /// you're up).
    #[serde(default)]
    pub sleep: Vec<DaySleep>,
    /// Calls that connected, oldest first (call log access).
    #[serde(default)]
    pub call_log: Vec<CallEnded>,
    /// Screen-off stretches of an hour or more, oldest first (usage access).
    #[serde(default)]
    pub breaks: Vec<PhoneBreak>,
    /// Each day's first pickup, oldest first (usage access).
    #[serde(default)]
    pub mornings: Vec<Morning>,
    /// Nights that have ended, oldest first (usage access).
    #[serde(default)]
    pub nights: Vec<NightUse>,
    /// The night under way, so far (`at_millis` is the 04:00 that will end it).
    #[serde(default)]
    pub tonight: Option<NightUse>,
    /// Every day in the range, oldest first, including days without photos (photo access).
    #[serde(default)]
    pub photos: Vec<DayPhotos>,
    /// Camera photo files, oldest first (photo access).
    #[serde(default)]
    pub photo_log: Vec<PhotoTaken>,
    /// Workouts that have ended, oldest first (Health Connect).
    #[serde(default)]
    pub workouts: Vec<WorkoutDone>,
    /// Finished connections of tagged Bluetooth devices, oldest first.
    #[serde(default)]
    pub devices: Vec<DeviceSession>,
    /// Finished visits to tagged Wi-Fi places, oldest first.
    #[serde(default)]
    pub visits: Vec<Visit>,
    /// Days with battery samples, oldest first, today included.
    #[serde(default)]
    pub battery: Vec<DayBattery>,
    /// Finished stretches of moving, oldest first (motion access).
    #[serde(default)]
    pub moves: Vec<Move>,
}

/// An app used in the last week (from usage stats), for the settings screen.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct RecentApp {
    pub id: String,
    pub label: String,
    /// The category the app declares.
    pub category: String,
    pub minutes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RecentApps {
    pub apps: Vec<RecentApp>,
}

/// Usage access, call log access and photo access.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccessStatus {
    pub usage: bool,
    pub call_log: bool,
    /// Every photo can be read. Android 14's "Select photos" (only some) doesn't count.
    #[serde(default)]
    pub photos: bool,
    /// Only some photos were allowed (Android 14+ "Select photos").
    #[serde(default)]
    pub photos_partial: bool,
    /// Paired Bluetooth devices can be read ("Nearby devices" on Android 12+).
    #[serde(default)]
    pub bluetooth: bool,
    /// Precise location, which Android requires to show the Wi-Fi network's name.
    #[serde(default)]
    pub location: bool,
    /// "Allow all the time", so the name is readable while rpg is closed.
    #[serde(default)]
    pub background_location: bool,
    /// The phone's location switch is on (names are hidden while it's off).
    #[serde(default)]
    pub location_on: bool,
    /// Physical activity (Android 10+), for walks, runs, rides and drives.
    #[serde(default)]
    pub motion: bool,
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
