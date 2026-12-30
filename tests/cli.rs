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

/// Needs a desktop session, because it starts the menu bar app.
#[test]
fn the_app_keeps_the_vault_unlocked() {
    let k = Klid::new();
    k.fails(&["lock"], "", "not running");
    // A hotkey that is not one, so that the test does not take over a real one.
    std::fs::write(k.dir().join("config.toml"), "hotkey = \"none\"").unwrap();
    let mut app = k.command(&["app"]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    for _ in 0..100 {
        if k.dir().join("agent.sock").exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let checks = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        assert!(k.ok(&["status"], "").contains("Running, locked"));
        k.fails(&["unlock"], "wrong password", "wrong master password");
        k.ok(&["unlock"], MASTER);
        // No master password from here on.
        k.ok(&["add", "a"], "first");
        assert_eq!(k.ok(&["get", "a"], ""), "first");
        k.ok(&["lock"], "");
        k.fails(&["get", "a"], "", "master password is empty");
        // Any command can unlock the app.
        assert_eq!(k.ok(&["get", "a"], MASTER), "first");
        assert!(k.ok(&["status"], "").contains("unlocked"));
        // Changing the master password locks the app.
        k.ok(&["passwd"], &format!("{MASTER}\nanother long one"));
        assert!(k.ok(&["status"], "").contains("Running, locked"));
        k.ok(&["unlock"], "another long one");
        k.ok(&["stop"], "");
    }));
    if checks.is_err() {
        let _ = app.kill();
    }
    let ended = app.wait().unwrap();
    checks.unwrap();
    assert!(ended.success());
}
