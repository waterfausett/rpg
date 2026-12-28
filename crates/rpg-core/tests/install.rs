//! Hook installer tests. Every git child process and every installer call is redirected to a
//! temp global config / HOME so the real user's git setup and Claude settings are never touched.
use rpg_core::install::{self, GitEnv};
use rpg_core::paths::Paths;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

struct Sandbox {
    tmp: tempfile::TempDir,
    paths: Paths,
    /// `GIT_CONFIG_SYSTEM` file; `None` means `GIT_CONFIG_NOSYSTEM=1`.
    system: Option<PathBuf>,
}

impl Sandbox {
    fn new() -> Sandbox {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(
            tmp.path().join("gitconfig"),
            "[user]\n\tname = t\n\temail = t@example.com\n[commit]\n\tgpgsign = false\n\
             [core]\n\tautocrlf = false\n[init]\n\tdefaultBranch = main\n",
        )
        .unwrap();
        let paths = Paths::from_home(Some(tmp.path().join("rpghome"))).unwrap();
        Sandbox { tmp, paths, system: None }
    }

    /// Like `new`, but with a (temp) system config file instead of `GIT_CONFIG_NOSYSTEM`.
    fn with_system(system_config: &str) -> Sandbox {
        let mut sb = Sandbox::new();
        let sys = sb.root().join("systemconfig");
        std::fs::write(&sys, system_config).unwrap();
        sb.system = Some(sys);
        sb
    }

    fn gitconfig(&self) -> PathBuf {
        self.root().join("gitconfig")
    }

    fn append_gitconfig(&self, text: &str) {
        let mut s = std::fs::read_to_string(self.gitconfig()).unwrap();
        s.push_str(text);
        std::fs::write(self.gitconfig(), s).unwrap();
    }

    fn root(&self) -> &Path {
        self.tmp.path()
    }

    fn vars(&self) -> Vec<(&'static str, PathBuf)> {
        let home = self.root().join("home");
        let system = match &self.system {
            Some(f) => ("GIT_CONFIG_SYSTEM", f.clone()),
            None => ("GIT_CONFIG_NOSYSTEM", PathBuf::from("1")),
        };
        vec![
            ("GIT_CONFIG_GLOBAL", self.gitconfig()),
            system,
            ("HOME", home.clone()),
            ("USERPROFILE", home),
            ("RPG_HOME", self.root().join("rpghome")),
        ]
    }

    fn genv(&self) -> GitEnv {
        self.vars().into_iter().fold(GitEnv::inherit(), |g, (k, v)| g.with(k, v))
    }

    fn git(&self, dir: &Path, args: &[&str]) -> Output {
        let mut c = Command::new("git");
        c.arg("-C").arg(dir).args(args).env_remove("RPG_INTERNAL");
        for (k, v) in self.vars() {
            c.env(k, v);
        }
        c.output().unwrap()
    }

