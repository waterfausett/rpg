use anyhow::{anyhow, Context, Result};
use include_dir::{include_dir, Dir};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

static STARTER_RULES: Dir = include_dir!("$CARGO_MANIFEST_DIR/assets/rules");
static STARTER_SKILLS: Dir = include_dir!("$CARGO_MANIFEST_DIR/assets/skills");
static STARTER_QUESTS: Dir = include_dir!("$CARGO_MANIFEST_DIR/assets/quests");
/// Earlier shipped versions of starters, as `<file name>.<n>`, so a copy nobody edited can be
/// brought up to date (see `refresh_untouched`).
static SUPERSEDED_RULES: Dir = include_dir!("$CARGO_MANIFEST_DIR/assets/superseded/rules");
static SUPERSEDED_SKILLS: Dir = include_dir!("$CARGO_MANIFEST_DIR/assets/superseded/skills");
const DEFAULT_CONFIG: &str = include_str!("../assets/config.default.toml");

#[derive(Debug, Clone)]
pub struct Paths {
    pub data: PathBuf,
    pub config: PathBuf,
    /// The `RPG_HOME` override in effect, if any. Baked into installed hooks so they report
    /// to this home rather than to whatever `RPG_HOME` the committing shell happens to have.
    pub home: Option<PathBuf>,
}

impl Paths {
    /// Resolve from the `RPG_HOME` env var, falling back to platform dirs.
    pub fn resolve() -> Result<Paths> {
        Self::from_home(std::env::var_os("RPG_HOME").map(PathBuf::from))
    }

    /// `home` overrides the platform dirs: data under `<home>/data`, config under `<home>/config`.
    /// An empty `home` (e.g. `RPG_HOME=`) counts as unset. A relative `home` is made absolute
    /// (hooks bake it in and run from other directories).
    pub fn from_home(home: Option<PathBuf>) -> Result<Paths> {
        match home.filter(|h| !h.as_os_str().is_empty()) {
            Some(h) => {
                let h = std::path::absolute(&h).with_context(|| format!("resolving {}", h.display()))?;
                Ok(Paths { data: h.join("data"), config: h.join("config"), home: Some(h) })
            }
            None => {
                let d = directories::ProjectDirs::from("", "", "rpg")
                    .ok_or_else(|| anyhow!("cannot determine home directory"))?;
                Ok(Paths { data: d.data_dir().to_path_buf(), config: d.config_dir().to_path_buf(), home: None })
            }
        }
    }

    pub fn db(&self) -> PathBuf {
        self.data.join("rpg.db")
    }
    pub fn inbox(&self) -> PathBuf {
        self.data.join("inbox")
    }
    pub fn git_hooks(&self) -> PathBuf {
        self.data.join("git-hooks")
    }
    pub fn log(&self) -> PathBuf {
        self.data.join("rpg.log")
    }
    pub fn config_file(&self) -> PathBuf {
        self.config.join("config.toml")
    }
    pub fn rules(&self) -> PathBuf {
        self.config.join("rules")
    }
    /// Skill files live in a subfolder of `rules/`, so "Open rules folder" reaches them.
    pub fn skills(&self) -> PathBuf {
        self.rules().join("skills")
    }
    /// Quest files live in a subfolder of `rules/`, like skills.
    pub fn quests(&self) -> PathBuf {
        self.rules().join("quests")
    }
    /// Starter rule file names already seeded (or deliberately skipped), one per line.
    pub fn seeded_manifest(&self) -> PathBuf {
        self.data.join("seeded-rules.txt")
    }
    /// Starter skill file names already seeded, one per line (like `seeded_manifest`).
    pub fn seeded_skills_manifest(&self) -> PathBuf {
        self.data.join("seeded-skills.txt")
    }
    /// Starter quest file names already seeded, one per line (like `seeded_manifest`).
    pub fn seeded_quests_manifest(&self) -> PathBuf {
        self.data.join("seeded-quests.txt")
    }
    pub fn sounds(&self) -> PathBuf {
        self.config.join("sounds")
    }

