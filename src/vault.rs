//! The vault: a KeePass file (KDBX 4), and everything that can be done with it.
use anyhow::{Context, Result, anyhow, bail};
use keepass::{
    Database, DatabaseKey,
    config::{DatabaseConfig, KdfConfig},
    db::{EntryId, EntryRef, GroupId, TOTP, Times, fields},
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{File, OpenOptions},
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};
use zeroize::Zeroizing;

pub struct Vault {
    path: PathBuf,
    password: Zeroizing<String>,
    db: Database,
    /// The encrypted file as last read or written, to notice changes by other programs.
    raw: Vec<u8>,
}

/// An entry without its secrets.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Info {
    pub title: String,
    pub username: String,
    pub url: String,
    pub notes: String,
    /// The names of the groups around the entry, without the outermost one.
    pub group: String,
    pub otp: bool,
    pub id: String,
}

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum Field {
    Password,
    Username,
    Url,
    Notes,
    Otp,
}

/// New values for an entry. `None` leaves a value as it is.
#[derive(Default, Serialize, Deserialize)]
pub struct Values {
    pub title: Option<String>,
    pub username: Option<String>,
    pub password: Option<String>,
    pub url: Option<String>,
    pub notes: Option<String>,
    pub otp: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub enum Request {
    List(String),
    Show(String),
    Get(String, Field),
    /// Like `Get`, for the id of an entry.
    GetId(String, Field),
    Add(Values),
    Edit(String, Values),
    Remove(String),
}

#[derive(Serialize, Deserialize)]
pub enum Reply {
    Entries(Vec<Info>),
    Entry(Info),
    Text(String),
}

/// Whether a new master password is long enough.
pub fn check_master(password: &str) -> Result<()> {
    if password.chars().count() < 10 {
        bail!("use at least 10 characters; four or more random words work well");
    }
    Ok(())
}

fn key(password: &str) -> DatabaseKey {
    DatabaseKey::new().with_password(password)
}

/// New vaults use Argon2id with 128 MiB, which takes a fraction of a second.
fn new_config() -> DatabaseConfig {
    let mut c = DatabaseConfig::default();
    if let KdfConfig::Argon2 { version, .. } = c.kdf_config {
        c.kdf_config = KdfConfig::Argon2id { iterations: 4, memory: 128 << 20, parallelism: 4, version };
    }
    c
}

fn info(e: &EntryRef) -> Info {
    let text = |name| e.get(name).unwrap_or_default().to_string();
    Info {
        title: text(fields::TITLE),
        username: text(fields::USERNAME),
        url: text(fields::URL),
        notes: text(fields::NOTES),
        group: groups(e).iter().rev().skip(1).map(|g| g.1.as_str()).collect::<Vec<_>>().join("/"),
        otp: e.get(fields::OTP).is_some_and(|o| !o.is_empty()),
        id: e.id().to_string(),
    }
}

/// The groups around an entry, from the inside out.
fn groups(e: &EntryRef) -> Vec<(GroupId, String)> {
    let (db, mut out, mut at) = (e.database(), vec![], Some(e.parent().id()));
    while let Some(g) = at.and_then(|id| db.group(id)) {
        out.push((g.id(), g.name.clone()));
        at = g.parent().map(|p| p.id());
    }
    out
}

/// How well an entry matches, where lower is better, or `None` if it does not.
fn rank(i: &Info, query: &str) -> Option<u8> {
    let (query, title) = (query.trim().to_lowercase(), i.title.to_lowercase());
    let all = [&title, &i.username, &i.url, &i.group].map(|s| s.to_lowercase()).join("\n");
    if title == query || format!("{title} {}", i.username.to_lowercase()) == query {
        Some(0)
    } else if title.starts_with(&query) {
        Some(1)
    } else if query.split_whitespace().all(|w| title.contains(w)) {
        Some(2)
    } else {
        query.split_whitespace().all(|w| all.contains(w)).then_some(3)
    }
}

/// Reads a one-time code setup: an otpauth:// link, or only the secret.
fn otp_link(text: &str, title: &str) -> Result<String> {
    let text = text.trim();
    let link = if text.starts_with("otpauth://") {
        text.to_string()
    } else {
        let secret: String = text.chars().filter(|c| !c.is_whitespace() && *c != '-').collect();
        if secret.is_empty() || !secret.chars().all(|c| c.is_ascii_alphanumeric() || c == '=') {
            bail!("the one-time code secret contains characters that cannot be in one");
        }
        let encode = |b: u8| if b.is_ascii_alphanumeric() { (b as char).to_string() } else { format!("%{b:02X}") };
        let label: String = title.bytes().map(encode).collect();
        format!("otpauth://totp/{label}?secret={}&period=30&digits=6", secret.trim_end_matches('='))
    };
    code(&link)?;
    Ok(link)
}

fn code(link: &str) -> Result<String> {
    if !link.starts_with("otpauth://totp/") {
        bail!("only time-based one-time codes are supported");
    }
    let totp: TOTP = link.parse().map_err(|e| anyhow!("the one-time code setup is not valid: {e}"))?;
    if totp.period == 0 || !(6..=9).contains(&totp.digits) || totp.get_secret().is_empty() {
        bail!("the one-time code setup is not valid");
    }
    Ok(totp.value_now()?.code)
}

/// Whether two databases hold the same entries, including their history.
fn same(a: &Database, b: &Database) -> bool {
    let fields_match = |x: &keepass::db::Entry, y: &keepass::db::Entry| {
        x.fields.keys().chain(y.fields.keys()).all(|k| x.get(k).unwrap_or_default() == y.get(k).unwrap_or_default())
    };
    let old = |e: &EntryRef| e.history.as_ref().map(|h| h.get_entries().clone()).unwrap_or_default();
    a.num_entries() == b.num_entries()
        && a.num_groups() == b.num_groups()
        && a.num_attachments() == b.num_attachments()
        && a.iter_all_entries().all(|x| {
            b.entry(x.id()).is_some_and(|y| {
                let (h, i) = (old(&x), old(&y));
                x.parent().id() == y.parent().id()
                    && fields_match(&x, &y)
                    && h.len() == i.len()
                    && h.iter().zip(&i).all(|(x, y)| fields_match(x, y))
            })
        })
}

/// Encrypts the database, and proves that the result can be opened again.
fn seal(db: &Database, password: &str) -> Result<Vec<u8>> {
    let mut raw = vec![];
    db.save(&mut raw, key(password)).context("cannot save the vault")?;
    let back = Database::parse(&raw, key(password)).context("the new vault could not be read back, so nothing was saved")?;
    if !same(db, &back) {
        bail!("the new vault did not match when read back, so nothing was saved");
    }
    Ok(raw)
}

fn sibling(path: &Path, extension: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(extension);
    name.into()
}

/// Replaces a file in one step, so that a crash leaves the old or the new one.
fn replace(path: &Path, data: &[u8]) -> Result<()> {
    let temp = sibling(path, &format!(".{}.tmp", std::process::id()));
    let write = || -> Result<()> {
        let mut f = OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&temp)?;
        f.write_all(data)?;
        f.sync_all()?;
        std::fs::rename(&temp, path)?;
        File::open(path.parent().context("no folder")?)?.sync_all()?;
        Ok(())
    };
    write().inspect_err(|_| drop(std::fs::remove_file(&temp))).with_context(|| format!("cannot write {}", path.display()))
}