    fn git_ok(&self, dir: &Path, args: &[&str]) -> String {
        let o = self.git(dir, args);
        assert!(o.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    }

    fn global_hooks_path(&self) -> Option<String> {
        let o = self.git(self.root(), &["config", "--global", "--get", "core.hooksPath"]);
        o.status.success().then(|| String::from_utf8_lossy(&o.stdout).trim().to_string())
    }

    /// What git actually uses outside any repo (system + global, following includes).
    fn effective_hooks_path(&self) -> Option<String> {
        let o = self.git(self.root(), &["config", "--includes", "--get", "core.hooksPath"]);
        o.status.success().then(|| String::from_utf8_lossy(&o.stdout).trim().to_string())
    }

    fn repo(&self, name: &str) -> PathBuf {
        let d = self.root().join(name);
        std::fs::create_dir_all(&d).unwrap();
        self.git_ok(&d, &["init", "-q"]);
        std::fs::write(d.join("a.txt"), "1\n").unwrap();
        self.git_ok(&d, &["add", "."]);
        d
    }

    fn install(&self, rpg_bin: &Path) {
        install::install_git_hooks(&self.paths, rpg_bin, &self.genv()).unwrap();
    }
}

fn write_hook(path: &Path, body: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

fn slash(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

fn poll_file(p: &Path) -> String {
    let start = Instant::now();
    loop {
        if let Ok(s) = std::fs::read_to_string(p) {
            if !s.is_empty() {
                return s;
            }
        }
        assert!(start.elapsed() < Duration::from_secs(5), "timed out waiting for {}", p.display());
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn failing_repo_precommit_still_blocks_commit() {
    let sb = Sandbox::new();
    let repo = sb.repo("r");
    write_hook(&repo.join(".git/hooks/pre-commit"), "exit 1");
    sb.install(&sb.root().join("nope"));
    assert!(sb.global_hooks_path().is_some());
    let o = sb.git(&repo, &["commit", "-q", "-m", "x"]);
    assert!(!o.status.success(), "repo pre-commit hook must still block the commit");
}

#[test]
fn commit_succeeds_when_rpg_binary_missing() {
    let sb = Sandbox::new();
    let repo = sb.repo("r");
    sb.install(&sb.root().join("nope"));
    sb.git_ok(&repo, &["commit", "-q", "-m", "x"]);
    assert_eq!(sb.git_ok(&repo, &["rev-list", "--count", "HEAD"]), "1");
}

#[test]
fn pre_push_passes_stdin_and_exit_code() {
    let sb = Sandbox::new();
    let repo = sb.repo("r");
    sb.git_ok(&repo, &["commit", "-q", "-m", "x"]);
    let remote = sb.root().join("remote.git");
    sb.git_ok(sb.root(), &["init", "-q", "--bare", &slash(&remote)]);
    let got = sb.root().join("prepush-stdin.txt");
    write_hook(&repo.join(".git/hooks/pre-push"), &format!("cat > '{}'\nexit 1", slash(&got)));
    // A stand-in rpg that records how it was called; proves our emit runs without eating stdin.
    let fake = sb.root().join("fake-rpg");
    let calls = sb.root().join("fake-calls.txt");
    write_hook(&fake, &format!("echo \"$@\" >> '{}'", slash(&calls)));
    sb.install(&fake);

    let o = sb.git(&repo, &["push", "-q", &slash(&remote), "HEAD:refs/heads/main"]);
    assert!(!o.status.success(), "repo pre-push exit 1 must fail the push");
    let stdin = std::fs::read_to_string(&got).unwrap();
    assert!(stdin.contains("refs/heads/main"), "pre-push stdin was: {stdin:?}");
    let call = poll_file(&calls);
    assert!(call.contains("emit push --repo"), "fake rpg called with: {call:?}");
    assert!(call.contains(&format!("--remote {}", slash(&remote))), "fake rpg called with: {call:?}");
}

/// A repo with one committed LFS file and an `origin` remote, set up with rpg's hooks installed
/// (so git-lfs could not install its own). `None`, skipping the test, if git-lfs is missing.
fn lfs_repo(sb: &Sandbox, config: &[(&str, &str)]) -> Option<(PathBuf, PathBuf)> {
    if !sb.git(sb.root(), &["lfs", "version"]).status.success() {
        assert!(std::env::var_os("CI").is_none(), "CI must have git-lfs");
        eprintln!("skipped: git-lfs is not installed");
        return None;
    }
    sb.install(&sb.root().join("nope"));
    sb.git_ok(sb.root(), &["lfs", "install", "--skip-repo"]); // filters only, in the temp global config
    let remote = sb.root().join("remote.git");
    sb.git_ok(sb.root(), &["init", "-q", "--bare", &slash(&remote)]);
    let repo = sb.repo("r");
    for (k, v) in config {
        sb.git_ok(&repo, &["config", k, v]);
    }
    sb.git_ok(&repo, &["remote", "add", "origin", &format!("file:///{}", slash(&remote).trim_start_matches('/'))]);
    sb.git_ok(&repo, &["lfs", "track", "*.bin"]);
    std::fs::write(repo.join("x.bin"), "big\n").unwrap();
    sb.git_ok(&repo, &["add", "."]);
    sb.git_ok(&repo, &["commit", "-q", "-m", "x"]);
    assert!(!repo.join(".git/hooks/pre-push").exists(), "precondition: no LFS hook in the repo");
    Some((repo, remote))
}

fn count_files(dir: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else { return 0 };
    entries.map(|e| e.unwrap().path()).map(|p| if p.is_dir() { count_files(&p) } else { 1 }).sum()
}

#[test]
fn push_uploads_lfs_objects_without_a_repo_hook() {
    let sb = Sandbox::new();
    let Some((repo, remote)) = lfs_repo(&sb, &[]) else { return };
    sb.git_ok(&repo, &["push", "-q", "origin", "HEAD"]);
    assert_eq!(count_files(&remote.join("lfs/objects")), 1);
}

#[test]
fn push_uploads_lfs_objects_with_custom_storage() {
    // lfs.storage moves LFS's files out of the git dir, so there is no .git/lfs to go by.
    let sb = Sandbox::new();
    let store = slash(&sb.root().join("store"));
    let Some((repo, remote)) = lfs_repo(&sb, &[("lfs.storage", &store)]) else { return };
    assert!(!repo.join(".git/lfs").exists(), "precondition");
    sb.git_ok(&repo, &["push", "-q", "origin", "HEAD"]);
    assert_eq!(count_files(&remote.join("lfs/objects")), 1);
}

#[test]
fn failed_lfs_upload_blocks_the_push() {
    let sb = Sandbox::new();
    let Some((repo, remote)) = lfs_repo(&sb, &[]) else { return };
    std::fs::remove_dir_all(repo.join(".git/lfs/objects")).unwrap();
    std::fs::remove_file(repo.join("x.bin")).unwrap(); // else LFS rebuilds the object from it
    let o = sb.git(&repo, &["push", "-q", "origin", "HEAD"]);
    assert!(!o.status.success(), "a push whose LFS object can't be uploaded must fail");
    assert_eq!(sb.git_ok(&remote, &["for-each-ref"]), "", "no ref may reach the remote");
}

/// Every shim's name and content.
fn shims(sb: &Sandbox) -> Vec<(String, String)> {
    let mut v: Vec<_> = std::fs::read_dir(sb.paths.git_hooks())
        .unwrap()
        .map(|e| e.unwrap())
        .map(|e| (e.file_name().into_string().unwrap(), std::fs::read_to_string(e.path()).unwrap()))
        .collect();
    v.sort();
    v
}

/// Rewrite every shim as another rpg version would have left it.
fn restamp(sb: &Sandbox, version_line: &str) {
    for (name, text) in shims(sb) {
        let old: String = text
            .lines()
            .map(|l| if l.starts_with("# rpg version: ") { version_line } else { l })
            .filter(|l| !l.is_empty())
            .map(|l| format!("{l}\n"))
            .collect();
        write_raw(&sb.paths.git_hooks().join(name), &old);
    }
}

fn write_raw(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap(); // keeps the mode of an existing file
}

#[test]
fn refresh_updates_old_shims_and_keeps_their_paths() {
    let sb = Sandbox::new();
    let prev = sb.root().join("it's my hooks");
    write_hook(&prev.join("pre-commit"), "exit 1");
    sb.git_ok(sb.root(), &["config", "--global", "core.hooksPath", &slash(&prev)]);
    sb.install(&sb.root().join("installed rpg"));
    let want = shims(&sb);
    let config = std::fs::read(sb.gitconfig()).unwrap();
    restamp(&sb, ""); // 0.20.2 and older had no version line
    std::fs::remove_file(sb.paths.git_hooks().join("post-merge")).unwrap();
    write_raw(&sb.paths.git_hooks().join("post-index-change"), "retired\n");

    assert_eq!(install::refresh_git_hooks(&sb.paths, &sb.genv()).unwrap(), install::HOOK_NAMES.len());
    assert_eq!(shims(&sb), want, "same shims as a fresh install, with the paths they had");
    assert_eq!(std::fs::read(sb.gitconfig()).unwrap(), config, "git config must be untouched");
    let o = sb.git(&sb.repo("r"), &["commit", "-q", "-m", "x"]);
    assert!(!o.status.success(), "refreshed shims still run and chain");

    assert_eq!(install::refresh_git_hooks(&sb.paths, &sb.genv()).unwrap(), 0, "nothing left to do");
}

#[test]
fn refresh_repairs_shims_overwritten_by_git_lfs() {
    let sb = Sandbox::new();
    sb.install(&sb.root().join("nope"));
    let want = shims(&sb);
    for hook in ["pre-push", "post-checkout", "post-commit", "post-merge"] {
        write_raw(&sb.paths.git_hooks().join(hook), &format!("#!/bin/sh\ngit lfs {hook} \"$@\"\n"));
    }
    assert_eq!(install::refresh_git_hooks(&sb.paths, &sb.genv()).unwrap(), 4);
    assert_eq!(shims(&sb), want);
}

#[test]
fn refresh_leaves_newer_shims_alone() {
    let sb = Sandbox::new();
    sb.install(&sb.root().join("nope"));
    restamp(&sb, "# rpg version: 999.0.0");
    let before = shims(&sb);
    assert_eq!(install::refresh_git_hooks(&sb.paths, &sb.genv()).unwrap(), 0);
    assert_eq!(shims(&sb), before);
}

#[test]
fn refresh_does_nothing_unless_our_hooks_are_active() {
    let sb = Sandbox::new();
    assert_eq!(install::refresh_git_hooks(&sb.paths, &sb.genv()).unwrap(), 0, "never installed");
    assert!(!sb.paths.git_hooks().exists());

    sb.install(&sb.root().join("nope"));
    restamp(&sb, "");
    let before = shims(&sb);
    sb.git_ok(sb.root(), &["config", "--global", "core.hooksPath", "C:/corp/hooks"]);
    assert_eq!(install::refresh_git_hooks(&sb.paths, &sb.genv()).unwrap(), 0);
    assert_eq!(shims(&sb), before);
    assert_eq!(sb.global_hooks_path().as_deref(), Some("C:/corp/hooks"));
}

#[test]
fn refresh_fails_without_an_intact_shim() {
    let sb = Sandbox::new();
    sb.install(&sb.root().join("nope"));
    for (name, _) in shims(&sb) {
        write_raw(&sb.paths.git_hooks().join(name), "#!/bin/sh\n");
    }
    let before = shims(&sb);
    assert!(install::refresh_git_hooks(&sb.paths, &sb.genv()).is_err(), "the installed paths are lost");
    assert_eq!(shims(&sb), before);
}

#[test]
fn uninstall_restores_previous_hookspath() {
    let sb = Sandbox::new();
    let prev = slash(&sb.root().join("myhooks"));
    sb.git_ok(sb.root(), &["config", "--global", "core.hooksPath", &prev]);
    sb.install(&sb.root().join("nope"));
    sb.install(&sb.root().join("nope")); // re-install must not record our own dir as "previous"
    let ours = sb.global_hooks_path().unwrap();
    assert_ne!(ours, prev);
    install::uninstall_git_hooks(&sb.paths, &sb.genv()).unwrap();
    assert_eq!(sb.global_hooks_path().as_deref(), Some(prev.as_str()));
}

#[test]
fn uninstall_unsets_when_nothing_was_set() {
    let sb = Sandbox::new();
    sb.install(&sb.root().join("nope"));
    assert!(sb.global_hooks_path().is_some());
    assert!(install::uninstall_git_hooks(&sb.paths, &sb.genv()).unwrap(), "something was removed");
    assert_eq!(sb.global_hooks_path(), None);
}

#[test]
fn uninstall_when_not_installed_is_a_noop() {
    let sb = Sandbox::new();
    assert!(!install::uninstall_git_hooks(&sb.paths, &sb.genv()).unwrap(), "nothing to remove");
    assert_eq!(sb.global_hooks_path(), None);
}

#[test]
fn uninstall_refuses_someone_elses_hookspath() {
    let sb = Sandbox::new();
    let theirs = slash(&sb.root().join("theirs"));
    sb.git_ok(sb.root(), &["config", "--global", "core.hooksPath", &theirs]);
    let e = install::uninstall_git_hooks(&sb.paths, &sb.genv()).unwrap_err();
    assert!(format!("{e:#}").contains("not rpg's"), "{e:#}");
    assert_eq!(sb.global_hooks_path().as_deref(), Some(theirs.as_str()));
}

#[test]
fn chains_to_previous_global_hookspath() {
    let sb = Sandbox::new();
    let prev = sb.root().join("myhooks");
    write_hook(&prev.join("pre-commit"), "exit 1");
    sb.git_ok(sb.root(), &["config", "--global", "core.hooksPath", &slash(&prev)]);
    sb.install(&sb.root().join("nope"));
    sb.install(&sb.root().join("nope"));
    let repo = sb.repo("r");
    let o = sb.git(&repo, &["commit", "-q", "-m", "x"]);
    assert!(!o.status.success(), "previous global pre-commit must still block the commit");
}

#[test]
fn push_to_checkout_keeps_default_update_instead() {
    // Git skips its built-in updateInstead logic whenever a push-to-checkout hook exists,
    // so our shim must reproduce it when the repo has no hook of its own.
    let sb = Sandbox::new();
    let target = sb.repo("target");
    sb.git_ok(&target, &["commit", "-q", "-m", "x"]);
    sb.git_ok(&target, &["config", "receive.denyCurrentBranch", "updateInstead"]);
    let clone = sb.root().join("clone");
    sb.git_ok(sb.root(), &["clone", "-q", &slash(&target), &slash(&clone)]);
    sb.install(&sb.root().join("nope"));
    std::fs::write(clone.join("b.txt"), "new\n").unwrap();
    sb.git_ok(&clone, &["add", "."]);
    sb.git_ok(&clone, &["commit", "-q", "-m", "y"]);
    sb.git_ok(&clone, &["push", "-q", "origin", "HEAD:main"]);
    assert_eq!(std::fs::read_to_string(target.join("b.txt")).unwrap(), "new\n");
}

#[test]
fn shims_cover_every_hook_with_lf_endings() {
    let sb = Sandbox::new();
    sb.install(&sb.root().join("nope"));
    for name in install::HOOK_NAMES {
        let s = std::fs::read_to_string(sb.paths.git_hooks().join(name)).unwrap();
        assert!(s.starts_with("#!/bin/sh\n"), "{name}");
        assert!(!s.contains('\r'), "{name} has CR");
        assert!(!s.contains("__"), "{name} has an unsubstituted placeholder");
    }
    assert_eq!(install::HOOK_NAMES.len(), 25);
    for skipped in ["reference-transaction", "post-index-change"] {
        assert!(!install::HOOK_NAMES.contains(&skipped), "{skipped} must not be shimmed (too hot)");
        assert!(!sb.paths.git_hooks().join(skipped).exists());
    }
}

#[test]
fn claude_settings_merge_preserves_and_is_idempotent() {
    let tmp = tempfile::tempdir().unwrap();
    let settings = tmp.path().join("settings.json");
    let stop = serde_json::json!([{ "hooks": [{ "type": "command", "command": "echo stop" }] }]);
    let orig = serde_json::json!({ "model": "opus", "hooks": { "Stop": stop } });
    let orig_text = serde_json::to_string_pretty(&orig).unwrap();
    std::fs::write(&settings, &orig_text).unwrap();
    let bin = tmp.path().join("bin").join("rpg.exe");

    install::install_claude_hooks(&settings, &bin, None).unwrap();
    install::install_claude_hooks(&settings, &bin, None).unwrap();
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&settings).unwrap()).unwrap();
    assert_eq!(v["model"], "opus");
    assert_eq!(v["hooks"]["Stop"], stop);
    let rpg_cmds = |ev: &str| -> Vec<String> {
        v["hooks"][ev]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|g| g["hooks"].as_array().unwrap().iter())
            .map(|h| h["command"].as_str().unwrap().to_string())
            .filter(|c| c.contains("emit claude-session-"))
            .collect()
    };
    let start = rpg_cmds("SessionStart");
    assert_eq!(start, vec![format!("\"{}\" emit claude-session-start", slash(&bin))]);
    assert_eq!(rpg_cmds("SessionEnd").len(), 1);
    assert_eq!(v["hooks"]["SessionStart"][0]["hooks"][0]["type"], "command");
    let backup = std::fs::read_to_string(tmp.path().join("settings.json.rpg-backup")).unwrap();
    assert_eq!(backup, orig_text, "backup must be the pre-install file, even after a second install");

    assert!(install::uninstall_claude_hooks(&settings).unwrap(), "entries removed");
    assert!(!install::uninstall_claude_hooks(&settings).unwrap(), "second uninstall finds nothing");
    let raw = std::fs::read_to_string(&settings).unwrap();
    assert!(!raw.contains("emit claude-session-"), "{raw}");
    let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(v["model"], "opus");
    assert_eq!(v["hooks"]["Stop"], stop);
}

#[test]
fn claude_install_creates_missing_settings() {
    let tmp = tempfile::tempdir().unwrap();
    let settings = tmp.path().join(".claude").join("settings.json");
    install::install_claude_hooks(&settings, Path::new("/x/rpg"), None).unwrap();
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&settings).unwrap()).unwrap();
    assert_eq!(v["hooks"]["SessionEnd"][0]["hooks"][0]["command"], "\"/x/rpg\" emit claude-session-end");
}

