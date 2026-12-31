//! Runs the real program, with a folder and a clipboard of its own.
use std::{
    io::Write,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Command, Stdio},
    time::Duration,
};

const MASTER: &str = "correct horse battery";

struct Klid(tempfile::TempDir);

impl Klid {
    fn new() -> Klid {
        // Short, because the path of a socket is limited to 104 bytes.
        let k = Klid(tempfile::Builder::new().prefix("klid").tempdir().unwrap());
        k.ok(&["init"], MASTER);
        k
    }

    fn dir(&self) -> &Path {
        self.0.path()
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_klid"));
        c.args(args).env("KLID_DIR", self.dir()).env("KLID_PASTEBOARD", self.dir().file_name().unwrap());
        c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        c
    }

    fn run(&self, args: &[&str], input: &str) -> Result<String, String> {
        let mut child = self.command(args).spawn().unwrap();
        // The program may end without reading its input.
        let _ = child.stdin.take().unwrap().write_all(format!("{input}\n").as_bytes());
        let out = child.wait_with_output().unwrap();
        let text = |b: Vec<u8>| String::from_utf8(b).unwrap().trim_end().to_string();
        if out.status.success() { Ok(text(out.stdout)) } else { Err(text(out.stderr)) }
    }

    fn ok(&self, args: &[&str], input: &str) -> String {
        self.run(args, input).unwrap_or_else(|e| panic!("{args:?}: {e}"))
    }

    fn fails(&self, args: &[&str], input: &str, with: &str) {
        let e = self.run(args, input).expect_err("should fail");
        assert!(e.contains(with), "{args:?}: {e}");
    }
}

#[test]
fn entries() {
    let k = Klid::new();
    let with = |second: &str| format!("{MASTER}\n{second}");
    k.ok(&["add", "GitHub", "-u", "ann", "--url", "https://github.com"], &with("pw öne"));
    k.ok(&["add", "GitHub", "-u", "bob", "-g", "32", "--no-symbols"], MASTER);
    k.fails(&["add", "github", "-u", "Ann", "-g"], MASTER, "already exists");

    assert_eq!(k.ok(&["get", "github", "ann"], MASTER), "pw öne");
    let generated = k.ok(&["get", "github", "bob"], MASTER);
    assert!(generated.len() == 32 && generated.chars().all(|c| c.is_ascii_alphanumeric()));
    // Never guesses, and never shows secrets in lists.
    k.fails(&["get", "github"], MASTER, "2 entries match");
    k.fails(&["get", "gitlab"], MASTER, "nothing matches");
    assert_eq!(k.ok(&["ls"], MASTER).lines().count(), 2);
    assert!(!k.ok(&["ls", "--json"], MASTER).contains("pw öne"));
    k.fails(&["ls"], "wrong password", "wrong master password");

    k.ok(&["edit", "github", "ann", "--password", "--notes", "hi"], &with("two"));
    assert_eq!(k.ok(&["get", "github", "ann"], MASTER), "two");
    assert!(k.ok(&["show", "github", "ann"], MASTER).contains("hi"));
    k.fails(&["get", "github", "ann", "--otp"], MASTER, "no one-time code");
    k.ok(&["edit", "github", "ann", "--otp"], &with("JBSWY3DPEHPK3PXP"));
    assert_eq!(k.ok(&["otp", "github", "ann"], MASTER).len(), 6);

    k.ok(&["rm", "github", "bob"], MASTER);
    assert_eq!(k.ok(&["ls"], MASTER).lines().count(), 1);
    assert_eq!(k.ok(&["get", "github"], MASTER), "two");
}

