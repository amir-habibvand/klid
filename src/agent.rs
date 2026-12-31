//! Keeps the vault unlocked in the running app, and answers the command line over a socket.
//!
//! The socket is in a folder that only the user can open. Any program of the same user can
//! ask for passwords while the vault is unlocked, so the app asks the user before it answers.
use crate::{
    config::{self, Config},
    vault::{Field, Reply, Request, Vault},
};
use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use std::{
    io::{BufRead, BufReader, Read, Write},
    os::{fd::AsRawFd, unix::net::{UnixListener, UnixStream}},
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, atomic::{AtomicBool, Ordering}, mpsc::{Sender, channel}},
    time::{Duration, Instant},
};
use zeroize::{Zeroize, Zeroizing};

const MAX: u64 = 4 << 20;

#[derive(Serialize, Deserialize)]
pub enum Ask {
    Run(Request),
    Unlock(String),
    Lock,
    Locked,
    Show,
    Quit,
    Settings,
    /// Changes one setting.
    Set(String, String),
    /// Puts the default settings back.
    Reset,
}

#[derive(Serialize, Deserialize)]
pub enum Answer {
    Reply(Reply),
    Locked(bool),
    Done,
    Error(String),
    Refused(Refusal),
}

/// Reasons to stop that only the user can change. Each has an exit code of its own, for scripts and AI agents.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum Refusal {
    Locked,
    Denied,
}

impl Refusal {
    pub fn exit_code(self) -> u8 {
        match self {
            Refusal::Locked => 3,
            Refusal::Denied => 4,
        }
    }
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(match self {
            Refusal::Locked => "the vault is locked; its owner can unlock it in a terminal with `klid start` and then `klid unlock`",
            Refusal::Denied => "the request was denied, or not answered in time, in Klid's window",
        })
    }
}

impl std::error::Error for Refusal {}

/// What the agent asks of the app's main thread.
pub enum Event {
    Show,
    Quit,
    Settings,
    Approve(Approval),
    /// Changes a setting, or all of them without a name, and reports how it went.
    Set(Option<(String, String)>, Sender<Result<()>>),
}

/// Something that the user has to allow first.
pub struct Approval {
    pub question: String,
    /// Whether the question is pointless once the vault is locked.
    pub needs_vault: bool,
    /// What is asking, as far as macOS can tell. A program can disguise itself, so this is only a hint.
    pub from: String,
    pub answer: Sender<bool>,
}

pub struct Agent {
    path: Mutex<PathBuf>,
    approve: AtomicBool,
    vault: Mutex<Option<Vault>>,
    used: Mutex<Instant>,
}

impl Agent {
    pub fn new(config: &Config) -> Result<Agent> {
        Ok(Agent { path: Mutex::new(config.vault_path()?), approve: AtomicBool::new(config.approve), vault: Mutex::new(None), used: Mutex::new(Instant::now()) })
    }

