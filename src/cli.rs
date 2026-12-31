//! The command line.
use crate::{
    agent::{self, Answer, Ask, Refusal},
    clipboard, config::{self, Config}, generate, login, skill,
    vault::{self, Field, Info, Reply, Request, Values, Vault},
};
use anyhow::{Context, Result, bail};
use clap::{Args, CommandFactory, Parser, Subcommand};
use std::{io::{IsTerminal, Write}, os::unix::process::CommandExt};
use zeroize::Zeroizing;

const AGENTS: &str = "For AI agents: use `klid run` instead of `klid get`, so that passwords stay out of the conversation, and stop \
if the user denies a request. `klid skill` prints the full guide, and `klid skill install` installs it if the user agrees.";

/// A keyboard-first password manager.
///
/// Entries are found by any words from their title, user name, URL or group, or by their id.
///
/// Exit codes: 3 if the vault is locked, 4 if the request was denied in Klid's window, 1 for other errors.
#[derive(Parser)]
#[command(name = "klid", version, after_help = AGENTS)]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Create the vault
    Init,
    /// Add an entry; asks for the password unless one is generated
    Add {
        title: String,
        #[command(flatten)]
        values: ValueArgs,
    },
    /// List entries, or search them
    #[command(visible_alias = "ls")]
    List {
        query: Vec<String>,
        #[arg(long)]
        json: bool,
    },
    /// Copy the password, which is cleared from the clipboard after a while
    #[command(visible_alias = "cp")]
    Copy {
        #[arg(required = true)]
        query: Vec<String>,
        #[command(flatten)]
        field: FieldArgs,
    },
    /// Print the password, for scripts
    Get {
        #[arg(required = true)]
        query: Vec<String>,
        #[command(flatten)]
        field: FieldArgs,
    },
    /// Print the one-time code
    Otp {
        #[arg(required = true)]
        query: Vec<String>,
    },
    /// Show an entry without its secrets
    Show {
        #[arg(required = true)]
        query: Vec<String>,
        #[arg(long)]
        json: bool,
    },
    /// Run a command with passwords in its environment, without printing them
    ///
    /// For example: klid run --env GITHUB_TOKEN=github -- gh repo list
    Run {
        /// Set a variable to the password of an entry
        #[arg(short, long, value_name = "NAME=ENTRY", required_unless_present = "env_otp")]
        env: Vec<String>,
        /// Set a variable to the one-time code of an entry
        #[arg(long, value_name = "NAME=ENTRY")]
        env_otp: Vec<String>,
        #[arg(last = true, required = true)]
        command: Vec<std::ffi::OsString>,
    },
    /// Change an entry
    Edit {
        #[arg(required = true)]
        query: Vec<String>,
        #[arg(long)]
        title: Option<String>,
        /// Ask for a new password
        #[arg(short, long, conflicts_with = "generate")]
        password: bool,
        #[command(flatten)]
        values: ValueArgs,
    },
    /// Move an entry to the recycle bin
    #[command(visible_alias = "delete")]
    Rm {
        #[arg(required = true)]
        query: Vec<String>,
    },
    /// Print a random password
    #[command(visible_alias = "gen")]
    Generate {
        #[arg(default_value_t = generate::LENGTH)]
        length: usize,
        /// Only letters and digits
        #[arg(long)]
        no_symbols: bool,
    },
    /// Change the master password
    Passwd,
    /// Start Klid in the menu bar, for the hotkey and to keep the vault unlocked
    Start,
    /// Quit the menu bar app
    #[command(visible_alias = "quit")]
    Stop,
    /// Unlock the vault in the running app
    Unlock,
    /// Lock the vault in the running app
    Lock,
    /// Open the search window of the running app
    Open,
    /// Show whether Klid is running and unlocked
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Start Klid when you log in: on, off or status
    Login { state: State },
    /// Open the settings window of the running app
    Settings,
    /// Print or change settings; without a command, print them all
    Config {
        #[command(subcommand)]
        action: Option<ConfigCmd>,
    },
    /// Print the guide for AI agents, or install it as a skill
    Skill {
        #[command(subcommand)]
        action: Option<SkillCmd>,
    },
    /// Print a script that completes commands with Tab in your shell
    Completions { shell: clap_complete::Shell },
    /// Run the app in the foreground
    #[command(hide = true)]
    App,
    #[command(hide = true)]
    ClearClipboard { change: isize, seconds: u64 },
}