#[test]
fn claude_install_bakes_rpg_home_into_command() {
    let tmp = tempfile::tempdir().unwrap();
    let settings = tmp.path().join("settings.json");
    install::install_claude_hooks(&settings, Path::new("/x/rpg"), Some(Path::new(r"C:\scratch\rpg home"))).unwrap();
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&settings).unwrap()).unwrap();
    assert_eq!(
        v["hooks"]["SessionStart"][0]["hooks"][0]["command"],
        "\"/x/rpg\" emit claude-session-start --home \"C:/scratch/rpg home\""
    );
    // Characters that cmd.exe or bash would expand inside double quotes are refused.
    for bad in ["a\"b", "a$b", "a`b", "a%b"] {
        assert!(install::install_claude_hooks(&settings, Path::new("/x/rpg"), Some(Path::new(bad))).is_err(), "{bad}");
    }
}

#[test]
fn claude_install_refuses_to_clobber_invalid_json() {
    let tmp = tempfile::tempdir().unwrap();
    let settings = tmp.path().join("settings.json");
    std::fs::write(&settings, "{ not json").unwrap();
    assert!(install::install_claude_hooks(&settings, Path::new("/x/rpg"), None).is_err());
    assert_eq!(std::fs::read_to_string(&settings).unwrap(), "{ not json");
}

