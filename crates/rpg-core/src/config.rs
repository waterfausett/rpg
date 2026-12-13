use crate::event::normalize_repo;
use crate::rules::{Announce, Tier};
use anyhow::{Context, Result};
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use serde::Deserialize;
use std::collections::HashMap;
use std::path::Path;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Config {
    pub xp: XpConfig,
    pub levels: LevelConfig,
    pub skill_levels: SkillLevelConfig,
    pub github: GithubConfig,
    pub llm: LlmConfig,
    pub sound: SoundConfig,
    pub site: SiteConfig,
    pub paths: PathFilter,
    pub updates: UpdatesConfig,
    pub announce: AnnounceConfig,
    pub quests: QuestsConfig,
    pub profile: ProfileConfig,
    pub loot: LootConfig,
}

/// Chance (0.0 to 1.0) of a loot box drop, per tier.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TierChances {
    pub bronze: f64,
    pub silver: f64,
    pub gold: f64,
    pub platinum: f64,
    pub legendary: f64,
    pub celestial: f64,
}

impl TierChances {
    pub fn get(&self, t: Tier) -> f64 {
        match t {
            Tier::Bronze => self.bronze,
            Tier::Silver => self.silver,
            Tier::Gold => self.gold,
            Tier::Platinum => self.platinum,
            Tier::Legendary => self.legendary,
            Tier::Celestial => self.celestial,
        }
    }

    fn all(&self) -> [f64; 6] {
        [self.bronze, self.silver, self.gold, self.platinum, self.legendary, self.celestial]
    }
}

/// Loot boxes, items and charms. `enabled = false` stops drops; what you own stays usable.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, try_from = "RawLootConfig")]
pub struct LootConfig {
    pub enabled: bool,
    pub achievement_drop: TierChances,
    pub quest_drop: TierChances,
    /// Character levels at which each charm slot opens (at most 5 count).
    pub slot_levels: Vec<u32>,
}

/// `[loot]` as written: tiers left out of a chance table keep their defaults.
#[derive(Default, Deserialize)]
#[serde(default)]
struct RawLootConfig {
    enabled: Option<bool>,
    achievement_drop: RawChances,
    quest_drop: RawChances,
    slot_levels: Option<Vec<u32>>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RawChances {
    bronze: Option<f64>,
    silver: Option<f64>,
    gold: Option<f64>,
    platinum: Option<f64>,
    legendary: Option<f64>,
    celestial: Option<f64>,
}

impl RawChances {
    fn over(&self, d: TierChances) -> TierChances {
        TierChances {
            bronze: self.bronze.unwrap_or(d.bronze),
            silver: self.silver.unwrap_or(d.silver),
            gold: self.gold.unwrap_or(d.gold),
            platinum: self.platinum.unwrap_or(d.platinum),
            legendary: self.legendary.unwrap_or(d.legendary),
            celestial: self.celestial.unwrap_or(d.celestial),
        }
    }
}

impl TryFrom<RawLootConfig> for LootConfig {
    type Error = String;
    fn try_from(r: RawLootConfig) -> Result<Self, String> {
        let d = LootConfig::default();
        let achievement_drop = r.achievement_drop.over(d.achievement_drop);
        let quest_drop = r.quest_drop.over(d.quest_drop);
        for (name, c) in [("achievement_drop", &achievement_drop), ("quest_drop", &quest_drop)] {
            if c.all().iter().any(|p| !(0.0..=1.0).contains(p)) {
                return Err(format!("`loot.{name}` chances must be between 0 and 1"));
            }
        }
        let slot_levels = r.slot_levels.unwrap_or(d.slot_levels);
        if slot_levels.first() != Some(&1) || slot_levels.windows(2).any(|w| w[0] >= w[1]) {
            return Err("`loot.slot_levels` must start at 1 and strictly increase".into());
        }
        Ok(LootConfig { enabled: r.enabled.unwrap_or(d.enabled), achievement_drop, quest_drop, slot_levels })
    }
}

impl Default for LootConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            achievement_drop: TierChances { bronze: 0.10, silver: 0.20, gold: 0.35, platinum: 0.55, legendary: 0.80, celestial: 1.0 },
            quest_drop: TierChances { bronze: 0.40, silver: 0.50, gold: 0.60, platinum: 0.75, legendary: 0.90, celestial: 1.0 },
            slot_levels: vec![1, 5, 10, 20, 35],
        }
    }
}

impl LootConfig {
    /// Charm slots open at `level`: how many `slot_levels` are at or below it, at most 5.
    pub fn slots_for_level(&self, level: u32) -> u32 {
        (self.slot_levels.iter().filter(|&&l| l <= level).count() as u32).min(5)
    }
}