/// Held while the vault is read, changed and written, so that no change by another Klid is lost.
fn lock() -> Result<File> {
    let f = File::create(crate::config::data_dir()?.join("vault.lock"))?;
    f.lock()?;
    Ok(f)
}

impl Vault {
    pub fn create(path: &Path, password: &str) -> Result<()> {
        let _lock = lock()?;
        if path.exists() {
            bail!("{} already exists", path.display());
        }
        let mut db = Database::with_config(new_config());
        db.meta.generator = Some("Klid".into());
        db.meta.database_name = Some("Passwords".into());
        db.root_mut().name = "Passwords".into();
        replace(path, &seal(&db, password)?)
    }

    pub fn open(path: &Path, password: Zeroizing<String>) -> Result<Vault> {
        if !path.exists() {
            bail!("there is no vault at {}; create one with `klid init`", path.display());
        }
        // Saving replaces the file, which must not replace a link to it.
        let path = path.canonicalize()?;
        let raw = std::fs::read(&path).with_context(|| format!("cannot read {}", path.display()))?;
        let db = Database::parse(&raw, key(&password)).map_err(explain)?;
        Ok(Vault { path, password, db, raw })
    }

    /// Reads the file again if another program changed it.
    fn refresh(&mut self) -> Result<()> {
        let raw = std::fs::read(&self.path).with_context(|| format!("cannot read {}", self.path.display()))?;
        if raw != self.raw {
            self.db = Database::parse(&raw, key(&self.password)).map_err(explain)?;
            self.raw = raw;
        }
        Ok(())
    }

    /// A copy to change, in the only version that can be written.
    fn copy(&self) -> Result<Database> {
        let mut db = self.db.clone();
        db.upgrade().context("Klid can read this old vault but not change it; convert it to KDBX 4 with KeePassXC")?;
        Ok(db)
    }