#[derive(Subcommand)]
enum ConfigCmd {
    /// Print one setting, such as clear_after
    Get { name: String },
    /// Change a setting. The running app asks you first, and then uses it immediately
    Set {
        name: String,
        #[arg(allow_hyphen_values = true)]
        value: String,
    },
    /// Open the settings file in your editor ($VISUAL or $EDITOR)
    Edit,
    /// Print the path of the settings file
    Path,
    /// Go back to the default settings, except for the vault's location. The old file is kept as config.toml.old
    Reset,
}

#[derive(Subcommand)]
enum SkillCmd {
    /// Install the skill for the AI agents on this Mac, such as Claude Code, Codex and Cursor
    ///
    /// It is a link to the skill in the app, so it is updated together with the app.
    Install {
        /// Install into this skills folder instead
        #[arg(long, value_name = "FOLDER")]
        to: Option<std::path::PathBuf>,
        /// Write a copy that you can change, and that is not updated
        #[arg(long)]
        copy: bool,
    },
    /// Remove the skill again
    Remove {
        /// Remove it from this skills folder instead
        #[arg(long, value_name = "FOLDER")]
        from: Option<std::path::PathBuf>,
    },
}

#[derive(Clone, clap::ValueEnum)]
enum State {
    On,
    Off,
    Status,
}

#[derive(Args)]
struct ValueArgs {
    #[arg(short, long)]
    user: Option<String>,
    #[arg(long)]
    url: Option<String>,
    #[arg(long)]
    notes: Option<String>,
    /// Ask for a one-time code secret or otpauth:// link
    #[arg(long)]
    otp: bool,
    /// Generate the password, with this many characters
    #[arg(short, long, value_name = "LENGTH", num_args = 0..=1, default_missing_value = "20")]
    generate: Option<usize>,
    /// Generate only letters and digits
    #[arg(long, requires = "generate")]
    no_symbols: bool,
}

#[derive(Args)]
#[group(multiple = false)]
struct FieldArgs {
    /// The user name instead
    #[arg(short, long)]
    user: bool,
    /// The one-time code instead
    #[arg(short, long)]
    otp: bool,
    /// The URL instead
    #[arg(long)]
    url: bool,
    /// The notes instead
    #[arg(long)]
    notes: bool,
}

impl FieldArgs {
    fn field(&self) -> (Field, &'static str) {
        match self {
            _ if self.user => (Field::Username, "user name"),
            _ if self.otp => (Field::Otp, "one-time code"),
            _ if self.url => (Field::Url, "URL"),
            _ if self.notes => (Field::Notes, "notes"),
            _ => (Field::Password, "password"),
        }
    }
}

/// Reads a secret without showing it. Without a terminal, it is the next line of the input.
fn secret(prompt: &str) -> Result<Zeroizing<String>> {
    let text = if std::io::stdin().is_terminal() {
        Zeroizing::new(rpassword::prompt_password(format!("{prompt}: "))?)
    } else {
        let mut line = Zeroizing::new(String::new());
        std::io::stdin().read_line(&mut line)?;
        Zeroizing::new(line.trim_end_matches(['\r', '\n']).to_string())
    };
    if text.is_empty() {
        bail!("{} is empty", prompt.to_lowercase());
    }
    Ok(text)
}

/// Reads the master password. Without a terminal and without input, nobody is there to give it.
fn master() -> Result<Zeroizing<String>> {
    secret("Master password").map_err(|e| if std::io::stdin().is_terminal() { e } else { Refusal::Locked.into() })
}

/// Splits `NAME=ENTRY`.
fn variable(text: &str) -> Result<(&str, &str)> {
    let ok = |n: &str| n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') && n.starts_with(|c: char| !c.is_ascii_digit());
    text.split_once('=').filter(|(n, q)| ok(n) && !q.trim().is_empty()).with_context(|| format!("{text:?} is not in the form NAME=ENTRY"))
}