#[test]
fn files_and_master_password() {
    let k = Klid::new();
    let vault = k.dir().join("vault.kdbx");
    let first = std::fs::read(&vault).unwrap();
    k.fails(&["init"], MASTER, "already exists");
    assert_eq!(std::fs::read(&vault).unwrap(), first);
    k.ok(&["add", "a", "-g"], MASTER);
    assert_eq!(std::fs::read(k.dir().join("vault.kdbx.bak")).unwrap(), first);
    for (path, mode) in [("", 0o700), ("vault.kdbx", 0o600), ("vault.kdbx.bak", 0o600)] {
        assert_eq!(std::fs::metadata(k.dir().join(path)).unwrap().permissions().mode() & 0o777, mode, "{path}");
    }

    k.fails(&["passwd"], &format!("{MASTER}\nshort"), "at least 10");
    k.ok(&["passwd"], &format!("{MASTER}\nanother long one"));
    k.fails(&["ls"], MASTER, "wrong master password");
    assert_eq!(k.ok(&["ls"], "another long one"), "a");

    // A damaged vault is refused, and left alone.
    let mut bad = std::fs::read(&vault).unwrap();
    let middle = bad.len() / 2;
    bad[middle] ^= 1;
    std::fs::write(&vault, &bad).unwrap();
    assert!(k.run(&["add", "b", "-g"], "another long one").is_err());
    assert_eq!(std::fs::read(&vault).unwrap(), bad);
}

#[test]
fn changes_at_the_same_time_are_all_kept() {
    let k = Klid::new();
    std::thread::scope(|s| {
        for t in ["a", "b", "c"] {
            let k = &k;
            s.spawn(move || k.ok(&["add", t, "-g"], MASTER));
        }
    });
    assert_eq!(k.ok(&["ls"], MASTER), "a\nb\nc");
}

fn paste(k: &Klid) -> String {
    use objc2_foundation::NSString;
    let name = NSString::from_str(k.dir().file_name().unwrap().to_str().unwrap());
    let pb = objc2_app_kit::NSPasteboard::pasteboardWithName(&name);
    pb.stringForType(unsafe { objc2_app_kit::NSPasteboardTypeString }).map(|s| s.to_string()).unwrap_or_default()
}

#[test]
fn copies_are_cleared() {
    let k = Klid::new();
    std::fs::write(k.dir().join("config.toml"), "clear_after = 2").unwrap();
    k.ok(&["add", "a"], &format!("{MASTER}\nsecret"));
    assert!(k.ok(&["copy", "a"], MASTER).contains("2 seconds"));
    assert_eq!(paste(&k), "secret");
    std::thread::sleep(Duration::from_secs(4));
    assert_eq!(paste(&k), "");
}

/// `brew upgrade` deletes the old program, while the app that runs it goes on.
#[test]
fn copies_are_cleared_after_an_upgrade() {
    let k = Klid::new();
    k.ok(&["add", "a"], &format!("{MASTER}\nsecret"));
    std::fs::write(k.dir().join("config.toml"), "hotkey = \"none\"\nclear_after = 3").unwrap();
    let old = k.dir().join("old");
    std::fs::copy(env!("CARGO_BIN_EXE_klid"), &old).unwrap();
    let mut app = Command::new(&old);
    app.arg("app").env("KLID_DIR", k.dir()).env("KLID_PASTEBOARD", k.dir().file_name().unwrap()).env("KLID_PRESS", "36");
    let mut app = app.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    let wait = |done: &dyn Fn() -> bool| (0..100).any(|_| done() || { std::thread::sleep(Duration::from_millis(50)); false });
    let started = wait(&|| k.dir().join("agent.sock").exists());
    std::fs::remove_file(&old).unwrap();
    let unlocked = started && k.run(&["unlock"], MASTER).is_ok();
    // The windows of other tests can close this one before the key is pressed.
    let copied = unlocked && (0..10).any(|_| {
        let _ = k.run(&["open"], "");
        std::thread::sleep(Duration::from_millis(900));
        paste(&k) == "secret"
    });
    let cleared = wait(&|| paste(&k).is_empty());
    let _ = k.run(&["stop"], "");
    let _ = app.kill();
    app.wait().unwrap();
    assert!(copied && cleared, "copied: {copied}, cleared: {cleared}");
}