    fn save(&mut self, db: Database, password: Zeroizing<String>) -> Result<()> {
        let raw = seal(&db, &password)?;
        replace(&sibling(&self.path, ".bak"), &self.raw)?;
        replace(&self.path, &raw)?;
        (self.db, self.raw, self.password) = (db, raw, password);
        Ok(())
    }

    /// Changes a copy, which only takes the place of the vault once it is saved.
    fn change<T>(&mut self, f: impl FnOnce(&Vault, &mut Database) -> Result<T>) -> Result<T> {
        let _lock = lock()?;
        self.refresh()?;
        let mut db = self.copy()?;
        let out = f(self, &mut db)?;
        self.save(db, self.password.clone())?;
        Ok(out)
    }

    pub fn change_password(&mut self, new: Zeroizing<String>) -> Result<()> {
        let _lock = lock()?;
        self.refresh()?;
        let mut db = self.copy()?;
        db.meta.master_key_changed = Some(Times::now());
        self.save(db, new)
    }

    fn list(&self, query: &str) -> Vec<Info> {
        let bin = self.db.recycle_bin().map(|b| b.id());
        let kept = self.db.iter_all_entries().filter(|e| bin.is_none_or(|b| groups(e).iter().all(|g| g.0 != b)));
        let mut found: Vec<_> = kept.map(|e| info(&e)).filter_map(|i| Some((rank(&i, query)?, i))).collect();
        found.sort_by_cached_key(|(rank, i)| (*rank, i.title.to_lowercase(), i.username.to_lowercase(), i.id.clone()));
        found.into_iter().map(|f| f.1).collect()
    }

    /// The one entry that a query or an id means. Guessing could hand out the wrong password.
    fn find(&self, query: &str) -> Result<Info> {
        if let Some(i) = self.list("").into_iter().find(|i| i.id == query.trim()) {
            return Ok(i);
        }
        let mut all = self.list(query);
        let exact = all.iter().filter(|i| rank(i, query) == Some(0)).count();
        if query.trim().is_empty() || all.is_empty() {
            bail!("nothing matches {query:?}");
        }
        if exact == 1 || all.len() == 1 {
            return Ok(all.remove(0));
        }
        let names: Vec<_> = all.iter().take(10).map(|i| format!("  {} {}", i.title, i.username)).collect();
        bail!("{} entries match {query:?}; add more words, such as the user name:\n{}", all.len(), names.join("\n"))
    }

    fn id(&self, info: &Info) -> Result<EntryId> {
        let id = self.db.iter_all_entries().find(|e| e.id().to_string() == info.id).map(|e| e.id());
        id.context("the entry no longer exists")
    }

    fn get(&self, i: &Info, field: Field) -> Result<String> {
        let id = self.id(i)?;
        let e = self.db.entry(id).context("the entry no longer exists")?;
        let (name, label) = match field {
            Field::Password => (fields::PASSWORD, "password"),
            Field::Username => (fields::USERNAME, "user name"),
            Field::Url => (fields::URL, "URL"),
            Field::Notes => (fields::NOTES, "notes"),
            Field::Otp => (fields::OTP, "one-time code"),
        };
        let value = e.get(name).filter(|v| !v.is_empty()).with_context(|| format!("{:?} has no {label}", i.title))?;
        if field == Field::Otp { code(value) } else { Ok(value.into()) }
    }

    pub fn run(&mut self, request: Request) -> Result<Reply> {
        self.refresh()?;
        Ok(match request {
            Request::List(q) => Reply::Entries(self.list(&q)),
            Request::Show(q) => Reply::Entry(self.find(&q)?),
            Request::Get(q, field) => Reply::Text(self.get(&self.find(&q)?, field)?),
            Request::GetId(id, field) => {
                let i = self.list("").into_iter().find(|i| i.id == id).context("the entry no longer exists")?;
                Reply::Text(self.get(&i, field)?)
            }
            Request::Add(v) => Reply::Entry(self.add(v)?),
            Request::Edit(q, v) => Reply::Entry(self.edit(&q, v)?),
            Request::Remove(q) => Reply::Entry(self.remove(&q)?),
        })
    }

    fn add(&mut self, mut v: Values) -> Result<Info> {
        let title = v.title.clone().unwrap_or_default();
        if title.trim().is_empty() {
            bail!("the title is empty");
        }
        v.otp = v.otp.map(|o| otp_link(&o, &title)).transpose()?;
        self.change(|vault, db| {
            let user = v.username.clone().unwrap_or_default();
            if vault.list("").iter().any(|i| i.title.eq_ignore_ascii_case(&title) && i.username.eq_ignore_ascii_case(&user)) {
                bail!("{title:?} already exists for this user name; change it with `klid edit`");
            }
            let id = db.root_mut().add_entry().edit(|e| set(v, |k, v, p| if p { e.set_protected(k, v) } else { e.set_unprotected(k, v) })).id();
            Ok(info(&db.entry(id).context("the entry was not added")?))
        })
    }