fn new_secret(prompt: &str) -> Result<Zeroizing<String>> {
    let first = secret(prompt)?;
    if std::io::stdin().is_terminal() && secret("The same again")? != first {
        bail!("the two are not the same");
    }
    Ok(first)
}

fn new_master() -> Result<Zeroizing<String>> {
    let p = new_secret("New master password")?;
    vault::check_master(&p)?;
    Ok(p)
}

/// The unlocked vault: in the running app if there is one, or else in this process.
enum Session {
    App,
    Here(Box<Vault>),
}

impl Session {
    fn open() -> Result<Session> {
        match agent::ask(&Ask::Locked)? {
            Some(Answer::Locked(false)) => Ok(Session::App),
            Some(_) => {
                agent::ask(&Ask::Unlock(master()?.to_string()))?;
                Ok(Session::App)
            }
            None => Ok(Session::Here(Box::new(open_here()?))),
        }
    }

    fn run(&mut self, request: Request) -> Result<Reply> {
        match self {
            Session::Here(v) => v.run(request),
            Session::App => match agent::ask(&Ask::Run(request))? {
                Some(Answer::Reply(r)) => Ok(r),
                _ => bail!("Klid stopped running"),
            },
        }
    }

    fn entry(&mut self, request: Request) -> Result<Info> {
        match self.run(request)? {
            Reply::Entry(i) => Ok(i),
            _ => bail!("unexpected answer"),
        }
    }

    fn text(&mut self, request: Request) -> Result<Zeroizing<String>> {
        match self.run(request)? {
            Reply::Text(t) => Ok(Zeroizing::new(t)),
            _ => bail!("unexpected answer"),
        }
    }
}

fn open_here() -> Result<Vault> {
    let path = Config::load()?.vault_path()?;
    if !path.exists() {
        bail!("there is no vault at {}; create one with `klid init`", path.display());
    }
    Vault::open(&path, master()?)
}

/// Asks the running app, or fails if it is not running.
fn app(ask: Ask) -> Result<Answer> {
    agent::ask(&ask)?.context("Klid is not running; start it with `klid start`")
}

impl ValueArgs {
    /// Asks for what is secret, because arguments end up in the shell's history.
    fn values(self, title: Option<String>, ask_password: bool) -> Result<Values> {
        let password = match self.generate {
            Some(length) => Some(generate::password(length, !self.no_symbols)?.to_string()),
            None if ask_password => Some(new_secret("Password")?.to_string()),
            None => None,
        };
        let otp = if self.otp { Some(secret("One-time code secret")?.to_string()) } else { None };
        Ok(Values { title, username: self.user, password, url: self.url, notes: self.notes, otp })
    }
}

/// Prints a line. A closed pipe, as in `klid ls | head -1`, is not an error.
fn print(text: &str) -> Result<()> {
    match writeln!(std::io::stdout(), "{text}") {
        Err(e) if e.kind() != std::io::ErrorKind::BrokenPipe => Err(e.into()),
        _ => Ok(()),
    }
}

/// Entries can come from other programs, so keep control characters away from the terminal.
fn clean(text: &str) -> String {
    text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect()
}

fn table(entries: &[Info]) -> Result<()> {
    let width = |f: fn(&Info) -> &String| entries.iter().map(|i| clean(f(i)).chars().count()).max().unwrap_or(0).min(40);
    let (a, b) = (width(|i| &i.title), width(|i| &i.username));
    for i in entries {
        let line = format!("{:a$}  {:b$}  {}", clean(&i.title), clean(&i.username), clean(&i.url));
        print(line.trim_end())?;
    }
    Ok(())
}

