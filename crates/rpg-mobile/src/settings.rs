//! Phone settings (`config/phone.toml`): apps left out of screen time, and category overrides.
//! They turn a day's per-app use into the totals a `screen_daily` event stores.
use anyhow::{Context, Result};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use tauri_plugin_phone::{DayScreen, NightUse};

pub const FILE: &str = "phone.toml";
const DEFAULT: &str = include_str!("../phone.default.toml");

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    /// App ids whose time isn't screen time.
    pub ignore: BTreeSet<String>,
    /// App id to the category its time counts toward.
    pub categories: BTreeMap<String, String>,
}

/// A day's screen totals after settings are applied.
#[derive(Debug, Default, PartialEq)]
pub struct ScreenSummary {
    pub screen_minutes: u64,
    pub first_use: Option<f64>,
    pub last_use: Option<f64>,
    /// Minutes per category; categories that round to 0 are left out.
    pub categories: BTreeMap<String, u64>,
}

fn minutes(ms: u64) -> u64 {
    (ms + 30_000) / 60_000
}

impl Settings {
    /// The shipped defaults.
    pub fn builtin() -> Settings {
        toml::from_str(DEFAULT).expect("phone.default.toml parses")
    }

    /// Reads `path`, writing the defaults there first when it's missing.
    pub fn load(path: &Path) -> Result<Settings> {
        if !path.exists() {
            std::fs::write(path, DEFAULT).with_context(|| format!("writing {}", path.display()))?;
        }
        let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        toml::from_str(&text).with_context(|| format!("{}", path.display()))
    }

    /// Set how app `id` counts in the file at `path`: `category` replaces the one it declares
    /// (`None` drops the override) and `ignored` leaves it out of screen time. Comments and
    /// the rest of the file are kept. Returns the new settings.
    pub fn set_app(path: &Path, id: &str, category: Option<&str>, ignored: bool) -> Result<Settings> {
        let ok_id = !id.is_empty() && id.len() <= 255 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_');
        anyhow::ensure!(ok_id, "bad app id `{id}`");
        if let Some(c) = category {
            let ok = !c.is_empty() && c.len() <= 32 && c.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
            anyhow::ensure!(ok, "bad category `{c}` (lowercase letters, digits and _)");
        }
        let text = if path.exists() { std::fs::read_to_string(path)? } else { DEFAULT.to_string() };
        let mut doc: toml_edit::DocumentMut = text.parse().with_context(|| format!("{}", path.display()))?;

        if !doc.contains_key("ignore") {
            doc.insert("ignore", toml_edit::value(toml_edit::Array::new()));
        }
        let ignore = doc["ignore"].as_array_mut().context("`ignore` is not a list")?;
        let at = ignore.iter().position(|v| v.as_str() == Some(id));
        match (at, ignored) {
            (None, true) => ignore.push(id),
            (Some(i), false) => {
                ignore.remove(i);
            }
            _ => {}
        }

        if !doc.contains_key("categories") {
            doc.insert("categories", toml_edit::Item::Table(toml_edit::Table::new()));
        }
        let cats = doc["categories"].as_table_mut().context("`categories` is not a table")?;
        match category {
            Some(c) => {
                cats.insert(id, toml_edit::value(c));
            }
            None => {
                cats.remove(id);
            }
        }

        let out = doc.to_string();
        let settings: Settings = toml::from_str(&out).with_context(|| format!("{}", path.display()))?;
        rpg_core::config_edit::write_atomic(path, &out).with_context(|| format!("writing {}", path.display()))?;
        Ok(settings)
    }

    /// A night's late use (whole minutes, rounded up) and last use, leaving out ignored apps.
    pub fn summarize_night(&self, night: &NightUse) -> (u64, Option<f64>) {
        let apps = night.apps.iter().filter(|a| !self.ignore.contains(&a.id));
        let (late, last) = apps.fold((0, None::<f64>), |(late, last), a| (late + a.late_millis, Some(last.map_or(a.last_use, |l| l.max(a.last_use)))));
        // Rounded up: a 20-second check at midnight is still use.
        (late.div_ceil(60_000), last)
    }