    fn edit(&mut self, query: &str, mut v: Values) -> Result<Info> {
        if v.title.as_ref().is_some_and(|t| t.trim().is_empty()) {
            bail!("the title is empty");
        }
        self.change(|vault, db| {
            let i = vault.find(query)?;
            v.otp = v.otp.map(|o| otp_link(&o, &i.title)).transpose()?;
            let id = vault.id(&i)?;
            // Keeps the old values in the entry's history.
            db.entry_mut(id).context("the entry no longer exists")?.edit_tracking(|e| {
                set(v, |k, v, p| if p { e.set_protected(k, v) } else { e.set_unprotected(k, v) })
            });
            Ok(info(&db.entry(id).context("the entry no longer exists")?))
        })
    }

    /// Moves an entry to the recycle bin, where KeePass apps can restore it.
    fn remove(&mut self, query: &str) -> Result<Info> {
        self.change(|vault, db| {
            let i = vault.find(query)?;
            let id = vault.id(&i)?;
            let bin = match db.recycle_bin().map(|b| b.id()) {
                Some(b) => b,
                None => {
                    let b = db.root_mut().add_group().edit(|g| g.name = "Recycle Bin".into()).id();
                    db.meta.recyclebin_uuid = Some(b.uuid());
                    db.meta.recyclebin_changed = Some(Times::now());
                    b
                }
            };
            db.meta.recyclebin_enabled = Some(true);
            db.entry_mut(id).context("the entry no longer exists")?.edit_tracking(|e| drop(e.move_to(bin)));
            if db.entry(id).is_none_or(|e| e.parent().id() != bin) {
                bail!("the entry could not be moved to the recycle bin");
            }
            Ok(i)
        })
    }
}

fn set(v: Values, mut put: impl FnMut(&str, String, bool)) {
    for (name, value, protected) in [
        (fields::TITLE, v.title, false),
        (fields::USERNAME, v.username, false),
        (fields::PASSWORD, v.password, true),
        (fields::URL, v.url, false),
        (fields::NOTES, v.notes, false),
        (fields::OTP, v.otp, true),
    ] {
        if let Some(value) = value {
            put(name, value, protected);
        }
    }
}

fn explain(e: keepass::db::DatabaseOpenError) -> anyhow::Error {
    let text = e.to_string();
    if text.contains("Incorrect key") { anyhow!("wrong master password") } else { anyhow!("cannot open the vault: {text}") }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(title: &str, username: &str, url: &str) -> Info {
        Info { title: title.into(), username: username.into(), url: url.into(), notes: String::new(), group: "Work".into(), otp: false, id: String::new() }
    }

    #[test]
    fn older_kdbx4_files_are_upgraded() {
        let mut db = Database::with_config(new_config());
        db.config.version = keepass::DatabaseVersion::KDB4(0);
        let mut v = Vault { path: PathBuf::new(), password: Zeroizing::default(), db, raw: vec![] };
        assert!(seal(&v.copy().unwrap(), "x").is_ok());
        v.db.config.version = keepass::DatabaseVersion::KDB3(1);
        assert!(v.copy().is_err());
    }

    #[test]
    fn ranking() {
        let i = entry("GitHub", "ann", "https://github.com");
        assert_eq!(rank(&i, "github"), Some(0));
        assert_eq!(rank(&i, "GitHub Ann"), Some(0));
        assert_eq!(rank(&i, "git"), Some(1));
        assert_eq!(rank(&i, "hub"), Some(2));
        assert_eq!(rank(&i, "work ann"), Some(3));
        assert_eq!(rank(&i, "gitlab"), None);
    }

    #[test]
    fn one_time_codes() {
        // RFC 6238's test secret, written the way sites show it.
        let link = otp_link("gezd gnbv gy3t qojq GEZDGNBVGY3TQOJQ", "A & B").unwrap();
        assert!(link.starts_with("otpauth://totp/A%20%26%20B?secret="));
        let totp: TOTP = link.parse().unwrap();
        assert_eq!(totp.value_at(59).code, "287082");
        assert_eq!(code(&link).unwrap().len(), 6);
        // Unpadded, as most sites give it.
        assert!(otp_link("JBSWY3DPEHPK3PXPJBSWY3DPEE", "x").is_ok());
        for bad in ["", "not/base32", "otpauth://hotp/x?secret=GEZDGNBV", "otpauth://totp/x?secret=GEZDGNBV&period=0", "otpauth://totp/x?secret=GEZDGNBV&digits=99"] {
            assert!(otp_link(bad, "x").is_err(), "{bad}");
        }
    }
}