fn exit_code(k: &Klid, args: &[&str]) -> Option<i32> {
    k.command(args).stdin(Stdio::null()).output().unwrap().status.code()
}

#[test]
fn for_scripts_and_agents() {
    let k = Klid::new();
    k.ok(&["add", "GitHub", "-u", "ann"], &format!("{MASTER}\nsecret"));
    k.ok(&["add", "GitHub", "-u", "bob", "-g"], MASTER);
    let show = k.ok(&["show", "github", "ann", "--json"], MASTER);
    assert!(!show.contains("secret"));
    let id = serde_json::from_str::<serde_json::Value>(&show).unwrap()["id"].as_str().unwrap().to_string();
    assert_eq!(k.ok(&["get", &id], MASTER), "secret");
    let status: serde_json::Value = serde_json::from_str(&k.ok(&["status", "--json"], "")).unwrap();
    assert_eq!((&status["running"], &status["locked"]), (&false.into(), &true.into()));
    assert_eq!(exit_code(&k, &["ls"]), Some(3), "nobody can type the master password");

    // The command gets the password, and its exit code is passed on.
    let env = format!("TOKEN={id}");
    assert_eq!(k.ok(&["run", "--env", &env, "--", "sh", "-c", "printf %s \"$TOKEN\" | wc -c"], MASTER).trim(), "6");
    let mut c = k.command(&["run", "--env", &env, "--", "sh", "-c", "exit 7"]).spawn().unwrap();
    writeln!(c.stdin.take().unwrap(), "{MASTER}").unwrap();
    assert_eq!(c.wait().unwrap().code(), Some(7));
    for bad in ["TOKEN", "=x", "1A=x", "A B=x", "A="] {
        k.fails(&["run", "--env", bad, "--", "true"], MASTER, "NAME=ENTRY");
    }
    k.fails(&["run", "--env", "A=github", "--", "true"], MASTER, "2 entries match");
    k.fails(&["run", "--env", &env, "--", "/no/such/command"], MASTER, "cannot run");
}

/// Runs `checks` while the app runs. Needs a desktop session.
/// `approve` stands in for the user: "allow", "deny", "space" to press that key, or the seconds until an open question expires.
fn with_app(k: &Klid, approve: &str, settings: &str, checks: impl FnOnce()) {
    // A hotkey that is not one, so that the test does not take over a real one.
    std::fs::write(k.dir().join("config.toml"), format!("hotkey = \"none\"\n{settings}")).unwrap();
    // Left over from the last run, and a sign below that the app is ready.
    let _ = std::fs::remove_file(k.dir().join("agent.sock"));
    let mut app = k.command(&["app"]).env("KLID_APPROVE", approve).env("KLID_STEPS", "approve clear_after=7").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    for _ in 0..100 {
        if k.dir().join("agent.sock").exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let checks = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        checks();
        // Fails if the test has stopped it already.
        let _ = k.run(&["stop"], "");
    }));
    if checks.is_err() {
        let _ = app.kill();
    }
    let ended = app.wait().unwrap();
    checks.unwrap();
    assert!(ended.success());
}

#[test]
fn the_app_keeps_the_vault_unlocked() {
    let k = Klid::new();
    k.fails(&["lock"], "", "not running");
    with_app(&k, "allow", "", || {
        assert!(k.ok(&["status"], "").contains("Running, locked"));
        k.fails(&["unlock"], "wrong password", "wrong master password");
        k.ok(&["unlock"], MASTER);
        // No master password from here on.
        k.ok(&["add", "a"], "first");
        assert_eq!(k.ok(&["get", "a"], ""), "first");
        k.ok(&["lock"], "");
        k.fails(&["get", "a"], "", "the vault is locked");
        assert_eq!(exit_code(&k, &["get", "a"]), Some(3));
        // Any command can unlock the app.
        assert_eq!(k.ok(&["get", "a"], MASTER), "first");
        assert!(k.ok(&["status"], "").contains("unlocked"));
        // Changing the master password locks the app.
        k.ok(&["passwd"], &format!("{MASTER}\nanother long one"));
        assert!(k.ok(&["status"], "").contains("Running, locked"));
        k.ok(&["unlock"], "another long one");
    });
}

