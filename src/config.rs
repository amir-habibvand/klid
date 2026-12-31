//! Settings and file locations.
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::{
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::PathBuf,
};
use toml_edit::{DocumentMut, value};

pub const DEFAULT: &str = r#"# Klid settings. You can also change them in the app, where they apply immediately.
# Restart Klid after a change in this file: klid stop && klid start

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

#[derive(Debug, Clone, Serialize, Deserialize)]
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

/// Creates the settings file if there is none.
pub fn file() -> Result<PathBuf> {
    let path = path()?;
    if !path.exists() {
        std::fs::write(&path, DEFAULT)?;
    }
    Ok(path)
}

fn set_in(doc: &mut DocumentMut, key: &str, text: &str) -> Result<()> {
    let text = text.trim();
    let mut new = match key {
        // Back to the vault in Klid's folder.
        "vault" if text.is_empty() => {
            doc.remove(key);
            return Ok(());
        }
        "vault" => value(text),
        "hotkey" => {
            text.parse::<global_hotkey::hotkey::HotKey>().with_context(|| format!("{text:?} is not a hotkey"))?;
            value(text)
        }
        "clear_after" | "lock_after" => value(i64::from(text.parse::<u32>().with_context(|| format!("{text:?} is not a whole number"))?)),
        "approve" => value(text.parse::<bool>()?),
        _ => bail!("there is no setting named {key:?}"),
    };
    match doc.get_mut(key) {
        Some(old) => {
            // Keeps the comments.
            if let (Some(o), Some(n)) = (old.as_value(), new.as_value_mut()) {
                *n.decor_mut() = o.decor().clone();
            }
            *old = new;
        }
        None => drop(doc.insert(key, new)),
    }
    Ok(())
}

/// Puts the default settings back, except for the vault's location, and returns where the old file was saved.
pub fn reset() -> Result<PathBuf> {
    let path = file()?;
    let vault = Config::load_or_default().0.vault;
    let old = path.with_extension("toml.old");
    std::fs::copy(&path, &old)?;
    let mut doc: DocumentMut = DEFAULT.parse()?;
    if let Some(v) = vault {
        set_in(&mut doc, "vault", &v)?;
    }
    std::fs::write(path.canonicalize()?, doc.to_string())?;
    Ok(old)
}

impl Config {
    /// One setting as text.
    pub fn get(&self, key: &str) -> Result<String> {
        if key == "vault" {
            return Ok(self.vault_path()?.display().to_string());
        }
        match toml::Table::try_from(self)?.get(key) {
            Some(toml::Value::String(s)) => Ok(s.clone()),
            Some(v) => Ok(v.to_string()),
            None => bail!("there is no setting named {key:?}"),
        }
    }

    /// These settings with one of them changed.
    pub fn with(&self, key: &str, text: &str) -> Result<Config> {
        let mut doc: DocumentMut = toml::to_string(self)?.parse()?;
        set_in(&mut doc, key, text)?;
        Ok(toml::from_str(&doc.to_string())?)
    }

    /// Changes one setting in the file, and keeps the rest as it is.
    pub fn save(key: &str, text: &str) -> Result<()> {
        // Follows a link, for people who keep their settings in another folder.
        let path = file()?.canonicalize()?;
        let mut doc: DocumentMut = std::fs::read_to_string(&path)?.parse().with_context(|| format!("cannot read {}", path.display()))?;
        set_in(&mut doc, key, text)?;
        let new = doc.to_string();
        toml::from_str::<Config>(&new).with_context(|| format!("cannot read {}", path.display()))?;
        let temp = path.with_extension("toml.new");
        std::fs::write(&temp, new)?;
        Ok(std::fs::rename(&temp, &path)?)
    }

    pub fn load() -> Result<Config> {
        let path = path()?;
        match std::fs::read_to_string(&path) {
            Ok(t) => toml::from_str(&t).with_context(|| format!("cannot read {}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
            Err(e) => Err(e).with_context(|| format!("cannot read {}", path.display())),
        }
    }

    /// The settings, or the defaults and what is wrong if the file cannot be used.
    /// The vault's location is kept if it can be read, because no default can replace it.
    pub fn load_or_default() -> (Config, Option<String>) {
        let e = match Config::load() {
            Ok(c) => return (c, None),
            Err(e) => e,
        };
        let table = path().ok().and_then(|p| std::fs::read_to_string(p).ok()).and_then(|t| t.parse::<toml::Table>().ok());
        let vault = table.and_then(|t| Some(t.get("vault")?.as_str()?.to_owned()));
        (Config { vault, ..Config::default() }, Some(format!("Using default settings: {e:#}")))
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

    #[test]
    fn changes_one_setting_and_keeps_comments() {
        let mut doc: DocumentMut = DEFAULT.parse().unwrap();
        for (k, v) in [("clear_after", "5"), ("approve", "false"), ("hotkey", "ctrl+alt+k"), ("vault", "~/a b.kdbx")] {
            set_in(&mut doc, k, v).unwrap();
        }
        let text = doc.to_string();
        let c: Config = toml::from_str(&text).unwrap();
        assert_eq!((c.clear_after, c.approve, c.hotkey.as_str(), c.vault.as_deref()), (5, false, "ctrl+alt+k", Some("~/a b.kdbx")));
        assert_eq!(text.matches('#').count(), DEFAULT.matches('#').count(), "{text}");
        assert_eq!(c.with("vault", "").unwrap().vault, None);
        assert_eq!(c.with("lock_after", "0").unwrap().clear_after, 5);
        for (k, v) in [("clear_after", "-1"), ("clear_after", "soon"), ("approve", "maybe"), ("hotkey", "ctrl+nope"), ("nope", "1")] {
            assert!(c.with(k, v).is_err(), "{k} = {v}");
        }
    }
}