#[test]
fn hookspath_from_global_include_is_chained_and_restored() {
    let sb = Sandbox::new();
    let corp = sb.root().join("corp hooks");
    write_hook(&corp.join("pre-commit"), "exit 1");
    std::fs::write(sb.root().join("inc.cfg"), format!("[core]\n\thooksPath = {}\n", slash(&corp))).unwrap();
    // The include sits first (as org-managed includes usually do), so our value, added to the
    // existing [core] section below it, takes precedence.
    let rest = std::fs::read_to_string(sb.gitconfig()).unwrap();
    std::fs::write(sb.gitconfig(), format!("[include]\n\tpath = inc.cfg\n{rest}")).unwrap();
    assert_eq!(sb.global_hooks_path(), None, "precondition: only visible through the include");
    assert_eq!(sb.effective_hooks_path(), Some(slash(&corp)));

    sb.install(&sb.root().join("nope"));
    assert_ne!(sb.effective_hooks_path(), Some(slash(&corp)));
    let repo = sb.repo("r");
    let o = sb.git(&repo, &["commit", "-q", "-m", "x"]);
    assert!(!o.status.success(), "included corp pre-commit must still block the commit");

    install::uninstall_git_hooks(&sb.paths, &sb.genv()).unwrap();
    assert_eq!(sb.global_hooks_path(), None);
    assert_eq!(sb.effective_hooks_path(), Some(slash(&corp)));
}