    pub fn summarize(&self, day: &DayScreen) -> ScreenSummary {
        let mut total = 0;
        let mut by_cat: BTreeMap<&str, u64> = BTreeMap::new();
        let (mut first, mut last): (Option<f64>, Option<f64>) = (None, None);
        for app in day.apps.iter().filter(|a| !self.ignore.contains(&a.id)) {
            total += app.millis;
            let cat = self.categories.get(&app.id).unwrap_or(&app.category);
            *by_cat.entry(cat).or_default() += app.millis;
            first = Some(first.map_or(app.first_use, |f| f.min(app.first_use)));
            last = Some(last.map_or(app.last_use, |l| l.max(app.last_use)));
        }
        ScreenSummary {
            screen_minutes: minutes(total),
            first_use: first,
            last_use: last,
            categories: by_cat
                .into_iter()
                .map(|(c, ms)| (c.to_string(), minutes(ms)))
                .filter(|(_, m)| *m > 0)
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tauri_plugin_phone::AppUse;

    fn app(id: &str, category: &str, minutes: u64, first_use: f64, last_use: f64) -> AppUse {
        AppUse { id: id.into(), category: category.into(), millis: minutes * 60_000, first_use, last_use }
    }

    fn day(apps: Vec<AppUse>) -> DayScreen {
        DayScreen { date: "2026-11-29".into(), offset_seconds: 0, unlocks: Some(10), apps, ..DayScreen::default() }
    }

    #[test]
    fn ignored_apps_and_overrides() {
        let s = Settings::builtin();
        let sum = s.summarize(&day(vec![
            app("com.google.android.apps.dreamliner", "other", 300, 0.5, 23.9),
            app("com.reddit.frontpage", "news", 20, 8.0, 9.0),
            app("com.discord", "social", 15, 12.0, 22.5),
            app("com.chess", "game", 40, 7.5, 21.0),
        ]));
        assert_eq!(sum.screen_minutes, 75, "Pixel Stand isn't screen time");
        assert_eq!((sum.first_use, sum.last_use), (Some(7.5), Some(22.5)), "nor does it set first or last use");
        let want: BTreeMap<String, u64> =
            [("game", 40), ("messaging", 15), ("scroll", 20)].into_iter().map(|(c, m)| (c.to_string(), m)).collect();
        assert_eq!(sum.categories, want);
    }

    #[test]
    fn any_late_use_counts_as_a_minute() {
        let night = |late_millis| NightUse {
            date: "2026-11-29".into(),
            offset_seconds: 0,
            at_millis: 0,
            apps: vec![tauri_plugin_phone::NightApp { id: "com.chess".into(), late_millis, last_use: 23.5 }],
        };
        let s = Settings::builtin();
        assert_eq!(s.summarize_night(&night(20_000)), (1, Some(23.5)));
        assert_eq!(s.summarize_night(&night(0)).0, 0);
        assert_eq!(s.summarize_night(&night(61_000)).0, 2);
    }

    #[test]
    fn a_day_without_use() {
        let sum = Settings::builtin().summarize(&day(vec![]));
        assert_eq!(sum, ScreenSummary::default());
    }

    #[test]
    fn set_app_edits_in_place_and_keeps_comments() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        Settings::load(&path).unwrap();
        let s = Settings::set_app(&path, "com.chess", Some("scroll"), true).unwrap();
        assert_eq!(s.categories["com.chess"], "scroll");
        assert!(s.ignore.contains("com.chess"));
        let s = Settings::set_app(&path, "com.reddit.frontpage", None, false).unwrap();
        assert!(!s.categories.contains_key("com.reddit.frontpage"));
        let s = Settings::set_app(&path, "com.chess", None, false).unwrap();
        assert!(!s.ignore.contains("com.chess") && !s.categories.contains_key("com.chess"));
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("# Pixel Stand charging screen"), "comments kept");
        assert_eq!(Settings::load(&path).unwrap().categories, s.categories);
        assert!(Settings::set_app(&path, "bad id", None, false).is_err());
        assert!(Settings::set_app(&path, "com.chess", Some("Not OK"), false).is_err());
    }

    #[test]
    fn load_writes_defaults_once_and_keeps_edits() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        let s = Settings::load(&path).unwrap();
        assert_eq!(s.categories["com.reddit.frontpage"], "scroll");
        std::fs::write(&path, "ignore = [\"com.example\"]\n").unwrap();
        let s = Settings::load(&path).unwrap();
        assert!(s.ignore.contains("com.example") && s.categories.is_empty());
        std::fs::write(&path, "nope = 1\n").unwrap();
        assert!(Settings::load(&path).is_err());
    }
}