    /// Create dirs, write the default config if missing, and seed the starter rules, skills and
    /// quests not yet seeded (see `seed_starters`).
    pub fn ensure(&self) -> Result<()> {
        let dirs = [
            self.data.clone(),
            self.inbox(),
            self.git_hooks(),
            self.config.clone(),
            self.rules(),
            self.skills(),
            self.quests(),
            self.sounds(),
        ];
        for d in dirs {
            std::fs::create_dir_all(&d).with_context(|| format!("creating {}", d.display()))?;
        }
        if !self.config_file().exists() {
            std::fs::write(self.config_file(), DEFAULT_CONFIG).context("writing default config")?;
        }
        seed_starters(&STARTER_RULES, &self.rules(), &self.seeded_manifest(), &[], "rule")?;
        seed_starters(&STARTER_SKILLS, &self.skills(), &self.seeded_skills_manifest(), SKILLS_BEFORE_MANIFEST, "skill")?;
        seed_starters(&STARTER_QUESTS, &self.quests(), &self.seeded_quests_manifest(), QUESTS_BEFORE_MANIFEST, "quest")?;
        refresh_untouched(&STARTER_RULES, &SUPERSEDED_RULES, &self.rules(), "rule")?;
        refresh_untouched(&STARTER_SKILLS, &SUPERSEDED_SKILLS, &self.skills(), "skill")?;
        Ok(())
    }
}

/// The starter skills that shipped before skills had a manifest (they were seeded only into an
/// empty folder). A missing skills manifest starts from these, so one the user deleted stays deleted.
const SKILLS_BEFORE_MANIFEST: &[&str] = &[
    "claude.toml",
    "config.toml",
    "csharp.toml",
    "docs.toml",
    "go.toml",
    "javascript.toml",
    "python.toml",
    "review.toml",
    "rust.toml",
    "shell.toml",
    "shipping.toml",
    "sql.toml",
    "testing.toml",
    "typescript.toml",
    "web.toml",
    "yaml.toml",
];

/// The starter quests that shipped in 0.11.0, before quests had a manifest. A missing quests
/// manifest starts from these, so one the user deleted stays deleted.
const QUESTS_BEFORE_MANIFEST: &[&str] = &[
    "friday_gambit.toml",
    "hot_streak.toml",
    "land_the_plane.toml",
    "mop_up_duty.toml",
    "review_bounty.toml",
    "ship_it_speedrun.toml",
];

/// Seed the starters in `from` not yet in the manifest at `manifest_path`, so new starters arrive
/// on upgrade while deleted ones stay deleted. A missing manifest starts from `before_manifest`
/// (the starters that shipped before `dir` had a manifest) plus the starters already in `dir`.
/// A `dir` with no `*.toml` file at all (subfolders such as `skills/` don't count) is a fresh
/// install whatever the manifest says: every starter is seeded and the manifest rewritten.
/// Never overwrites an existing file.
fn seed_starters(from: &Dir, dir: &Path, manifest_path: &Path, before_manifest: &[&str], what: &str) -> Result<()> {
    let starters: Vec<(String, &[u8])> = from
        .files()
        .filter_map(|f| Some((f.path().file_name()?.to_string_lossy().into_owned(), f.contents())))
        .collect();
    let before = std::fs::read_to_string(manifest_path).ok();
    let mut seeded: BTreeSet<String> = if !has_rule_file(dir)? {
        Default::default()
    } else {
        match std::fs::read_to_string(manifest_path) {
            Ok(text) => text.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => before_manifest
                .iter()
                .map(|n| n.to_string())
                .chain(starters.iter().filter(|(n, _)| dir.join(n).is_file()).map(|(n, _)| n.clone()))
                .collect(),
            Err(e) => return Err(e).with_context(|| format!("reading {}", manifest_path.display())),
        }
    };
    for (name, contents) in &starters {
        if seeded.contains(name) {
            continue;
        }
        let dest = dir.join(name);
        if !dest.exists() {
            std::fs::write(&dest, contents).with_context(|| format!("seeding {what} {name}"))?;
        }
        seeded.insert(name.clone());
    }
    let text: String = seeded.iter().map(|n| format!("{n}\n")).collect();
    if before.as_deref() != Some(text.as_str()) {
        std::fs::write(manifest_path, text).with_context(|| format!("writing {}", manifest_path.display()))?;
    }
    Ok(())
}