#[test]
fn hookspath_from_system_config_is_chained() {
    let corp = tempfile::tempdir().unwrap();
    write_hook(&corp.path().join("pre-commit"), "exit 1");
    let sb = Sandbox::with_system(&format!("[core]\n\thooksPath = {}\n", slash(corp.path())));
    sb.install(&sb.root().join("nope"));
    let repo = sb.repo("r");
    let o = sb.git(&repo, &["commit", "-q", "-m", "x"]);
    assert!(!o.status.success(), "system pre-commit must still block the commit");
    install::uninstall_git_hooks(&sb.paths, &sb.genv()).unwrap();
    assert_eq!(sb.global_hooks_path(), None, "system value must not be copied into global");
    assert_eq!(sb.effective_hooks_path(), Some(slash(corp.path())));
}

#[test]
fn conditional_include_setting_hookspath_makes_install_refuse() {
    let sb = Sandbox::new();
    std::fs::write(sb.root().join("work.cfg"), "[core]\n\thooksPath = C:/corp/hooks\n").unwrap();
    sb.append_gitconfig("[includeIf \"gitdir:~/work/\"]\n\tpath = work.cfg\n");
    let before = std::fs::read(sb.gitconfig()).unwrap();
    let err = install::install_git_hooks(&sb.paths, &sb.root().join("nope"), &sb.genv()).unwrap_err();
    assert!(format!("{err:#}").contains("includeIf"), "{err:#}");
    assert_eq!(std::fs::read(sb.gitconfig()).unwrap(), before, "global config must be untouched");
}

