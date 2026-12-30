//! Keeps the vault unlocked in the running app, and answers the command line over a socket.
//!
//! The socket is in a folder that only the user can open. As with ssh-agent, any program
//! of the same user can ask for passwords while the vault is unlocked.
use crate::{
    config::{self, Config},
    vault::{Reply, Request, Vault},
};
use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use std::{
    io::{BufRead, BufReader, Read, Write},
    os::{fd::AsRawFd, unix::net::{UnixListener, UnixStream}},
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, mpsc::Sender},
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
}

#[derive(Serialize, Deserialize)]
pub enum Answer {
    Reply(Reply),
    Locked(bool),
    Done,
    Error(String),
}

/// What the agent asks of the app's main thread.
pub enum Event {
    Show,
    Quit,
}

pub struct Agent {
    path: PathBuf,
    vault: Mutex<Option<Vault>>,
    used: Mutex<Instant>,
}

impl Agent {
    pub fn new(config: &Config) -> Result<Agent> {
        Ok(Agent { path: config.vault_path()?, vault: Mutex::new(None), used: Mutex::new(Instant::now()) })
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

    pub fn exists(&self) -> bool {
        self.path.exists()
    }

    pub fn locked(&self) -> bool {
        self.vault().is_none()
    }

    pub fn lock(&self) {
        *self.vault() = None;
    }

    pub fn unlock(&self, password: Zeroizing<String>) -> Result<()> {
        let opened = Vault::open(&self.path, password)?;
        *self.vault() = Some(opened);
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
        let vault = guard.as_mut().context("the vault is locked")?;
        self.touch();
        let out = vault.run(request);
        if out.as_ref().is_err_and(|e| e.to_string() == "wrong master password") {
            *guard = None;
            bail!("the master password was changed; unlock the vault again");
        }
        out
    }

    fn answer(&self, ask: Ask, events: &Sender<Event>) -> Answer {
        let done = |r: Result<()>| r.map_or_else(|e| Answer::Error(format!("{e:#}")), |_| Answer::Done);
        match ask {
            Ask::Run(r) => self.run(r).map_or_else(|e| Answer::Error(format!("{e:#}")), Answer::Reply),
            Ask::Unlock(p) => done(self.unlock(Zeroizing::new(p))),
            Ask::Lock => {
                self.lock();
                Answer::Done
            }
            Ask::Locked => Answer::Locked(self.locked()),
            Ask::Show => done(events.send(Event::Show).map_err(|e| anyhow!("{e}"))),
            Ask::Quit => done(events.send(Event::Quit).map_err(|e| anyhow!("{e}"))),
        }
    }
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
    send(&mut stream, &agent.answer(ask, events))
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
        a => Ok(Some(a)),
    }
}