#[test]
fn programs_need_approval() {
    let k = Klid::new();
    k.ok(&["add", "a", "--otp"], &format!("{MASTER}\nsecret\nJBSWY3DPEHPK3PXP"));
    let refused = |args: &[&str]| assert_eq!(exit_code(&k, args), Some(4), "{args:?}");
    with_app(&k, "deny", "", || {
        k.ok(&["unlock"], MASTER);
        let id = serde_json::from_str::<serde_json::Value>(&k.ok(&["show", "a", "--json"], "")).unwrap()["id"].as_str().unwrap().to_string();
        for args in [
            &["get", "a"][..], &["get", &id], &["copy", "a"], &["otp", "a"], &["run", "--env", "A=a", "--", "true"],
            // Or else a program could change what a title stands for.
            &["edit", "a", "--title", "b"], &["rm", "a"],
        ] {
            refused(args);
        }
        // Nothing secret, so nothing to ask.
        assert_eq!(k.ok(&["ls"], ""), "a");
        k.ok(&["add", "c", "-g"], "");
    });
    // A real window, which nobody answers.
    with_app(&k, "1", "", || {
        k.ok(&["unlock"], MASTER);
        refused(&["get", "a"]);
        refused(&["get", "c"]);
        // The app still works afterwards.
        assert_eq!(k.ok(&["ls"], "").lines().count(), 2);
    });
    with_app(&k, "deny", "approve = false", || {
        k.ok(&["unlock"], MASTER);
        assert_eq!(k.ok(&["get", "a"], ""), "secret");
    });
}

/// Any program can write to the settings file, but only the user can use the window.
#[test]
fn approvals_are_turned_off_in_the_window_only() {
    let k = Klid::new();
    k.ok(&["add", "a"], &format!("{MASTER}\nsecret"));
    with_app(&k, "deny", "", || {
        k.ok(&["unlock"], MASTER);
        std::fs::write(k.dir().join("config.toml"), "hotkey = \"none\"\napprove = false # by a program").unwrap();
        std::thread::sleep(Duration::from_millis(700));
        assert_eq!(exit_code(&k, &["get", "a"]), Some(4));
        std::fs::write(k.dir().join("config.toml"), "hotkey = \"none\" # mine").unwrap();
        k.ok(&["settings"], "");
        std::thread::sleep(Duration::from_millis(1500));
        assert_eq!(k.ok(&["get", "a"], ""), "secret");
    });
    let file = std::fs::read_to_string(k.dir().join("config.toml")).unwrap();
    assert!(file.contains("# mine") && file.contains("approve = false") && file.contains("clear_after = 7"), "{file}");
}

/// Uses the app like a person: `keys` are pressed in the search window, and `form` is typed into the dialog
/// that opens. Returns what the app reports.
fn in_window(k: &Klid, master: Option<&str>, query: &str, keys: &str, form: &str) -> String {
    let mut c = k.command(&["app"]);
    c.env("KLID_SNAPSHOT", k.dir().join("window.png")).env("KLID_QUERY", query).env("KLID_KEYS", keys).env("KLID_FORM", form);
    if let Some(m) = master {
        c.env("KLID_TYPE_PASSWORD", m);
    }
    let out = c.stdin(Stdio::null()).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stderr).unwrap()
}