/// Replace each starter in `dir` that is exactly an earlier shipped version of itself (line
/// endings aside) with the current one, so a starter nobody edited follows changes to it, such
/// as the session rules counting every agent in 0.20. An edited or deleted file is left alone.
fn refresh_untouched(from: &Dir, superseded: &Dir, dir: &Path, what: &str) -> Result<()> {
    let text = |b: &[u8]| String::from_utf8_lossy(b).replace("\r\n", "\n");
    for f in from.files() {
        let Some(name) = f.path().file_name().map(|n| n.to_string_lossy().into_owned()) else { continue };
        let dest = dir.join(&name);
        let Ok(on_disk) = std::fs::read(&dest) else { continue };
        let on_disk = text(&on_disk);
        if on_disk == text(f.contents()) {
            continue;
        }
        let prefix = format!("{name}.");
        let untouched = superseded.files().any(|old| {
            old.path().file_name().is_some_and(|n| n.to_string_lossy().starts_with(&prefix)) && text(old.contents()) == on_disk
        });
        if untouched {
            std::fs::write(&dest, f.contents()).with_context(|| format!("updating {what} {name}"))?;
        }
    }
    Ok(())
}

/// Whether `dir` directly holds a `*.toml` file (subfolders are not looked into).
fn has_rule_file(dir: &Path) -> Result<bool> {
    for entry in std::fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let path = entry?.path();
        if path.is_file() && path.extension().is_some_and(|x| x.eq_ignore_ascii_case("toml")) {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_respect_rpg_home() {
        let tmp = tempfile::tempdir().unwrap();
        let p = Paths::from_home(Some(tmp.path().to_path_buf())).unwrap();
        assert_eq!(p.db(), tmp.path().join("data").join("rpg.db"));
        assert_eq!(p.rules(), tmp.path().join("config").join("rules"));
    }

    #[test]
    fn empty_rpg_home_means_default_dirs() {
        let empty = Paths::from_home(Some(PathBuf::new())).unwrap();
        let default = Paths::from_home(None).unwrap();
        assert_eq!(empty.data, default.data);
        assert_eq!(empty.config, default.config);
        assert_eq!(empty.home, None);
        let set = Paths::from_home(Some(PathBuf::from("x"))).unwrap();
        assert!(set.data.is_absolute(), "relative RPG_HOME is made absolute");
        assert_eq!(set.home, Some(std::path::absolute("x").unwrap()));
    }

    #[test]
    fn untouched_starters_are_updated_and_edited_ones_kept() {
        let tmp = tempfile::tempdir().unwrap();
        let p = Paths::from_home(Some(tmp.path().to_path_buf())).unwrap();
        p.ensure().unwrap();
        // LF whatever the checkout did (CI's Windows checkout embeds the assets with CRLF).
        let old = |name: &str| SUPERSEDED_RULES.get_file(name).unwrap().contents_utf8().unwrap().replace("\r\n", "\n");
        let marathon = p.rules().join("marathon.toml");
        let speed = p.rules().join("speed_date.toml");
        let skill = p.skills().join("claude.toml");
        std::fs::write(&marathon, old("marathon.toml.1").replace('\n', "\r\n")).unwrap();
        std::fs::write(&speed, old("speed_date.toml.2") + "# mine\n").unwrap();
        std::fs::write(&skill, SUPERSEDED_SKILLS.get_file("claude.toml.1").unwrap().contents()).unwrap();
        std::fs::remove_file(p.rules().join("codependent.toml")).unwrap();
        p.ensure().unwrap();
        let read = |f: &Path| std::fs::read_to_string(f).unwrap();
        assert!(read(&marathon).contains("agent_session_end"), "untouched (CRLF) copy updated");
        assert!(read(&skill).contains("provider = \"claude\""));
        assert!(read(&speed).contains("claude_session_end"), "an edited copy is kept");
        assert!(!p.rules().join("codependent.toml").exists(), "a deleted starter stays deleted");
    }

    #[test]
    fn superseded_starters_are_not_current() {
        for (current, old) in [(&STARTER_RULES, &SUPERSEDED_RULES), (&STARTER_SKILLS, &SUPERSEDED_SKILLS)] {
            for f in old.files() {
                let name = f.path().file_name().unwrap().to_string_lossy().into_owned();
                let (base, n) = name.rsplit_once('.').unwrap();
                assert!(n.parse::<u32>().is_ok(), "{name}");
                let now = current.get_file(base).unwrap_or_else(|| panic!("{name}: no starter {base}"));
                assert_ne!(now.contents(), f.contents(), "{name} is the current version");
            }
        }
    }

    #[test]
    fn ensure_seeds_rules_and_config() {
        let tmp = tempfile::tempdir().unwrap();
        let p = Paths::from_home(Some(tmp.path().to_path_buf())).unwrap();
        p.ensure().unwrap();
        assert!(p.config_file().exists());
        let n = std::fs::read_dir(p.rules())
            .unwrap()
            .filter(|e| {
                e.as_ref().unwrap().path().extension().and_then(|x| x.to_str()) == Some("toml")
            })
            .count();
        assert_eq!(n, STARTER_RULES.files().count());
        let skills = std::fs::read_dir(p.skills()).unwrap().count();
        assert_eq!(skills, STARTER_SKILLS.files().count());
        assert!(skills >= 10);
    }

    #[test]
    fn ensure_adds_skills_to_an_existing_install_without_overwriting_rules() {
        let tmp = tempfile::tempdir().unwrap();
        let p = Paths::from_home(Some(tmp.path().to_path_buf())).unwrap();
        std::fs::create_dir_all(p.rules()).unwrap();
        std::fs::write(p.rules().join("mine.toml"), "x").unwrap();
        p.ensure().unwrap();
        assert_eq!(std::fs::read_to_string(p.rules().join("mine.toml")).unwrap(), "x");
        assert!(std::fs::read_dir(p.skills()).unwrap().count() >= 10);
        // Deleting one starter skill sticks (the skills manifest remembers it, as with rules).
        std::fs::remove_file(p.skills().join("rust.toml")).unwrap();
        p.ensure().unwrap();
        assert!(!p.skills().join("rust.toml").exists());
    }

    #[test]
    fn ensure_seeds_starter_quests_once() {
        let (_t, p) = setup();
        p.ensure().unwrap();
        assert_eq!(p.quests(), p.rules().join("quests"));
        for f in STARTER_QUESTS.files() {
            assert!(p.quests().join(f.path().file_name().unwrap()).is_file());
        }
        assert_eq!(STARTER_QUESTS.files().count(), 7);
        std::fs::remove_file(p.quests().join("hot_streak.toml")).unwrap();
        p.ensure().unwrap();
        assert!(!p.quests().join("hot_streak.toml").exists());
    }

    fn starter_names() -> Vec<String> {
        STARTER_RULES.files().map(|f| f.path().file_name().unwrap().to_string_lossy().into_owned()).collect()
    }

    fn setup() -> (tempfile::TempDir, Paths) {
        let tmp = tempfile::tempdir().unwrap();
        let p = Paths::from_home(Some(tmp.path().to_path_buf())).unwrap();
        (tmp, p)
    }

    #[test]
    fn fresh_install_seeds_all_and_writes_manifest() {
        let (_t, p) = setup();
        p.ensure().unwrap();
        let mut names = starter_names();
        names.sort();
        for n in &names {
            assert!(p.rules().join(n).is_file(), "{n}");
        }
        let m = std::fs::read_to_string(p.seeded_manifest()).unwrap();
        assert_eq!(m, names.iter().map(|n| format!("{n}
")).collect::<String>());
    }

    #[test]
    fn manifest_created_from_existing_files() {
        let (_t, p) = setup();
        std::fs::create_dir_all(p.rules()).unwrap();
        let names = starter_names();
        for n in names.iter().take(3) {
            std::fs::write(p.rules().join(n), "mine").unwrap();
        }
        p.ensure().unwrap();
        for (i, n) in names.iter().enumerate() {
            assert!(p.rules().join(n).is_file(), "{n}");
            if i < 3 {
                assert_eq!(std::fs::read_to_string(p.rules().join(n)).unwrap(), "mine");
            }
        }
    }

    /// The README's upgrade path: an old install (v0 starters, no manifest) starts once, which
    /// writes the manifest; the user then empties `rules/` (skills too) and everything reseeds.
    #[test]
    fn emptied_rules_folder_reseeds_everything() {
        let (_t, p) = setup();
        std::fs::create_dir_all(p.rules()).unwrap();
        for n in ["first_blood.toml", "night_shift.toml", "hat_trick.toml"] {
            std::fs::write(p.rules().join(n), "old").unwrap();
        }
        p.ensure().unwrap();
        let toml = |p: &Paths| {
            std::fs::read_dir(p.rules())
                .unwrap()
                .map(|e| e.unwrap().path())
                .filter(|f| f.extension().and_then(|x| x.to_str()) == Some("toml"))
                .collect::<Vec<_>>()
        };
        for f in toml(&p) {
            std::fs::remove_file(f).unwrap();
        }
        // The skills/ subfolder may survive (here it is left in place): rules/ still counts as empty.
        p.ensure().unwrap();
        for n in starter_names() {
            assert!(p.rules().join(&n).is_file(), "{n}");
        }
        let starter = STARTER_RULES.get_file("first_blood.toml").unwrap().contents();
        assert_eq!(std::fs::read(p.rules().join("first_blood.toml")).unwrap(), starter, "the old file is not kept");
        let mut names = starter_names();
        names.sort();
        let m = std::fs::read_to_string(p.seeded_manifest()).unwrap();
        assert_eq!(m, names.iter().map(|n| format!("{n}\n")).collect::<String>());
        // Deleting one starter afterwards still sticks.
        std::fs::remove_file(p.rules().join("night_shift.toml")).unwrap();
        p.ensure().unwrap();
        assert!(!p.rules().join("night_shift.toml").exists());
    }

    #[test]
    fn deleted_starter_stays_deleted() {
        let (_t, p) = setup();
        p.ensure().unwrap();
        std::fs::remove_file(p.rules().join("night_shift.toml")).unwrap();
        p.ensure().unwrap();
        assert!(!p.rules().join("night_shift.toml").exists());
    }

    #[test]
    fn new_starter_added_on_upgrade() {
        let (_t, p) = setup();
        p.ensure().unwrap();
        std::fs::remove_file(p.rules().join("hat_trick.toml")).unwrap();
        let m = std::fs::read_to_string(p.seeded_manifest()).unwrap();
        std::fs::write(p.seeded_manifest(), m.replace("hat_trick.toml
", "")).unwrap();
        p.ensure().unwrap();
        assert!(p.rules().join("hat_trick.toml").is_file());
        assert!(std::fs::read_to_string(p.seeded_manifest()).unwrap().contains("hat_trick.toml"));
    }

    fn quest_names() -> Vec<String> {
        STARTER_QUESTS.files().map(|f| f.path().file_name().unwrap().to_string_lossy().into_owned()).collect()
    }

    fn manifest_lines(path: &Path) -> Vec<String> {
        std::fs::read_to_string(path).unwrap().lines().map(String::from).collect()
    }

    /// An existing quests folder holding the 0.11.0 starters, with no quests manifest yet.
    fn upgraded_install(p: &Paths) {
        std::fs::create_dir_all(p.quests()).unwrap();
        std::fs::create_dir_all(&p.data).unwrap();
        for n in QUESTS_BEFORE_MANIFEST {
            std::fs::write(p.quests().join(n), STARTER_QUESTS.get_file(n).unwrap().contents()).unwrap();
        }
    }

    #[test]
    fn quests_before_manifest_are_all_starters() {
        let names = quest_names();
        for n in QUESTS_BEFORE_MANIFEST {
            assert!(names.iter().any(|s| s == n), "{n} is not a starter quest");
        }
        for f in STARTER_SKILLS.files() {
            let n = f.path().file_name().unwrap().to_string_lossy();
            // Today every starter skill predates the manifest; a new one is left out of this list.
            assert!(SKILLS_BEFORE_MANIFEST.contains(&n.as_ref()), "{n}");
        }
    }

    #[test]
    fn existing_quests_folder_gains_trust_issues_on_upgrade() {
        let (_t, p) = setup();
        upgraded_install(&p);
        assert!(!p.quests().join("trust_issues.toml").exists());
        p.ensure().unwrap();
        let trust = STARTER_QUESTS.get_file("trust_issues.toml").unwrap().contents();
        assert_eq!(std::fs::read(p.quests().join("trust_issues.toml")).unwrap(), trust);
        let mut names = quest_names();
        names.sort();
        for n in &names {
            assert!(p.quests().join(n).is_file(), "{n}");
        }
        assert_eq!(manifest_lines(&p.seeded_quests_manifest()), names);
    }

    /// Any starter not in the seeded set reaches an existing install, with or without a manifest.
    /// Here the last 0.11.0 starter stands in for one added later.
    #[test]
    fn new_starter_quest_reaches_an_existing_install() {
        let (_t, p) = setup();
        upgraded_install(&p);
        let (new, old) = QUESTS_BEFORE_MANIFEST.split_last().unwrap();
        std::fs::remove_file(p.quests().join(new)).unwrap();
        seed_starters(&STARTER_QUESTS, &p.quests(), &p.seeded_quests_manifest(), old, "quest").unwrap();
        assert_eq!(std::fs::read(p.quests().join(new)).unwrap(), STARTER_QUESTS.get_file(new).unwrap().contents());
        assert!(manifest_lines(&p.seeded_quests_manifest()).contains(&new.to_string()));

        // And with a manifest written by an earlier version that lacks the new starter.
        let (_t, p) = setup();
        p.ensure().unwrap();
        std::fs::remove_file(p.quests().join(new)).unwrap();
        let m: Vec<String> = manifest_lines(&p.seeded_quests_manifest()).into_iter().filter(|n| n != new).collect();
        std::fs::write(p.seeded_quests_manifest(), m.iter().map(|n| format!("{n}\n")).collect::<String>()).unwrap();
        p.ensure().unwrap();
        assert!(p.quests().join(new).is_file());
        assert!(manifest_lines(&p.seeded_quests_manifest()).contains(&new.to_string()));
    }

    #[test]
    fn deleted_original_quest_is_not_brought_back_without_a_manifest() {
        let (_t, p) = setup();
        upgraded_install(&p);
        std::fs::remove_file(p.quests().join("hot_streak.toml")).unwrap();
        p.ensure().unwrap();
        assert!(!p.quests().join("hot_streak.toml").exists());
        assert!(manifest_lines(&p.seeded_quests_manifest()).contains(&"hot_streak.toml".to_string()));
        p.ensure().unwrap();
        assert!(!p.quests().join("hot_streak.toml").exists());
    }

    #[test]
    fn deleted_quest_in_the_manifest_stays_deleted() {
        let (_t, p) = setup();
        p.ensure().unwrap();
        assert!(p.seeded_quests_manifest().is_file());
        std::fs::remove_file(p.quests().join("friday_gambit.toml")).unwrap();
        p.ensure().unwrap();
        assert!(!p.quests().join("friday_gambit.toml").exists());
        assert!(manifest_lines(&p.seeded_quests_manifest()).contains(&"friday_gambit.toml".to_string()));
    }

    #[test]
    fn user_quest_with_a_starter_name_is_not_overwritten() {
        // Upgrade with a manifest that lacks the starter: it is due to be seeded, but the file exists.
        let (_t, p) = setup();
        upgraded_install(&p);
        std::fs::write(p.quests().join("hot_streak.toml"), "mine").unwrap();
        std::fs::write(p.seeded_quests_manifest(), "mop_up_duty.toml\n").unwrap();
        p.ensure().unwrap();
        assert_eq!(std::fs::read_to_string(p.quests().join("hot_streak.toml")).unwrap(), "mine");
        assert!(manifest_lines(&p.seeded_quests_manifest()).contains(&"hot_streak.toml".to_string()));
        // And on the no-manifest path.
        let (_t, p) = setup();
        upgraded_install(&p);
        std::fs::write(p.quests().join("land_the_plane.toml"), "mine").unwrap();
        p.ensure().unwrap();
        assert_eq!(std::fs::read_to_string(p.quests().join("land_the_plane.toml")).unwrap(), "mine");
    }

    #[test]
    fn emptied_quests_folder_reseeds_everything() {
        let (_t, p) = setup();
        p.ensure().unwrap();
        for n in quest_names() {
            std::fs::remove_file(p.quests().join(n)).unwrap();
        }
        p.ensure().unwrap();
        for n in quest_names() {
            assert!(p.quests().join(&n).is_file(), "{n}");
        }
    }

    #[test]
    fn new_starter_skill_reaches_an_existing_install() {
        let (_t, p) = setup();
        p.ensure().unwrap();
        std::fs::remove_file(p.skills().join("go.toml")).unwrap();
        let m: Vec<String> = manifest_lines(&p.seeded_skills_manifest()).into_iter().filter(|n| n != "go.toml").collect();
        std::fs::write(p.seeded_skills_manifest(), m.iter().map(|n| format!("{n}\n")).collect::<String>()).unwrap();
        p.ensure().unwrap();
        assert!(p.skills().join("go.toml").is_file());
        assert!(manifest_lines(&p.seeded_skills_manifest()).contains(&"go.toml".to_string()));
    }

    /// A skills folder from before the skills manifest: a skill the user deleted stays deleted.
    #[test]
    fn deleted_skill_is_not_brought_back_without_a_manifest() {
        let (_t, p) = setup();
        p.ensure().unwrap();
        std::fs::remove_file(p.seeded_skills_manifest()).unwrap();
        std::fs::remove_file(p.skills().join("sql.toml")).unwrap();
        p.ensure().unwrap();
        assert!(!p.skills().join("sql.toml").exists());
        assert!(manifest_lines(&p.seeded_skills_manifest()).contains(&"sql.toml".to_string()));
    }
}