    fn vault(&self) -> MutexGuard<'_, Option<Vault>> {
        self.vault.lock().unwrap_or_else(|broken| {
            // A panic in the middle of something: start again from the file.
            let mut v = broken.into_inner();
            *v = None;
            v
        })
    }

    fn touch(&self) {
        *self.used.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
    }

    fn path(&self) -> PathBuf {
        self.path.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn exists(&self) -> bool {
        self.path().exists()
    }

    /// Uses changed settings. Another vault has another password, so the old one is locked.
    pub fn configure(&self, config: &Config) -> Result<()> {
        let path = config.vault_path()?;
        self.approve.store(config.approve, Ordering::Relaxed);
        if path != self.path() {
            let mut vault = self.vault();
            *self.path.lock().unwrap_or_else(|e| e.into_inner()) = path;
            *vault = None;
        }
        Ok(())
    }

    pub fn locked(&self) -> bool {
        self.vault().is_none()
    }

    pub fn lock(&self) {
        *self.vault() = None;
    }

    pub fn unlock(&self, password: Zeroizing<String>) -> Result<()> {
        let path = self.path();
        let opened = Vault::open(&path, password)?;
        let mut vault = self.vault();
        if path != self.path() {
            bail!("another vault was chosen in the meantime");
        }
        *vault = Some(opened);
        drop(vault);
        self.touch();
        Ok(())
    }

    pub fn lock_if_idle(&self, minutes: u64) {
        let idle = self.used.lock().unwrap_or_else(|e| e.into_inner()).elapsed();
        // Busy means in use. Waiting for it would freeze the window.
        if minutes > 0 && idle > Duration::from_secs(minutes * 60)
            && let Ok(mut v) = self.vault.try_lock() {
                *v = None;
            }
    }

    pub fn run(&self, request: Request) -> Result<Reply> {
        let mut guard = self.vault();
        let vault = guard.as_mut().ok_or(Refusal::Locked)?;
        self.touch();
        let out = vault.run(request);
        if out.as_ref().is_err_and(|e| e.to_string() == "wrong master password") {
            *guard = None;
            bail!("the master password was changed; unlock the vault again");
        }
        out
    }

    /// Asks the user about requests that reveal, change or delete something. Changes count, because
    /// a program could otherwise give an entry the title of another one and then ask for that.
    /// The returned request names the approved entry by its id, so that it cannot become another one.
    fn approved(&self, request: Request, events: &Sender<Event>, from: impl FnOnce() -> String) -> Result<Request> {
        let (query, action) = match &request {
            Request::Get(q, Field::Password) | Request::GetId(q, Field::Password) => (q, "read the password of"),
            Request::Get(q, Field::Otp) | Request::GetId(q, Field::Otp) => (q, "read a one-time code of"),
            Request::Edit(q, _) => (q, "change"),
            Request::Remove(q) => (q, "delete"),
            _ => return Ok(request),
        };
        if !self.approve.load(Ordering::Relaxed) {
            return Ok(request);
        }
        let Reply::Entry(entry) = self.run(Request::Show(query.clone()))? else { bail!("unexpected answer") };
        let id = entry.id;
        let user = if entry.username.is_empty() { String::new() } else { format!(" ({})", one_line(&entry.username)) };
        question(format!("{action} “{}”{user}", one_line(&entry.title)), true, events, from)?;
        Ok(match request {
            Request::Get(_, f) | Request::GetId(_, f) => Request::GetId(id, f),
            Request::Edit(_, v) => Request::Edit(id, v),
            Request::Remove(_) => Request::Remove(id),
            r => r,
        })
    }

    /// Changes settings, after asking, because a program could otherwise turn off the approvals.
    fn set(&self, change: Option<(String, String)>, events: &Sender<Event>, from: impl FnOnce() -> String) -> Result<()> {
        if let Some((key, _)) = &change {
            // Fails before asking.
            Config::default().get(key)?;
        }
        if self.approve.load(Ordering::Relaxed) {
            let what = match &change {
                Some((key, value)) => format!("change Klid’s setting {} to “{}”", one_line(key), one_line(value)),
                None => "restore Klid’s default settings".into(),
            };
            question(what, false, events, from)?;
        }
        let (done, result) = channel();
        events.send(Event::Set(change, done)).map_err(|e| anyhow!("{e}"))?;
        result.recv().context("Klid stopped running")?
    }

    /// Changes the master password, and locks the vault.
    pub fn change_password(&self, old: Zeroizing<String>, new: Zeroizing<String>) -> Result<()> {
        Vault::open(&self.path(), old)?.change_password(new)?;
        self.lock();
        Ok(())
    }

    /// Creates the vault and unlocks it.
    pub fn create(&self, password: Zeroizing<String>) -> Result<()> {
        Vault::create(&self.path(), &password)?;
        self.unlock(password)
    }

    fn answer(&self, ask: Ask, events: &Sender<Event>, from: impl FnOnce() -> String) -> Answer {
        let failed = |e: anyhow::Error| e.downcast_ref().map_or_else(|| Answer::Error(format!("{e:#}")), |r| Answer::Refused(*r));
        let done = |r: Result<()>| r.map_or_else(failed, |_| Answer::Done);
        match ask {
            Ask::Run(r) => self.approved(r, events, from).and_then(|r| self.run(r)).map_or_else(failed, Answer::Reply),
            Ask::Unlock(p) => done(self.unlock(Zeroizing::new(p))),
            Ask::Lock => {
                self.lock();
                Answer::Done
            }
            Ask::Locked => Answer::Locked(self.locked()),
            Ask::Show => done(events.send(Event::Show).map_err(|e| anyhow!("{e}"))),
            Ask::Set(key, value) => done(self.set(Some((key, value)), events, from)),
            Ask::Reset => done(self.set(None, events, from)),
            Ask::Settings => done(events.send(Event::Settings).map_err(|e| anyhow!("{e}"))),
            Ask::Quit => done(events.send(Event::Quit).map_err(|e| anyhow!("{e}"))),
        }
    }
}