#[test]
fn entries_can_be_edited_in_the_window() {
    // Return in an empty Klid creates the vault.
    let k = Klid(tempfile::Builder::new().prefix("klid").tempdir().unwrap());
    let vault = k.dir().join("vault.kdbx");
    assert!(in_window(&k, None, "", "36", "short|short").contains("at least 10"));
    assert!(in_window(&k, None, "", "36", &format!("{MASTER}|{MASTER}x")).contains("not the same"));
    assert!(!vault.exists());
    in_window(&k, None, "", "36", &format!("{MASTER}|{MASTER}"));
    assert_eq!(k.ok(&["ls"], MASTER), "");

    let window = |query: &str, keys: &str, form: &str| in_window(&k, Some(MASTER), query, keys, form);
    let show = |q: &str| serde_json::from_str::<serde_json::Value>(&k.ok(&["show", q, "--json"], MASTER)).unwrap();
    window("", "0n", "GitHub|ann|typed|true|https://github.com|JBSWY3DPEHPK3PXP|a note");
    let i = show("github");
    assert_eq!((&i["username"], &i["url"], &i["notes"], &i["otp"]), (&"ann".into(), &"https://github.com".into(), &"a note".into(), &true.into()));
    assert_eq!(k.ok(&["get", "github"], MASTER), "typed");
    window("", "0n", "GitLab|bob||true|||");
    assert_eq!(k.ok(&["get", "gitlab"], MASTER).len(), 20);
    assert!(window("", "0n", "x|||false|||").contains("type a password"));
    assert!(window("", "0n", " ||p|false|||").contains("title is empty"));
    assert!(window("", "0n", "GitHub|ann|p|false|||").contains("already exists"));

    // Empty secrets are kept, and only the selected entry changes.
    window("github", "0e", "GitHub 2|ann2||false|||");
    let i = show("github 2");
    assert_eq!((&i["username"], &i["url"], &i["otp"]), (&"ann2".into(), &"".into(), &true.into()));
    assert_eq!(k.ok(&["get", "github 2"], MASTER), "typed");
    window("github", "0e", "GitHub 2|ann2||true|||");
    assert_eq!(k.ok(&["get", "github 2"], MASTER).len(), 20);
    window("nothing like this", "0e,51d", "x|||true|||");
    assert_eq!(k.ok(&["ls"], MASTER).lines().count(), 2);
    window("gitlab", "51d", "");
    assert_eq!(k.ok(&["ls"], MASTER).lines().count(), 1);
}

#[test]
fn starts_with_broken_settings() {
    let k = Klid::new();
    let settings = |text: &str| std::fs::write(k.dir().join("config.toml"), text).unwrap();
    let other = k.dir().join("other.kdbx");
    std::fs::rename(k.dir().join("vault.kdbx"), &other).unwrap();
    // The vault is still found, and the rest are the defaults.
    settings(&format!("vault = {other:?}\nlock_afer = 5"));
    let out = in_window(&k, None, "", "", "");
    assert!(out.contains("Using default settings") && out.contains("lock_afer"), "{out}");
    let out = in_window(&k, Some(MASTER), "", "", "");
    assert!(out.contains("Press ⌘N"), "{out}");
    // Nothing says where the vault is, so Return does not offer to create another one.
    settings("vault = ");
    let out = in_window(&k, None, "", "36", &format!("{MASTER}|{MASTER}"));
    assert!(out.contains("Using default settings"), "{out}");
    assert!(!k.dir().join("vault.kdbx").exists());
    // Resetting the settings keeps the vault.
    settings(&format!("vault = {other:?}\nlock_afer = 5"));
    k.ok(&["config", "reset"], "");
    assert!(k.ok(&["config", "get", "vault"], "").ends_with("other.kdbx"));
}