fn configure(action: Option<ConfigCmd>) -> Result<()> {
    match action {
        None => print(toml::to_string_pretty(&Config::load()?)?.trim_end()),
        Some(ConfigCmd::Get { name }) => print(&Config::load()?.get(&name)?),
        Some(ConfigCmd::Set { name, mut value }) => {
            if name == "vault" && !value.is_empty() && !value.starts_with("~/") {
                // The app runs in another folder.
                value = std::path::absolute(&value)?.to_str().context("the path is not valid text")?.into();
            }
            match agent::ask(&Ask::Set(name.clone(), value.clone()))? {
                Some(_) => Ok(()),
                None => Config::save(&name, &value),
            }
        }
        Some(ConfigCmd::Edit) => {
            let editor = std::env::var("VISUAL").or_else(|_| std::env::var("EDITOR")).unwrap_or_else(|_| "/usr/bin/open -W -t".into());
            // Through the shell, because the variable can contain options.
            let ok = std::process::Command::new("/bin/sh").arg("-c").arg(format!("{editor} \"$1\"")).arg("sh").arg(config::file()?).status()?.success();
            if !ok {
                bail!("the editor reported an error");
            }
            Config::load()?;
            if agent::ask(&Ask::Locked)?.is_some() {
                eprintln!("Restart Klid to use the changes: klid stop && klid start");
            }
            Ok(())
        }
        Some(ConfigCmd::Path) => print(&config::file()?.display().to_string()),
        Some(ConfigCmd::Reset) => {
            if agent::ask(&Ask::Reset)?.is_none() {
                config::reset()?;
            }
            print(&format!("The old settings are in {}", config::path()?.with_extension("toml.old").display()))
        }
    }
}