/// Who the character is. An empty `name` shows as "you".
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct ProfileConfig {
    pub name: String,
}

impl ProfileConfig {
    /// The name to show, or `None` when unset (blank counts as unset).
    pub fn display_name(&self) -> Option<&str> {
        Some(self.name.trim()).filter(|n| !n.is_empty())
    }
}

/// Timed quests. `enabled = false` turns the feature off (an active quest ends quietly).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default)]
pub struct QuestsConfig {
    pub enabled: bool,
    /// How long an offer waits for Accept.
    pub offer_seconds: u64,
    /// Passes (or ignored offers) in a row that break the chain.
    pub max_passes: u32,
    /// Multiplier gained per completion.
    pub chain_step: f64,
    pub chain_max: f64,
    /// Minimum time between any two offers.
    pub min_gap_minutes: u64,
}

impl Default for QuestsConfig {
    fn default() -> Self {
        Self { enabled: true, offer_seconds: 60, max_passes: 3, chain_step: 0.5, chain_max: 5.0, min_gap_minutes: 30 }
    }
}

/// How an unlock of each tier is announced when its rule doesn't say: a banner or just a toast.
/// `all`, when set, overrides every rule, step and tier setting (and `first_banner`).
/// `first_banner` makes an achievement's first-ever unlock a banner.
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct AnnounceConfig {
    pub all: Option<Announce>,
    pub first_banner: bool,
    /// Do not disturb: suppress unlock announcements. Set from the tray.
    pub dnd: bool,
    pub bronze: Announce,
    pub silver: Announce,
    pub gold: Announce,
    pub platinum: Announce,
    pub legendary: Announce,
    pub celestial: Announce,
}

impl Default for AnnounceConfig {
    fn default() -> Self {
        Self { all: None, first_banner: true, dnd: false, bronze: Announce::Toast, silver: Announce::Banner, gold: Announce::Banner, platinum: Announce::Banner, legendary: Announce::Banner, celestial: Announce::Banner }
    }
}

impl AnnounceConfig {
    pub fn for_tier(&self, tier: Tier) -> Announce {
        match tier {
            Tier::Bronze => self.bronze,
            Tier::Silver => self.silver,
            Tier::Gold => self.gold,
            Tier::Platinum => self.platinum,
            Tier::Legendary => self.legendary,
            Tier::Celestial => self.celestial,
        }
    }
}

/// Background checks for a new release. The tray's "Check for updates" works either way.
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct UpdatesConfig {
    /// Hours between automatic checks (the first runs shortly after startup); 0 turns them off.
    pub check_hours: u64,
}