#[test]
fn conditional_include_without_hookspath_is_fine() {
    let sb = Sandbox::new();
    std::fs::write(sb.root().join("work.cfg"), "[user]\n\temail = w@example.com\n").unwrap();
    sb.append_gitconfig("[includeIf \"gitdir:~/work/\"]\n\tpath = work.cfg\n");
    sb.install(&sb.root().join("nope"));
    assert!(sb.global_hooks_path().is_some());
}

#[test]
fn install_rolls_back_when_a_later_include_shadows_ours() {
    let sb = Sandbox::new();
    std::fs::write(sb.root().join("inc.cfg"), "[core]\n\thooksPath = C:/corp/hooks\n").unwrap();
    sb.append_gitconfig("[include]\n\tpath = inc.cfg\n"); // after [core]: our value can't win
    let err = install::install_git_hooks(&sb.paths, &sb.root().join("nope"), &sb.genv()).unwrap_err();
    assert!(format!("{err:#}").contains("shadow"), "{err:#}");
    assert_eq!(sb.global_hooks_path(), None);
    assert_eq!(sb.effective_hooks_path().as_deref(), Some("C:/corp/hooks"));
}

#[test]
fn linked_worktree_chains_to_main_repo_hook() {
    let sb = Sandbox::new();
    let repo = sb.repo("r");
    sb.git_ok(&repo, &["commit", "-q", "-m", "x"]);
    let wt = sb.root().join("wt");
    sb.git_ok(&repo, &["worktree", "add", "-q", &slash(&wt)]);
    write_hook(&repo.join(".git/hooks/pre-commit"), "exit 1");
    sb.install(&sb.root().join("nope"));
    std::fs::write(wt.join("b.txt"), "b\n").unwrap();
    sb.git_ok(&wt, &["add", "."]);
    let o = sb.git(&wt, &["commit", "-q", "-m", "y"]);
    assert!(!o.status.success(), "main repo pre-commit must run for a linked worktree commit");
}