#[test]
fn settings_on_the_command_line() {
    let k = Klid::new();
    k.ok(&["add", "a", "-g"], MASTER);
    // Without the app, only the file changes.
    k.ok(&["config", "set", "clear_after", "5"], "");
    assert_eq!(k.ok(&["config", "get", "clear_after"], ""), "5");
    assert!(k.ok(&["config"], "").contains("clear_after = 5"));
    k.fails(&["config", "set", "clear_after", "soon"], "", "whole number");
    k.fails(&["config", "set", "nope", "1"], "", "no setting named");
    k.fails(&["config", "get", "nope"], "", "no setting named");
    assert!(k.ok(&["config", "get", "vault"], "").ends_with("vault.kdbx"));
    let path = k.ok(&["config", "path"], "");
    k.ok(&["config", "reset"], "");
    assert_eq!(k.ok(&["config", "get", "clear_after"], ""), "30");
    assert!(std::fs::read_to_string(format!("{path}.old")).unwrap().contains("clear_after = 5"));

    let refused = |args: &[&str]| assert_eq!(exit_code(&k, args), Some(4), "{args:?}");
    with_app(&k, "deny", "", || {
        // Also while the vault is locked, because the change would last.
        refused(&["config", "set", "approve", "false"]);
        k.ok(&["unlock"], MASTER);
        refused(&["config", "set", "approve", "false"]);
        refused(&["config", "reset"]);
        refused(&["get", "a"]);
        k.fails(&["config", "set", "nope", "1"], "", "no setting named");
    });
    assert!(!std::fs::read_to_string(&path).unwrap().contains("false"));
    // A real window stays open while the vault is locked, and then expires.
    with_app(&k, "1", "", || {
        let start = std::time::Instant::now();
        refused(&["config", "set", "approve", "false"]);
        assert!(start.elapsed() > Duration::from_millis(900));
    });
    with_app(&k, "allow", "", || {
        k.ok(&["unlock"], MASTER);
        k.fails(&["config", "set", "clear_after", "soon"], "", "whole number");
        k.fails(&["config", "set", "vault", "/no/such.kdbx"], "", "there is no file");
        k.ok(&["config", "set", "clear_after", "9"], "");
        assert_eq!(k.ok(&["config", "get", "clear_after"], ""), "9");
        assert!(k.ok(&["status"], "").contains("unlocked"));
        // Another vault locks this one.
        std::fs::copy(k.dir().join("vault.kdbx"), k.dir().join("other.kdbx")).unwrap();
        k.ok(&["config", "set", "vault", k.dir().join("other.kdbx").to_str().unwrap()], "");
        assert!(k.ok(&["status"], "").contains("Running, locked"));
    });
    assert!(k.ok(&["config", "get", "vault"], "").ends_with("other.kdbx"));
}

/// Quitting or locking must not wait for an answer.
#[test]
fn an_open_question_does_not_block_the_app() {
    let k = Klid::new();
    k.ok(&["add", "a", "-g"], MASTER);
    with_app(&k, "60", "", || {
        k.ok(&["unlock"], MASTER);
        let ask = || k.command(&["get", "a"]).stdin(Stdio::null()).spawn().unwrap();
        let first = ask();
        std::thread::sleep(Duration::from_millis(1200));
        k.ok(&["lock"], "");
        let out = first.wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(4), "{out:?}");
        k.ok(&["unlock"], MASTER);
        let second = ask();
        std::thread::sleep(Duration::from_millis(1200));
        k.ok(&["stop"], "");
        let out = second.wait_with_output().unwrap();
        assert!(!out.status.success(), "{out:?}");
    });
}

/// The question takes the keyboard while the user may be typing.
#[test]
fn typing_does_not_approve() {
    let k = Klid::new();
    k.ok(&["add", "a", "-g"], MASTER);
    with_app(&k, "space", "", || {
        k.ok(&["unlock"], MASTER);
        assert_eq!(exit_code(&k, &["get", "a"]), Some(4));
    });
}

