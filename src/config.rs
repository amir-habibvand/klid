//! Settings and file locations.
use anyhow::{Context, Result};
use serde::Deserialize;
use std::{
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::PathBuf,
};

pub const DEFAULT: &str = r#"# Klid settings. Restart Klid after a change: klid stop && klid start

# The vault, in KeePass format (KDBX 4). Leave it out to use vault.kdbx in this folder.
# vault = "~/Documents/passwords.kdbx"

# Opens the search window.
hotkey = "ctrl+shift+KeyK"

# Seconds until a copied password is cleared from the clipboard. 0 means never.
clear_after = 30

# Minutes without use until the vault locks. 0 means only when the screen locks or the Mac sleeps.
lock_after = 10

# Ask in a window before a program, such as an AI agent or `klid get`, reads a password or
# one-time code from the unlocked vault, or changes or deletes an entry. The search window never asks.
approve = true
"#;

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub vault: Option<String>,
    pub hotkey: String,
    pub clear_after: u64,
    pub lock_after: u64,
    pub approve: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config { vault: None, hotkey: "ctrl+shift+KeyK".into(), clear_after: 30, lock_after: 10, approve: true }
    }
}

fn home() -> Result<PathBuf> {
    Ok(PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?))
}

/// Klid's folder, which only the user can open. `KLID_DIR` replaces it.
pub fn data_dir() -> Result<PathBuf> {
    let dir = match std::env::var_os("KLID_DIR") {
        Some(d) => d.into(),
        None => home()?.join("Library/Application Support/Klid"),
    };
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    Ok(dir)
}

pub fn path() -> Result<PathBuf> {
    Ok(data_dir()?.join("config.toml"))
}

impl Config {
    pub fn load() -> Result<Config> {
        let path = path()?;
        match std::fs::read_to_string(&path) {
            Ok(t) => toml::from_str(&t).with_context(|| format!("cannot read {}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
            Err(e) => Err(e).with_context(|| format!("cannot read {}", path.display())),
        }
    }

    pub fn vault_path(&self) -> Result<PathBuf> {
        match self.vault.as_deref() {
            None => Ok(data_dir()?.join("vault.kdbx")),
            Some(p) => match p.strip_prefix("~/") {
                Some(rest) => Ok(home()?.join(rest)),
                None => Ok(p.into()),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_file_matches_defaults() {
        let (a, b): (Config, _) = (toml::from_str(DEFAULT).unwrap(), Config::default());
        assert_eq!((a.vault, a.hotkey, a.clear_after, a.lock_after, a.approve), (b.vault, b.hotkey, b.clear_after, b.lock_after, b.approve));
        assert!(toml::from_str::<Config>("clear_afte = 3").is_err());
    }
}