#[test]
fn rebase_emits_no_commit_events() {
    let sb = Sandbox::new();
    let repo = sb.repo("r");
    sb.git_ok(&repo, &["commit", "-q", "-m", "base"]);
    sb.git_ok(&repo, &["checkout", "-q", "-b", "side"]);
    for f in ["s1", "s2"] {
        std::fs::write(repo.join(f), "s\n").unwrap();
        sb.git_ok(&repo, &["add", "."]);
        sb.git_ok(&repo, &["commit", "-q", "-m", f]);
    }
    sb.git_ok(&repo, &["checkout", "-q", "main"]);
    std::fs::write(repo.join("m1"), "m\n").unwrap();
    sb.git_ok(&repo, &["add", "."]);
    sb.git_ok(&repo, &["commit", "-q", "-m", "m1"]);
    sb.git_ok(&repo, &["checkout", "-q", "side"]);

    let calls = sb.root().join("fake-calls.txt");
    let fake = sb.root().join("fake-rpg");
    write_hook(&fake, &format!("echo \"$1 $2\" >> '{}'", slash(&calls)));
    sb.install(&fake);
    sb.git_ok(&repo, &["rebase", "-q", "main"]);
    assert_eq!(sb.git_ok(&repo, &["rev-list", "--count", "main..side"]), "2");
    std::thread::sleep(Duration::from_millis(500));

    std::fs::write(repo.join("after"), "a\n").unwrap();
    sb.git_ok(&repo, &["add", "."]);
    sb.git_ok(&repo, &["commit", "-q", "-m", "after"]);
    poll_file(&calls);
    std::thread::sleep(Duration::from_millis(300));
    let got = std::fs::read_to_string(&calls).unwrap();
    let commits = got.lines().filter(|l| *l == "emit commit").count();
    assert_eq!(commits, 1, "calls: {got:?}");
}

/// Wait until `calls` has at least `n` lines, then a little longer to catch any extra.
fn calls_after(calls: &Path, n: usize) -> Vec<String> {
    let start = Instant::now();
    loop {
        let got = std::fs::read_to_string(calls).unwrap_or_default();
        if got.lines().count() >= n {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(5), "timed out waiting for {n} calls: {got:?}");
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_millis(400));
    std::fs::read_to_string(calls).unwrap().lines().map(str::to_string).collect()
}