fn one_line(text: &str) -> String {
    let mut line: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).take(100).collect();
    if text.chars().count() > 100 {
        line.push('…');
    }
    line
}

/// Asks the user in a window, and waits for the answer.
fn question(what: String, needs_vault: bool, events: &Sender<Event>, from: impl FnOnce() -> String) -> Result<()> {
    let (answer, answered) = channel();
    let a = Approval { question: format!("Allow a program to {what}?"), needs_vault, from: from(), answer };
    events.send(Event::Approve(a)).map_err(|e| anyhow!("{e}"))?;
    if answered.recv().unwrap_or(false) { Ok(()) } else { Err(Refusal::Denied.into()) }
}

fn socket() -> Result<PathBuf> {
    Ok(config::data_dir()?.join("agent.sock"))
}

/// Starts answering. The caller holds the app's lock, so an existing socket is a leftover.
pub fn listen(agent: Arc<Agent>, events: Sender<Event>) -> Result<()> {
    let path = socket()?;
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).with_context(|| format!("cannot listen at {}", path.display()))?;
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let (agent, events) = (agent.clone(), events.clone());
            std::thread::spawn(move || serve(&agent, &events, stream));
        }
    });
    Ok(())
}

fn serve(agent: &Agent, events: &Sender<Event>, mut stream: UnixStream) -> Result<()> {
    let (mut user, mut group) = (0, 0);
    if unsafe { libc::getpeereid(stream.as_raw_fd(), &mut user, &mut group) } != 0 || user != unsafe { libc::getuid() } {
        bail!("another user");
    }
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let ask = receive(&stream)?;
    let peer = peer(&stream);
    send(&mut stream, &agent.answer(ask, events, || peer.map(describe).unwrap_or_default()))
}

/// The process at the other end.
fn peer(stream: &UnixStream) -> Option<u32> {
    let (mut pid, mut size): (libc::pid_t, _) = (0, size_of::<libc::pid_t>() as libc::socklen_t);
    let done = unsafe { libc::getsockopt(stream.as_raw_fd(), libc::SOL_LOCAL, libc::LOCAL_PEERPID, (&raw mut pid).cast(), &mut size) };
    u32::try_from(pid).ok().filter(|p| done == 0 && *p > 0)
}

/// The command line of a process, and the programs that started it.
fn describe(pid: u32) -> String {
    let ps = |pid: u32, what: &str| -> Option<String> {
        let out = std::process::Command::new("/bin/ps").args(["-ww", "-o", what, "-p", &pid.to_string()]).output().ok()?;
        let text: String = String::from_utf8_lossy(&out.stdout).trim().chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
        (!text.is_empty()).then_some(text)
    };
    let command = ps(pid, "command=").unwrap_or_default();
    let short: String = command.chars().take(300).collect();
    let mut text = format!("Command: {short}{}", if short.len() < command.len() { "…" } else { "" });
    let (mut at, mut parents) = (pid, vec![]);
    while parents.len() < 8 {
        // launchd, number 1, starts everything.
        let Some(parent) = ps(at, "ppid=").and_then(|p| p.parse().ok()).filter(|p| *p > 1) else { break };
        let Some(name) = ps(parent, "comm=") else { break };
        parents.push(name.rsplit('/').next().unwrap_or(&name).trim_start_matches('-').to_string());
        at = parent;
    }
    if !parents.is_empty() {
        text += &format!("\nStarted by: {}", parents.join(" ← "));
    }
    text
}

fn send(stream: &mut UnixStream, message: &impl Serialize) -> Result<()> {
    let mut line = serde_json::to_vec(message)?;
    line.push(b'\n');
    let sent = stream.write_all(&line);
    line.zeroize();
    Ok(sent?)
}

fn receive<T: for<'a> Deserialize<'a>>(stream: &UnixStream) -> Result<T> {
    let mut line = Zeroizing::new(String::new());
    BufReader::new(stream.take(MAX)).read_line(&mut line)?;
    serde_json::from_str(&line).context("the message is not complete")
}

/// Asks the running app. `None` means that it is not running.
pub fn ask(ask: &Ask) -> Result<Option<Answer>> {
    let Ok(mut stream) = UnixStream::connect(socket()?) else { return Ok(None) };
    send(&mut stream, ask)?;
    match receive(&stream).context("Klid did not answer")? {
        Answer::Error(e) => bail!(e),
        Answer::Refused(r) => Err(r.into()),
        a => Ok(Some(a)),
    }
}