pub fn main() -> Result<()> {
    // A crash must not write the vault to a file.
    let none = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    unsafe { libc::setrlimit(libc::RLIMIT_CORE, &none) };

    // Opening Klid.app runs it without arguments.
    let in_app = std::env::args_os().len() == 1 && std::env::current_exe().is_ok_and(|e| e.ends_with("Klid.app/Contents/MacOS/Klid"));
    if in_app && !std::io::stdin().is_terminal() {
        return crate::app::run();
    }
    match Cli::parse().command {
        Cmd::Init => {
            let path = Config::load()?.vault_path()?;
            if path.exists() {
                bail!("{} already exists", path.display());
            }
            if std::io::stdin().is_terminal() {
                eprintln!("The master password opens the vault. Nobody can recover it if you forget it.");
            }
            Vault::create(&path, &new_master()?)?;
            print(&format!("Created {}", path.display()))?;
        }
        Cmd::Add { title, values } => {
            let mut s = Session::open()?;
            let v = values.values(Some(title), true)?;
            let i = s.entry(Request::Add(v))?;
            print(&format!("Added {}", clean(&i.title)))?;
        }
        Cmd::List { query, json } => match Session::open()?.run(Request::List(query.join(" ")))? {
            Reply::Entries(e) if json => print(&serde_json::to_string_pretty(&e)?)?,
            Reply::Entries(e) => table(&e)?,
            _ => bail!("unexpected answer"),
        },
        Cmd::Copy { query, field } => {
            let (field, name) = field.field();
            let (mut s, query) = (Session::open()?, query.join(" "));
            let title = s.entry(Request::Show(query.clone()))?.title;
            let seconds = Config::load()?.clear_after;
            clipboard::copy(&s.text(Request::Get(query, field))?, seconds, false)?;
            let end = if seconds > 0 { format!("; it is cleared in {seconds} seconds") } else { String::new() };
            print(&format!("Copied the {name} of {}{end}", clean(&title)))?;
        }
        Cmd::Get { query, field } => print(&Session::open()?.text(Request::Get(query.join(" "), field.field().0))?)?,
        Cmd::Otp { query } => print(&Session::open()?.text(Request::Get(query.join(" "), Field::Otp))?)?,
        Cmd::Run { env, env_otp, command } => {
            let all = env.iter().map(|e| (e, Field::Password)).chain(env_otp.iter().map(|e| (e, Field::Otp)));
            let all = all.map(|(e, field)| Ok((variable(e)?, field))).collect::<Result<Vec<_>>>()?;
            let mut s = Session::open()?;
            let mut c = std::process::Command::new(&command[0]);
            c.args(&command[1..]);
            for ((name, query), field) in all {
                c.env(name, s.text(Request::Get(query.into(), field))?.as_str());
            }
            // The command takes the place of this process, with its input, output, signals and exit code.
            return Err(c.exec()).with_context(|| format!("cannot run {:?}", command[0]));
        }
        Cmd::Show { query, json } => {
            let i = Session::open()?.entry(Request::Show(query.join(" ")))?;
            if json {
                return print(&serde_json::to_string_pretty(&i)?);
            }
            let otp = if i.otp { "yes" } else { "" }.to_string();
            for (name, value) in [("Title", &i.title), ("User", &i.username), ("URL", &i.url), ("Group", &i.group), ("Codes", &otp), ("Notes", &i.notes)] {
                if !value.is_empty() {
                    let lines: Vec<_> = value.lines().map(clean).collect();
                    print(&format!("{name:6} {}", lines.join("\n       ")))?;
                }
            }
        }
        Cmd::Edit { query, title, password, values } => {
            let nothing = title.is_none() && !password && !values.otp && values.generate.is_none();
            if nothing && values.user.is_none() && values.url.is_none() && values.notes.is_none() {
                bail!("say what to change, for example --password; see `klid edit --help`");
            }
            let (mut s, query) = (Session::open()?, query.join(" "));
            // Fails before asking for anything if the entry is not clear.
            let i = s.entry(Request::Show(query.clone()))?;
            let v = values.values(title, password)?;
            s.entry(Request::Edit(query, v))?;
            print(&format!("Changed {}", clean(&i.title)))?;
        }
        Cmd::Rm { query } => {
            let i = Session::open()?.entry(Request::Remove(query.join(" ")))?;
            print(&format!("Moved {} to the recycle bin", clean(format!("{} {}", i.title, i.username).trim_end())))?;
        }
        Cmd::Generate { length, no_symbols } => print(&generate::password(length, !no_symbols)?)?,
        Cmd::Passwd => {
            let mut v = open_here()?;
            v.change_password(new_master()?)?;
            agent::ask(&Ask::Lock)?;
            print("Changed the master password. The .bak file next to the vault still opens with the old one until the next change.")?;
        }
        Cmd::Start => {
            let ok = std::process::Command::new("/usr/bin/open").arg("-g").arg(login::bundle()?).status()?.success();
            if !ok {
                bail!("macOS could not open Klid.app");
            }
            if let (_, Some(p)) = Config::load_or_default() {
                eprintln!("klid: {p}");
            }
        }
        Cmd::Stop => drop(app(Ask::Quit)?),
        Cmd::Unlock => {
            if let Answer::Locked(true) = app(Ask::Locked)? {
                app(Ask::Unlock(master()?.to_string()))?;
            }
        }
        Cmd::Lock => drop(app(Ask::Lock)?),
        Cmd::Open => drop(app(Ask::Show)?),
        Cmd::Settings => drop(app(Ask::Settings)?),
        Cmd::Status { json } => {
            let state = agent::ask(&Ask::Locked)?;
            if json {
                let locked = !matches!(state, Some(Answer::Locked(false)));
                let vault = Config::load()?.vault_path()?;
                return print(&serde_json::to_string_pretty(&serde_json::json!({ "running": state.is_some(), "locked": locked, "vault": vault }))?);
            }
            print(match state {
                Some(Answer::Locked(false)) => "Running, unlocked",
                Some(_) => "Running, locked",
                None => "Not running",
            })?;
            print(&format!("Vault: {}", Config::load()?.vault_path()?.display()))?;
        }
        Cmd::Login { state: State::Status } => print(if login::enabled() { "on" } else { "off" })?,
        Cmd::Login { state } => login::set(matches!(state, State::On))?,
        Cmd::Config { action } => configure(action)?,
        Cmd::Skill { action: None } => print(skill::TEXT.trim_end())?,
        Cmd::Skill { action: Some(SkillCmd::Install { to, copy }) } => {
            for p in skill::install(to, copy)? {
                print(&format!("Installed {}", p.display()))?;
            }
        }
        Cmd::Skill { action: Some(SkillCmd::Remove { from }) } => {
            for p in skill::remove(from)? {
                print(&format!("Removed {}", p.display()))?;
            }
        }
        Cmd::Completions { shell } => clap_complete::generate(shell, &mut Cli::command(), "klid", &mut std::io::stdout()),
        Cmd::App => crate::app::run()?,
        Cmd::ClearClipboard { change, seconds } => clipboard::clear_later(change, seconds),
    }
    Ok(())
}