#[test]
fn resolved_merge_conflict_emits_once_with_its_files() {
    let sb = Sandbox::new();
    let repo = sb.repo("r");
    std::fs::write(repo.join("f"), "base\n").unwrap();
    std::fs::write(repo.join("g"), "base\n").unwrap();
    sb.git_ok(&repo, &["add", "."]);
    sb.git_ok(&repo, &["commit", "-q", "-m", "base"]);
    sb.git_ok(&repo, &["checkout", "-q", "-b", "side"]);
    std::fs::write(repo.join("f"), "side\n").unwrap();
    std::fs::write(repo.join("g"), "side\n").unwrap();
    sb.git_ok(&repo, &["commit", "-q", "-am", "side"]);
    sb.git_ok(&repo, &["checkout", "-q", "-b", "clean", "main"]);
    std::fs::write(repo.join("h"), "clean\n").unwrap();
    sb.git_ok(&repo, &["add", "."]);
    sb.git_ok(&repo, &["commit", "-q", "-m", "clean"]);
    sb.git_ok(&repo, &["checkout", "-q", "main"]);
    std::fs::write(repo.join("f"), "main\n").unwrap();
    std::fs::write(repo.join("g"), "main\n").unwrap();
    sb.git_ok(&repo, &["commit", "-q", "-am", "main"]);
    let side = sb.git_ok(&repo, &["rev-parse", "side"]);

    // The fake logs each call; for merge-conflict, the marker it was handed (args: emit
    // merge-conflict --repo R --hash H --marker M), which it consumes like rpg does.
    let calls = sb.root().join("fake-calls.txt");
    let fake = sb.root().join("fake-rpg");
    let log = slash(&calls);
    write_hook(
        &fake,
        &format!(
            "if [ \"$2\" = merge-conflict ]; then echo \"merge-conflict $(tr '\n' ' ' < \"$8\")\" >> '{log}'; rm -f \"$8\"; \
             else echo \"$1 $2\" >> '{log}'; fi"
        ),
    );
    sb.install(&fake);
    let conflict = |commit: &[&str]| {
        let o = sb.git(&repo, &["merge", "side"]);
        assert!(!o.status.success(), "merge should stop on conflicts");
        std::fs::write(repo.join("f"), "resolved\n").unwrap();
        std::fs::write(repo.join("g"), "resolved\n").unwrap();
        sb.git_ok(&repo, &["add", "."]);
        sb.git_ok(&repo, commit);
    };
    let expected = format!("merge-conflict {side} f g ");

    // Concluded with the prepared message.
    conflict(&["commit", "-q", "--no-edit"]);
    let got = calls_after(&calls, 2);
    assert_eq!(got.iter().filter(|l| **l == "emit commit").count(), 1, "{got:?}");
    assert_eq!(got.iter().filter(|l| l.starts_with("merge-conflict")).collect::<Vec<_>>(), [&expected], "{got:?}");
    assert!(!repo.join(".git/rpg-conflict").exists());

    // Concluded with `-m`: git passes source "message" and no conflict list, but MERGE_MSG has it.
    sb.git_ok(&repo, &["reset", "-q", "--hard", "HEAD~1"]);
    std::fs::remove_file(&calls).unwrap();
    conflict(&["commit", "-q", "-m", "resolved it"]);
    let got = calls_after(&calls, 2);
    assert_eq!(got.iter().filter(|l| l.starts_with("merge-conflict")).collect::<Vec<_>>(), [&expected], "{got:?}");
    sb.git_ok(&repo, &["reset", "-q", "--hard", "HEAD~1"]);

    // Aborted, then an unrelated commit; a clean --no-ff merge; an auto-merge. None count.
    std::fs::remove_file(&calls).unwrap();
    assert!(!sb.git(&repo, &["merge", "side"]).status.success());
    sb.git_ok(&repo, &["merge", "--abort"]);
    std::fs::write(repo.join("z"), "z\n").unwrap();
    sb.git_ok(&repo, &["add", "."]);
    sb.git_ok(&repo, &["commit", "-q", "-m", "z"]);
    sb.git_ok(&repo, &["merge", "-q", "--no-ff", "--no-edit", "clean"]);
    sb.git_ok(&repo, &["reset", "-q", "--hard", "HEAD~1"]);
    sb.git_ok(&repo, &["merge", "-q", "--no-ff", "--no-commit", "clean"]);
    sb.git_ok(&repo, &["commit", "-q", "--no-edit"]);
    let got = calls_after(&calls, 2);
    assert!(got.iter().all(|l| !l.starts_with("merge-conflict")), "{got:?}");
    assert!(!repo.join(".git/rpg-conflict").exists());
}
