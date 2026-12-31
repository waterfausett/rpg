use anyhow::{anyhow, Context, Result};
use include_dir::{include_dir, Dir};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

static STARTER_RULES: Dir = include_dir!("$CARGO_MANIFEST_DIR/assets/rules");
static STARTER_SKILLS: Dir = include_dir!("$CARGO_MANIFEST_DIR/assets/skills");
static STARTER_QUESTS: Dir = include_dir!("$CARGO_MANIFEST_DIR/assets/quests");
/// `<kind>/<file name>\t<fingerprint>` of each starter version shipped before installs recorded
/// fingerprints (see `refresh_untouched`). Frozen.
const PRE_HASH_STARTERS: &str = include_str!("../assets/starter-hashes.txt");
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
    /// `name\tfingerprint` of each starter rule file as rpg last wrote it (see `refresh_untouched`).
    /// Kept apart from the manifest so an older rpg, which reads every manifest line as a name,
    /// is not confused by it.
    pub fn seeded_hashes(&self) -> PathBuf {
        self.data.join("seeded-rules.hashes")
    }
    /// As `seeded_hashes`, for starter skills.
    pub fn seeded_skills_hashes(&self) -> PathBuf {
        self.data.join("seeded-skills.hashes")
    }
    /// As `seeded_hashes`, for starter quests.
    pub fn seeded_quests_hashes(&self) -> PathBuf {
        self.data.join("seeded-quests.hashes")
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
        refresh_untouched(&STARTER_RULES, &self.rules(), &self.seeded_hashes(), "rules", "rule")?;
        refresh_untouched(&STARTER_SKILLS, &self.skills(), &self.seeded_skills_hashes(), "skills", "skill")?;
        refresh_untouched(&STARTER_QUESTS, &self.quests(), &self.seeded_quests_hashes(), "quests", "quest")?;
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

/// FNV-1a (64-bit) of `bytes` with CRLF read as LF, as 16 hex digits: stable across Rust versions
/// (unlike `std`'s hasher), and blind to an editor or checkout that only changed line endings.
pub fn fingerprint(bytes: &[u8]) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut i = 0;
    while i < bytes.len() {
        if !(bytes[i] == b'\r' && bytes.get(i + 1) == Some(&b'\n')) {
            h ^= u64::from(bytes[i]);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        i += 1;
    }
    format!("{h:016x}")
}

/// Bring each starter copy in `dir` that nobody edited up to the current version, so changes
/// to starters (such as the session rules counting every agent in 0.20) reach existing installs.
/// The file at `hashes_path` records the fingerprint of what rpg last wrote for each starter:
/// a copy that still has it is untouched and is replaced; one that differs was edited and stays.
/// A copy with no record (seeded before 0.20) counts as untouched if it is any version that
/// shipped before then (`PRE_HASH_STARTERS`, `kind` being its folder there). A deleted starter
/// stays deleted (`seed_starters` never writes it again). Run after `seed_starters`.
fn refresh_untouched(from: &Dir, dir: &Path, hashes_path: &Path, kind: &str, what: &str) -> Result<()> {
    let before = std::fs::read_to_string(hashes_path).unwrap_or_default();
    let mut hashes: BTreeMap<String, String> = before
        .lines()
        .filter_map(|l| l.trim_end().split_once('\t'))
        .map(|(n, h)| (n.to_string(), h.to_string()))
        .collect();
    let shipped = |name: &str, fp: &str| {
        PRE_HASH_STARTERS.lines().filter_map(|l| l.trim_end().split_once('\t')).any(|(k, h)| {
            h == fp && k.split_once('/').is_some_and(|(kd, n)| kd == kind && n == name)
        })
    };
    for f in from.files() {
        let Some(name) = f.path().file_name().map(|n| n.to_string_lossy().into_owned()) else { continue };
        let dest = dir.join(&name);
        let Ok(on_disk) = std::fs::read(&dest) else {
            hashes.remove(&name);
            continue;
        };
        let (current, now) = (fingerprint(f.contents()), fingerprint(&on_disk));
        let untouched = match hashes.get(&name) {
            _ if now == current => true,
            Some(last) => *last == now,
            None => shipped(&name, &now),
        };
        if !untouched {
            continue;
        }
        if now != current {
            std::fs::write(&dest, f.contents()).with_context(|| format!("updating {what} {name}"))?;
        }
        hashes.insert(name, current);
    }
    let text: String = hashes.iter().map(|(n, h)| format!("{n}\t{h}\n")).collect();
    if text != before {
        std::fs::write(hashes_path, text).with_context(|| format!("writing {}", hashes_path.display()))?;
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
    fn fingerprint_is_fnv1a_blind_to_crlf() {
        assert_eq!(fingerprint(b""), "cbf29ce484222325");
        assert_eq!(fingerprint(b"a"), "af63dc4c8601ec8c");
        assert_eq!(fingerprint(b"a\r\nb\r\n"), fingerprint(b"a\nb\n"));
        assert_ne!(fingerprint(b"a\rb"), fingerprint(b"ab"), "a lone CR counts");
    }

    fn home() -> (tempfile::TempDir, Paths) {
        let tmp = tempfile::tempdir().unwrap();
        let p = Paths::from_home(Some(tmp.path().to_path_buf())).unwrap();
        p.ensure().unwrap();
        (tmp, p)
    }

    fn read(f: &Path) -> String {
        std::fs::read_to_string(f).unwrap()
    }

    /// Record `fp` as what rpg last wrote for `name` in the hashes file at `hashes`.
    fn record(hashes: &Path, name: &str, fp: &str) {
        let text: String = read(hashes)
            .lines()
            .map(|l| if l.split('\t').next() == Some(name) { format!("{name}\t{fp}\n") } else { format!("{l}\n") })
            .collect();
        assert!(text.contains(&format!("{name}\t{fp}")), "{name} is in {}", hashes.display());
        std::fs::write(hashes, text).unwrap();
    }

    #[test]
    fn seeding_records_what_was_written() {
        let (_tmp, p) = home();
        for (from, hashes) in
            [(&STARTER_RULES, p.seeded_hashes()), (&STARTER_SKILLS, p.seeded_skills_hashes()), (&STARTER_QUESTS, p.seeded_quests_hashes())]
        {
            let text = read(&hashes);
            assert_eq!(text.lines().count(), from.files().count(), "{}", hashes.display());
            for f in from.files() {
                let name = f.path().file_name().unwrap().to_string_lossy();
                assert!(text.contains(&format!("{name}\t{}\n", fingerprint(f.contents()))), "{name}");
            }
        }
    }

    #[test]
    fn a_copy_still_as_rpg_wrote_it_follows_the_starter() {
        let (_tmp, p) = home();
        let marathon = p.rules().join("marathon.toml");
        let shipped = read(&marathon);
        // Written by an older rpg and never touched: updated.
        std::fs::write(&marathon, "old").unwrap();
        record(&p.seeded_hashes(), "marathon.toml", &fingerprint(b"old"));
        p.ensure().unwrap();
        assert_eq!(read(&marathon), shipped);
        assert!(read(&p.seeded_hashes()).contains(&format!("marathon.toml\t{}", fingerprint(shipped.as_bytes()))));
        // Edited after rpg wrote it: kept, and still known as edited on the next start.
        std::fs::write(&marathon, "old, edited").unwrap();
        record(&p.seeded_hashes(), "marathon.toml", &fingerprint(b"old"));
        p.ensure().unwrap();
        p.ensure().unwrap();
        assert_eq!(read(&marathon), "old, edited");
        // Quests too.
        let quest = p.quests().join("hot_streak.toml");
        let shipped = read(&quest);
        std::fs::write(&quest, "old\r\n").unwrap();
        record(&p.seeded_quests_hashes(), "hot_streak.toml", &fingerprint(b"old\n"));
        p.ensure().unwrap();
        assert_eq!(read(&quest), shipped, "line endings alone are not an edit");
    }

    #[test]
    fn copies_from_before_fingerprints_update_if_they_are_a_shipped_version() {
        let (_tmp, p) = home();
        // An install from before 0.20: manifests, but no hashes files.
        for h in [p.seeded_hashes(), p.seeded_skills_hashes(), p.seeded_quests_hashes()] {
            std::fs::remove_file(h).unwrap();
        }
        let claude = p.skills().join("claude.toml");
        let rust = p.skills().join("rust.toml");
        // The Claude skill as 0.19 shipped it, checked out with CRLF.
        std::fs::write(&claude, "id = \"claude\"\r\nname = \"Claude Whispering\"\r\nevents = [\"claude_session_end\"]\r\n").unwrap();
        let edited = read(&rust) + "# mine\n";
        std::fs::write(&rust, &edited).unwrap();
        std::fs::remove_file(p.rules().join("codependent.toml")).unwrap();
        let marathon = read(&p.rules().join("marathon.toml"));
        p.ensure().unwrap();
        assert!(read(&claude).contains("provider = \"claude\""), "an untouched 0.19 copy is updated");
        assert_eq!(read(&rust), edited, "an edited copy is kept");
        assert!(!p.rules().join("codependent.toml").exists(), "a deleted starter stays deleted");
        assert_eq!(read(&p.rules().join("marathon.toml")), marathon, "a current copy is left as is");
        let hashes = read(&p.seeded_skills_hashes());
        assert!(hashes.contains("claude.toml\t") && !hashes.contains("rust.toml\t"), "{hashes}");
    }

    #[test]
    fn pre_hash_list_is_well_formed() {
        let lines: Vec<&str> = PRE_HASH_STARTERS.lines().map(str::trim_end).filter(|l| !l.starts_with('#')).collect();
        assert!(lines.len() > 100);
        for l in lines {
            let (path, fp) = l.split_once('\t').unwrap_or_else(|| panic!("{l:?}"));
            let (kind, name) = path.split_once('/').unwrap();
            assert!(["rules", "skills", "quests"].contains(&kind) && name.ends_with(".toml"), "{l}");
            assert!(fp.len() == 16 && fp.bytes().all(|b| b.is_ascii_hexdigit()), "{l}");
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