/// Homebrew's folders: each version in a folder of its own, and a link to the current one.
#[test]
fn the_skill_follows_upgrades() {
    use std::{fs, os::unix::fs::symlink, path::Path};
    let (brew, home) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let real = fs::read_to_string("skills/klid/SKILL.md").unwrap();
    let app = |version: &str| brew.path().join(format!("Cellar/klid/{version}/Klid.app/Contents"));
    let use_version = |version: &str| {
        fs::create_dir_all(app(version).join("MacOS")).unwrap();
        fs::create_dir_all(app(version).join("Resources/skills/klid")).unwrap();
        fs::copy(env!("CARGO_BIN_EXE_klid"), app(version).join("MacOS/Klid")).unwrap();
        fs::write(app(version).join("Resources/skills/klid/SKILL.md"), format!("{real}{version}")).unwrap();
        fs::create_dir_all(brew.path().join("opt")).unwrap();
        let _ = fs::remove_file(brew.path().join("opt/klid"));
        symlink(brew.path().join("Cellar/klid").join(version), brew.path().join("opt/klid")).unwrap();
    };
    let run = |program: &Path, args: &[&str]| {
        let out = Command::new(program).arg("skill").args(args).env("HOME", home.path()).output().unwrap();
        let text = String::from_utf8(out.stdout).unwrap() + &String::from_utf8(out.stderr).unwrap();
        if out.status.success() { Ok(text) } else { Err(text) }
    };
    use_version("1");
    let one = app("1").join("MacOS/Klid");
    assert!(run(&one, &["install"]).unwrap_err().contains("no AI agent was found"));
    for agent in [".claude", ".codex", ".copilot"] {
        fs::create_dir(home.path().join(agent)).unwrap();
    }
    let (claude, shared) = (home.path().join(".claude/skills/klid"), home.path().join(".agents/skills/klid"));
    let read = |p: &Path| fs::read_to_string(p.join("SKILL.md")).unwrap();
    assert_eq!(run(&one, &["install"]).unwrap().lines().count(), 2);
    assert!(read(&claude).ends_with('1') && read(&shared).ends_with('1'));

    // An upgrade, which deletes the old version.
    use_version("2");
    fs::remove_dir_all(brew.path().join("Cellar/klid/1")).unwrap();
    assert!(read(&claude).ends_with('2') && read(&shared).ends_with('2'));
    let two = app("2").join("MacOS/Klid");
    run(&two, &["install"]).unwrap();

    // Removing takes away the links, and nothing in the app.
    run(&two, &["remove"]).unwrap();
    assert!(!claude.is_symlink() && !shared.is_symlink());
    assert!(app("2").join("Resources/skills/klid/SKILL.md").exists());
    assert!(run(&two, &["remove"]).unwrap_err().contains("not installed"));

    // A link is left over when the app is uninstalled first.
    run(&two, &["install"]).unwrap();
    let plain = Path::new(env!("CARGO_BIN_EXE_klid"));
    fs::remove_dir_all(brew.path().join("Cellar")).unwrap();
    assert!(claude.is_symlink() && !claude.exists());
    run(plain, &["remove"]).unwrap();
    assert!(!claude.is_symlink());

    // Without an app there is nothing to link to.
    assert!(run(plain, &["install"]).unwrap_err().contains("--copy"));
    run(plain, &["install", "--copy"]).unwrap();
    assert_eq!(read(&claude), real);
    // Changes by the user, and strangers, are not touched. Neither is anything else then.
    fs::write(claude.join("SKILL.md"), format!("{real}mine")).unwrap();
    assert!(run(plain, &["install", "--copy"]).unwrap_err().contains("your changes"));
    fs::write(claude.join("SKILL.md"), "stranger").unwrap();
    assert!(run(plain, &["install", "--copy"]).unwrap_err().contains("different skill"));
    run(plain, &["remove"]).unwrap();
    assert!(read(&claude) == "stranger" && !shared.exists());

    let other = home.path().join("other");
    run(plain, &["install", "--copy", "--to", other.to_str().unwrap()]).unwrap();
    assert_eq!(read(&other.join("klid")), real);
    run(plain, &["remove", "--from", other.to_str().unwrap()]).unwrap();
    assert!(!other.join("klid").exists());
    assert_eq!(run(plain, &[]).unwrap().trim(), real.trim());
}