impl Default for UpdatesConfig {
    fn default() -> Self {
        Self { check_hours: 6 }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct XpConfig {
    pub commit: u64,
    pub push: u64,
    pub pr_opened: u64,
    pub pr_merged: u64,
    pub review: u64,
    pub claude_session: u64,
}

impl Default for XpConfig {
    fn default() -> Self {
        Self { commit: 10, push: 25, pr_opened: 50, pr_merged: 100, review: 40, claude_session: 15 }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct LevelConfig {
    pub base: f64,
    pub exponent: f64,
}

impl Default for LevelConfig {
    fn default() -> Self {
        Self { base: 1000.0, exponent: 1.5 }
    }
}

/// The level curve for skills: same shape as `levels`, but a lower base so skills level faster.
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct SkillLevelConfig {
    pub base: f64,
    pub exponent: f64,
}

impl Default for SkillLevelConfig {
    fn default() -> Self {
        Self { base: 100.0, exponent: 1.5 }
    }
}

impl SkillLevelConfig {
    pub fn curve(&self) -> LevelConfig {
        LevelConfig { base: self.base, exponent: self.exponent }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct GithubConfig {
    pub enabled: bool,
    pub poll_minutes: u64,
}

impl Default for GithubConfig {
    fn default() -> Self {
        Self { enabled: true, poll_minutes: 10 }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct LlmConfig {
    pub enabled: bool,
    pub timeout_secs: u64,
    pub model: String,
}

impl Default for LlmConfig {
    fn default() -> Self {
        Self { enabled: true, timeout_secs: 10, model: "haiku".into() }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct SoundConfig {
    pub volume: f32,
    /// Mute all sounds. Set from the tray or the Settings window.
    pub muted: bool,
    pub achievement: Option<String>,
    pub level_up: Option<String>,
    pub loot: Option<String>,
    pub by_tier: HashMap<String, String>,
    pub by_rule: HashMap<String, String>,
}

impl Default for SoundConfig {
    fn default() -> Self {
        Self {
            volume: 0.8,
            muted: false,
            achievement: None,
            level_up: None,
            loot: None,
            by_tier: HashMap::new(),
            by_rule: HashMap::new(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct SiteConfig {
    pub port: u16,
}

impl Default for SiteConfig {
    fn default() -> Self {
        Self { port: 47474 }
    }
}

/// Which repos/folders count. An event whose repo (a local path, or `owner/name` for GitHub)
/// matches `exclude`, or misses a non-empty `include`, is dropped before it earns anything.
/// Events with no repo always count.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(try_from = "RawPathFilter")]
pub struct PathFilter {
    include: Option<GlobSet>,
    exclude: Option<GlobSet>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawPathFilter {
    include: Vec<String>,
    exclude: Vec<String>,
}

/// Check one path pattern against the same rules `paths.include` / `paths.exclude` use.
pub fn validate_path_pattern(raw: &str) -> Result<(), String> {
    path_set("pattern", &[raw.to_string()]).map(|_| ())
}

/// The `paths.include` and `paths.exclude` strings as written; empty if the text doesn't parse.
pub fn raw_paths(text: &str) -> (Vec<String>, Vec<String>) {
    #[derive(Default, Deserialize)]
    #[serde(default)]
    struct Doc {
        paths: RawPathFilter,
    }
    toml::from_str::<Doc>(text).map(|d| (d.paths.include, d.paths.exclude)).unwrap_or_default()
}

/// A folder path as a `[paths]` pattern: glob characters are escaped as one-character classes
/// (`[` → `[[]`), so the pattern still counts as a folder and matches itself and everything under it.
pub fn escape_folder(folder: &str) -> String {
    let mut out = String::with_capacity(folder.len());
    for c in folder.chars() {
        if matches!(c, '*' | '?' | '[' | ']' | '{' | '}') {
            out.extend(['[', c, ']']);
        } else {
            out.push(c);
        }
    }
    out
}

/// Whether `p` names one exact path: no wildcards or alternatives, and every `[` opens a
/// one-character class such as `[[]` (how `escape_folder` writes a literal glob character).
fn is_literal(p: &str) -> bool {
    let c: Vec<char> = p.chars().collect();
    let mut i = 0;
    while i < c.len() {
        match c[i] {
            '*' | '?' | '{' | '}' => return false,
            '[' if c.get(i + 2) == Some(&']') => i += 3,
            '[' => return false,
            _ => i += 1,
        }
    }
    true
}

/// A pattern with no glob characters is a folder: it matches itself and everything under it.
/// Backslashes and drive-letter case are normalized like repo keys, and matching ignores case.
fn path_set(field: &str, patterns: &[String]) -> Result<Option<GlobSet>, String> {
    if patterns.is_empty() {
        return Ok(None);
    }
    let mut b = GlobSetBuilder::new();
    for raw in patterns {
        let p = normalize_repo(raw.trim());
        if p.is_empty() {
            return Err(format!("empty pattern in `paths.{field}`"));
        }
        let mut globs = vec![p.clone()];
        if is_literal(&p) {
            globs.push(format!("{}/**", p.trim_end_matches('/')));
        }
        for g in globs {
            let glob = GlobBuilder::new(&g)
                .case_insensitive(true)
                .build()
                .map_err(|e| format!("bad `paths.{field}` pattern `{raw}`: {e}"))?;
            b.add(glob);
        }
    }
    b.build().map(Some).map_err(|e| e.to_string())
}

impl TryFrom<RawPathFilter> for PathFilter {
    type Error = String;
    fn try_from(r: RawPathFilter) -> Result<Self, String> {
        Ok(PathFilter { include: path_set("include", &r.include)?, exclude: path_set("exclude", &r.exclude)? })
    }
}

impl PathFilter {
    /// Whether an event in `repo` counts.
    pub fn allows(&self, repo: Option<&str>) -> bool {
        let Some(repo) = repo else { return true };
        let repo = normalize_repo(repo);
        if self.exclude.as_ref().is_some_and(|x| x.is_match(&repo)) {
            return false;
        }
        self.include.as_ref().is_none_or(|i| i.is_match(&repo))
    }
}

impl Config {
    /// Parse config text.
    pub fn parse(text: &str) -> Result<Config> {
        toml::from_str(text).map_err(Into::into)
    }

    /// Load config from `path`. A missing file yields defaults.
    pub fn load(path: &Path) -> Result<Config> {
        match std::fs::read_to_string(path) {
            Ok(s) => Config::parse(&s).with_context(|| format!("parsing {}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn loot_defaults() {
        let c = Config::parse("").unwrap().loot;
        assert!(c.enabled);
        assert_eq!(c.slot_levels, vec![1, 5, 10, 20, 35]);
        let a = [0.10, 0.20, 0.35, 0.55, 0.80, 1.0];
        let q = [0.40, 0.50, 0.60, 0.75, 0.90, 1.0];
        let tiers = [Tier::Bronze, Tier::Silver, Tier::Gold, Tier::Platinum, Tier::Legendary, Tier::Celestial];
        for (i, t) in tiers.into_iter().enumerate() {
            assert_eq!(c.achievement_drop.get(t), a[i]);
            assert_eq!(c.quest_drop.get(t), q[i]);
        }
        let shipped = Config::parse(include_str!("../assets/config.default.toml")).unwrap();
        assert_eq!(shipped.loot, c);
        let off = Config::parse("[loot]\nenabled = false\n").unwrap().loot;
        assert!(!off.enabled);
        assert_eq!(off.slot_levels, c.slot_levels);
    }

    #[test]
    fn slots_for_level() {
        let c = LootConfig::default();
        for (level, want) in [(1, 1), (4, 1), (5, 2), (35, 5), (99, 5)] {
            assert_eq!(c.slots_for_level(level), want, "level {level}");
        }
        let many = Config::parse("[loot]\nslot_levels = [1,2,3,4,5,6,7]\n").unwrap().loot;
        assert_eq!(many.slots_for_level(9), 5);
    }

    #[test]
    fn loot_rejects_bad_chance() {
        for v in ["1.5", "-0.1"] {
            let t = format!("[loot]\nachievement_drop = {{ gold = {v} }}\n");
            assert!(Config::parse(&t).is_err(), "{v}");
        }
        let ok = Config::parse("[loot]\nquest_drop = { gold = 0.5 }\n").unwrap().loot;
        assert_eq!(ok.quest_drop.get(Tier::Gold), 0.5);
        assert_eq!(ok.quest_drop.get(Tier::Bronze), 0.40);
    }

    #[test]
    fn slot_levels_must_start_at_1_and_rise() {
        for v in ["[2, 5]", "[1, 5, 5]", "[1, 5, 3]", "[]"] {
            assert!(Config::parse(&format!("[loot]\nslot_levels = {v}\n")).is_err(), "{v}");
        }
    }

    #[test]
    fn quests_config_defaults() {
        let c = Config::default().quests;
        assert_eq!(
            c,
            QuestsConfig { enabled: true, offer_seconds: 60, max_passes: 3, chain_step: 0.5, chain_max: 5.0, min_gap_minutes: 30 }
        );
        let off: Config = toml::from_str("[quests]
enabled = false").unwrap();
        assert!(!off.quests.enabled);
        assert_eq!(off.quests.offer_seconds, 60);
        let shipped: Config = toml::from_str(include_str!("../assets/config.default.toml")).unwrap();
        assert_eq!(shipped.quests, c);
    }

    use super::*;

    #[test]
    fn muted_and_dnd_default_off_and_parse() {
        let c = Config::default();
        assert!(!c.sound.muted && !c.announce.dnd);
        let c = Config::parse("[sound]\nmuted = true\n[announce]\ndnd = true\n").unwrap();
        assert!(c.sound.muted && c.announce.dnd);
    }

    #[test]
    fn validate_path_pattern_matches_path_set_rules() {
        assert!(validate_path_pattern("C:/work").is_ok());
        assert!(validate_path_pattern("octo/*").is_ok());
        assert!(validate_path_pattern("[").is_err());
        assert!(validate_path_pattern("  ").is_err());
    }

    #[test]
    fn raw_paths_returns_strings_as_written() {
        let (i, e) = raw_paths("[paths]\ninclude = ['C:\\work']\nexclude = ['**/tmp*']\n");
        assert_eq!(i, vec![r"C:\work".to_string()]);
        assert_eq!(e, vec!["**/tmp*".to_string()]);
        assert_eq!(raw_paths("not toml ["), (vec![], vec![]));
    }

    #[test]
    fn missing_config_gives_defaults() {
        let tmp = tempfile::tempdir().unwrap();
        let c = Config::load(&tmp.path().join("nope.toml")).unwrap();
        assert_eq!(c.xp.pr_merged, 100);
        assert_eq!(c.levels.exponent, 1.5);
        assert_eq!(c.site.port, 47474);
        assert_eq!(c.skill_levels.base, 100.0);
    }

    #[test]
    fn partial_config_keeps_other_defaults() {
        let tmp = tempfile::tempdir().unwrap();
        let f = tmp.path().join("config.toml");
        std::fs::write(&f, "[xp]\ncommit = 99\n").unwrap();
        let c = Config::load(&f).unwrap();
        assert_eq!(c.xp.commit, 99);
        assert_eq!(c.xp.push, 25);
    }

    #[test]
    fn announce_defaults() {
        let c = Config::default();
        let got: Vec<Announce> = [Tier::Bronze, Tier::Silver, Tier::Gold, Tier::Platinum, Tier::Legendary, Tier::Celestial].into_iter().map(|t| c.announce.for_tier(t)).collect();
        assert_eq!(got, vec![Announce::Toast, Announce::Banner, Announce::Banner, Announce::Banner, Announce::Banner, Announce::Banner]);
        let c: Config = toml::from_str("[announce]\nbronze = \"banner\"\ngold = \"toast\"\n").unwrap();
        assert_eq!((c.announce.bronze, c.announce.silver, c.announce.gold), (Announce::Banner, Announce::Banner, Announce::Toast));
        assert_eq!(c.announce.all, None);
        assert!(c.announce.first_banner);
        let c: Config = toml::from_str("[announce]
first_banner = false
").unwrap();
        assert!(!c.announce.first_banner);
        let c: Config = toml::from_str("[announce]\nall = \"toast\"\n").unwrap();
        assert_eq!((c.announce.all, c.announce.gold), (Some(Announce::Toast), Announce::Banner));
    }

    fn filter(toml_text: &str) -> PathFilter {
        toml::from_str::<Config>(toml_text).unwrap().paths
    }

    #[test]
    fn default_config_file_parses() {
        let c: Config = toml::from_str(include_str!("../assets/config.default.toml")).unwrap();
        assert!(c.paths.allows(Some("C:/anything")));
    }

    #[test]
    fn no_filter_allows_everything() {
        let f = PathFilter::default();
        assert!(f.allows(Some("C:/anything")) && f.allows(None));
    }

    #[test]
    fn exclude_folder_covers_itself_and_below() {
        let f = filter(r#"
[paths]
exclude = ['C:\Users\me\AppData\Local\Temp\']
"#);
        assert!(!f.allows(Some("C:/Users/me/AppData/Local/Temp")));
        assert!(!f.allows(Some(r"c:\users\me\appdata\local\temp\x\repo")));
        assert!(f.allows(Some("C:/Users/me/AppData/Local/TempX")));
        assert!(f.allows(Some("C:/Users/me/rpg")));
        assert!(f.allows(None));
    }

    #[test]
    fn include_limits_and_exclude_wins() {
        let f = filter("[paths]\ninclude = ['C:/work', 'octo/*']\nexclude = ['**/scratch*']\n");
        assert!(f.allows(Some("C:/work/app")));
        assert!(f.allows(Some("octo/widgets")));
        assert!(!f.allows(Some("C:/play/app")));
        assert!(!f.allows(Some("C:/work/scratch-1")));
        assert!(f.allows(None), "events with no repo always count");
    }

    #[test]
    fn bad_patterns_and_keys_are_errors() {
        for bad in ["[paths]\nexclude = ['[']\n", "[paths]\nexclude = ['']\n", "[paths]\nexlude = ['x']\n"] {
            assert!(toml::from_str::<Config>(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn escaped_folder_matches_itself_and_below() {
        for folder in [r"C:\work\My Repos [old]", "C:/work/a{b}*?c", "C:/work/x]y"] {
            let pat = escape_folder(folder);
            assert!(validate_path_pattern(&pat).is_ok(), "{pat}");
            let f = filter(&format!("[paths]\nexclude = ['{pat}']\n"));
            let norm = normalize_repo(folder);
            assert!(!f.allows(Some(folder)), "{pat} should match the folder itself");
            assert!(!f.allows(Some(&format!("{norm}/sub/repo"))), "{pat} should match below the folder");
            assert!(f.allows(Some(&format!("{norm}x"))), "{pat} must not match a sibling");
        }
        // `[old]` must not act as a character class.
        let f = filter(&format!("[paths]\nexclude = ['{}']\n", escape_folder("C:/w/[old]")));
        assert!(f.allows(Some("C:/w/o")));
        // Plain folders don't change, and real globs stay globs.
        assert_eq!(escape_folder("C:/work/plain"), "C:/work/plain");
        let f = filter("[paths]\nexclude = ['C:/w/[ab]']\n");
        assert!(!f.allows(Some("C:/w/a")) && f.allows(Some("C:/w/a/sub")));
    }
}
