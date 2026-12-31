//! The menu bar app: holds the unlocked vault, and shows the search window.
mod form;
mod settings;
mod ui;

use crate::{
    agent::{self, Agent, Approval, Event},
    clipboard, config::{self, Config}, generate, login,
    vault::{self, Field, Info, Reply, Request, Values},
};
use anyhow::{Context, Result, bail};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState, hotkey::HotKey};
use objc2::{
    DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::Retained,
    runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject, Sel},
    sel,
};
use objc2_app_kit::*;
use objc2_foundation::*;
use std::{
    cell::{Cell, OnceCell, RefCell},
    collections::VecDeque,
    fs::File,
    sync::{Arc, mpsc::{Receiver, channel}},
    time::{Duration, Instant},
};
use settings::Settings;
use ui::Ui;
use zeroize::Zeroizing;

const KEYS: &str = "↩ password   ⌘U user name   ⌘T one-time code   ⌘O open site   ⌘N new   ⌘E edit   ⌘⌫ delete   ⌘, settings";
const NO_VAULT: &str = "There is no vault yet. Press ↩ to create one.";
const LOCKED: &str = "Locked. Type the master password and press ↩.";
const POLL: f64 = 0.3;
/// Seconds until a question that nobody answers counts as denied.
const PATIENCE: u64 = 60;

pub struct State {
    agent: Arc<Agent>,
    config: RefCell<Config>,
    /// Why the settings file could not be used.
    problem: RefCell<Option<String>>,
    settings: OnceCell<Retained<Settings>>,
    rows: RefCell<Vec<Info>>,
    ui: OnceCell<Ui>,
    status_item: OnceCell<Retained<NSStatusItem>>,
    hotkeys: OnceCell<GlobalHotKeyManager>,
    hotkey: Cell<Option<HotKey>>,
    events: Receiver<Event>,
    approvals: RefCell<VecDeque<Approval>>,
    /// Whether the next question is about to open, or open.
    asking: Cell<bool>,
    /// When to close the open dialog.
    dialog: Cell<Option<Dialog>>,
    _lock: File,
}

#[derive(Clone, Copy)]
struct Dialog {
    expires: Option<Instant>,
    needs_vault: bool,
}

thread_local!(static APP: OnceCell<Retained<Delegate>> = const { OnceCell::new() });

fn with_app<T>(f: impl FnOnce(&Delegate) -> T) -> Option<T> {
    let app = APP.with(|a| a.get().cloned())?;
    Some(f(&app))
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and Delegate does not implement Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "KlidDelegate"]
    #[ivars = State]
    pub struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl NSApplicationDelegate for Delegate {
        #[unsafe(method(applicationDidFinishLaunching:))]
        fn launched(&self, _n: &NSNotification) {
            self.start();
        }

        #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
        fn reopened(&self, _app: &NSApplication, _visible: bool) -> bool {
            self.show();
            false
        }
    }

    unsafe impl NSWindowDelegate for Delegate {
        #[unsafe(method(windowDidResignKey:))]
        fn resigned(&self, _n: &NSNotification) {
            #[cfg(debug_assertions)]
            if std::env::var_os("KLID_POSE").is_some() {
                return;
            }
            self.hide();
        }
    }

    unsafe impl NSControlTextEditingDelegate for Delegate {
        #[unsafe(method(controlTextDidChange:))]
        fn typed(&self, _n: &NSNotification) {
            self.search();
        }
    }

    unsafe impl NSTextFieldDelegate for Delegate {}

    unsafe impl NSTableViewDataSource for Delegate {
        #[unsafe(method(numberOfRowsInTableView:))]
        fn row_count(&self, _t: &NSTableView) -> isize {
            self.ivars().rows.borrow().len() as isize
        }
    }

    unsafe impl NSTableViewDelegate for Delegate {
        #[unsafe(method_id(tableView:viewForTableColumn:row:))]
        fn row_view(&self, _t: &NSTableView, _c: Option<&NSTableColumn>, row: isize) -> Option<Retained<NSView>> {
            let index = usize::try_from(row).unwrap_or(usize::MAX);
            self.ivars().rows.borrow().get(index).map(|i| ui::row(self.mtm(), i, index))
        }
    }

    unsafe impl NSMenuDelegate for Delegate {
        #[unsafe(method(menuNeedsUpdate:))]
        fn menu_opens(&self, menu: &NSMenu) {
            self.fill_menu(menu);
        }
    }

    impl Delegate {
        #[unsafe(method(tick:))]
        fn tick_(&self, _t: &AnyObject) {
            self.tick();
        }

        #[unsafe(method(finishUnlock:))]
        fn finish_unlock_(&self, _o: Option<&AnyObject>) {
            self.finish_unlock();
        }

        #[unsafe(method(askNext:))]
        fn ask_next_(&self, _o: Option<&AnyObject>) {
            self.ask_next();
        }

        #[cfg(debug_assertions)]
        #[unsafe(method(capture:))]
        fn capture_(&self, _o: Option<&AnyObject>) {
            capture(&self.ui().panel, &std::env::var("KLID_SNAPSHOT").unwrap());
        }

        #[cfg(debug_assertions)]
        #[unsafe(method(pressKeys:))]
        fn press_keys(&self, _o: Option<&AnyObject>) {
            self.press(&std::env::var("KLID_PRESS").unwrap());
        }

        #[unsafe(method(resetIcon:))]
        fn reset_icon(&self, _o: Option<&AnyObject>) {
            self.icon("key.horizontal", "Klid");
        }

        #[unsafe(method(lockNow:))]
        fn lock_now(&self, _o: Option<&AnyObject>) {
            self.lock();
        }

        #[unsafe(method(rowDoubleClicked:))]
        fn double_clicked(&self, _o: Option<&AnyObject>) {
            self.copy(self.selected(), Field::Password);
        }

        #[unsafe(method(menuShow:))]
        fn menu_show(&self, _o: Option<&AnyObject>) {
            self.show();
        }

        #[unsafe(method(menuNew:))]
        fn menu_new(&self, _o: Option<&AnyObject>) {
            self.edit(None);
        }

        #[unsafe(method(menuSettings:))]
        fn menu_settings(&self, _o: Option<&AnyObject>) {
            self.show_settings();
        }

        #[unsafe(method(menuLogin:))]
        fn menu_login(&self, _o: Option<&AnyObject>) {
            if let Err(e) = login::set(!login::enabled()) {
                self.report(&format!("{e:#}"));
            }
        }

        #[unsafe(method(menuQuit:))]
        fn menu_quit(&self, _o: Option<&AnyObject>) {
            self.quit();
        }
    }
);

/// Starts the app and returns when it quits.
pub fn run() -> Result<()> {
    let mtm = MainThreadMarker::new().context("the app must start on the main thread")?;
    let lock = File::create(config::data_dir()?.join("app.lock"))?;
    if lock.try_lock().is_err() {
        // Another copy is running, so open its window instead.
        return agent::ask(&agent::Ask::Show).map(drop);
    }
    let (config, problem) = Config::load_or_default();
    let agent = Arc::new(Agent::new(&config)?);
    let (sender, events) = channel();
    agent::listen(agent.clone(), sender)?;
    let state = State {
        agent,
        config: RefCell::new(config),
        problem: RefCell::new(problem),
        settings: OnceCell::new(),
        rows: RefCell::default(),
        ui: OnceCell::new(),
        status_item: OnceCell::new(),
        hotkeys: OnceCell::new(),
        hotkey: Cell::new(None),
        events,
        approvals: RefCell::default(),
        asking: Cell::new(false),
        dialog: Cell::new(None),
        _lock: lock,
    };
    let this = Delegate::alloc(mtm).set_ivars(state);
    let delegate: Retained<Delegate> = unsafe { msg_send![super(this), init] };
    APP.with(|a| a.set(delegate.clone())).ok();
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    app.run();
    Ok(())
}

impl Delegate {
    fn ui(&self) -> &Ui {
        self.ivars().ui.get_or_init(|| ui::build(self.mtm(), self))
    }

    fn start(&self) {
        let s = self.ivars();
        #[cfg(debug_assertions)]
        if let Ok(path) = std::env::var("KLID_SNAPSHOT") {
            return self.snapshot(&path);
        }
        let bar = NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
        let menu = NSMenu::new(self.mtm());
        menu.setAutoenablesItems(false);
        menu.setDelegate(Some(ProtocolObject::from_ref(self)));
        bar.setMenu(Some(&menu));
        let _ = s.status_item.set(bar);
        self.add_edit_menu();
        self.icon("key.horizontal", "Klid");
        if let Err(e) = self.register_hotkey() {
            self.report(&format!("The hotkey does not work: {e:#}"));
        }
        if let Some(p) = &*s.problem.borrow() {
            self.report(p);
        }
        let timer = unsafe { NSTimer::timerWithTimeInterval_target_selector_userInfo_repeats(POLL, self, sel!(tick:), None, true) };
        unsafe { NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes) };
        unsafe {
            NSWorkspace::sharedWorkspace().notificationCenter().addObserver_selector_name_object(
                self, sel!(lockNow:), Some(NSWorkspaceWillSleepNotification), None,
            );
            NSDistributedNotificationCenter::defaultCenter().addObserver_selector_name_object(
                self, sel!(lockNow:), Some(ns_string!("com.apple.screenIsLocked")), None,
            );
        }
    }

    fn release_hotkey(&self) {
        let s = self.ivars();
        if let (Some(m), Some(k)) = (s.hotkeys.get(), s.hotkey.take()) {
            let _ = m.unregister(k);
        }
    }

    fn register_hotkey(&self) -> Result<()> {
        let s = self.ivars();
        self.release_hotkey();
        let name = s.config.borrow().hotkey.clone();
        let key: HotKey = name.parse().with_context(|| format!("{name:?} is not a hotkey"))?;
        if s.hotkeys.get().is_none() {
            let _ = s.hotkeys.set(GlobalHotKeyManager::new()?);
        }
        s.hotkeys.get().expect("just set").register(key).with_context(|| format!("another app may be using {name}"))?;
        s.hotkey.set(Some(key));
        // Carbon calls this on the main thread, where APP lives.
        GlobalHotKeyEvent::set_event_handler(Some(|e: GlobalHotKeyEvent| {
            if e.state() == HotKeyState::Pressed {
                with_app(|a| if a.ui().panel.isVisible() { a.hide() } else { a.show() });
            }
        }));
        Ok(())
    }

    /// The menu is never visible, but it gives text fields their usual shortcuts.
    fn add_edit_menu(&self) {
        let mtm = self.mtm();
        let edit = NSMenu::initWithTitle(NSMenu::alloc(mtm), ns_string!("Edit"));
        for (title, action, key) in [
            ("Undo", sel!(undo:), "z"),
            ("Redo", sel!(redo:), "Z"),
            ("Cut", sel!(cut:), "x"),
            ("Copy", sel!(copy:), "c"),
            ("Paste", sel!(paste:), "v"),
            ("Select All", sel!(selectAll:), "a"),
            ("Close", sel!(performClose:), "w"),
        ] {
            unsafe { edit.addItemWithTitle_action_keyEquivalent(&NSString::from_str(title), Some(action), &NSString::from_str(key)) };
        }
        let (bar, holder) = (NSMenu::new(mtm), NSMenuItem::new(mtm));
        holder.setSubmenu(Some(&edit));
        bar.addItem(&holder);
        NSApplication::sharedApplication(mtm).setMainMenu(Some(&bar));
    }

    // ---- settings ----

    fn settings(&self) -> &Settings {
        self.ivars().settings.get_or_init(|| Settings::new(self.mtm()))
    }

    fn show_settings(&self) {
        self.hide();
        self.settings().show();
        // Tests use the window like this.
        #[cfg(debug_assertions)]
        if let Ok(steps) = std::env::var("KLID_STEPS") {
            self.settings().simulate(&steps);
        }
    }

    /// Changes a setting from the window, which applies right away. Changes in the file wait for
    /// a restart, which locks the vault, so that a program cannot turn off the approvals by itself.
    fn change_setting(&self, key: &str, text: &str) -> Result<()> {
        let s = self.ivars();
        let (old, new) = (s.config.borrow().clone(), s.config.borrow().with(key, text)?);
        if key == "vault" && !new.vault_path()?.is_file() && !text.is_empty() {
            bail!("there is no file at {text}");
        }
        s.config.replace(new.clone());
        let apply = || -> Result<()> {
            if key == "hotkey" {
                self.register_hotkey()?;
            }
            Config::save(key, text)?;
            s.agent.configure(&new)
        };
        apply().inspect_err(|_| {
            s.config.replace(old);
            if key == "hotkey" {
                let _ = self.register_hotkey();
            }
        })
    }

    /// Puts the default settings back, except for the vault's location.
    fn reset_settings(&self) -> Result<()> {
        let s = self.ivars();
        config::reset()?;
        s.problem.replace(None);
        let new = Config { vault: s.config.borrow().vault.clone(), ..Config::default() };
        s.config.replace(new.clone());
        s.agent.configure(&new)?;
        self.register_hotkey()
    }

    fn tick(&self) {
        let s = self.ivars();
        while let Ok(e) = s.events.try_recv() {
            match e {
                Event::Show => {
                    self.show();
                    #[cfg(debug_assertions)]
                    if std::env::var_os("KLID_PRESS").is_some() {
                        self.later(sel!(pressKeys:), 0.3);
                    }
                }
                Event::Quit => self.quit(),
                Event::Settings => self.show_settings(),
                Event::Set(change, done) => {
                    // The program may have given up.
                    let _ = done.send(match change {
                        Some((key, value)) => self.change_setting(&key, &value),
                        None => self.reset_settings(),
                    });
                    self.settings().refresh();
                }
                Event::Approve(a) => s.approvals.borrow_mut().push_back(a),
            }
        }
        s.agent.lock_if_idle(s.config.borrow().lock_after);
        #[cfg(debug_assertions)]
        if std::env::var("KLID_APPROVE").is_ok_and(|v| v == "space") {
            self.press_space();
        }
        // This also runs while a dialog is open.
        if let Some(d) = s.dialog.get()
            && (d.expires.is_some_and(|e| Instant::now() > e) || d.needs_vault && s.agent.locked()) {
                self.close_dialog();
            }
        if !s.asking.get() && !s.approvals.borrow().is_empty() {
            s.asking.set(true);
            // Not from here, because the timer has to go on while the question is open.
            self.later(sel!(askNext:), 0.0);
        }
        // The command line can lock and unlock too.
        if self.ui().panel.isVisible() && s.agent.locked() == self.ui().password.isHidden() {
            self.reset();
        }
    }

    fn quit(&self) {
        self.ivars().agent.lock();
        NSApplication::sharedApplication(self.mtm()).terminate(None);
    }

    // ---- approval ----

    fn ask_next(&self) {
        let s = self.ivars();
        let next = s.approvals.borrow_mut().pop_front();
        if let Some(a) = next {
            let allowed = self.allows(&a);
            // The program may have given up.
            let _ = a.answer.send(allowed);
        }
        s.asking.set(false);
    }

    fn allows(&self, a: &Approval) -> bool {
        #[cfg(debug_assertions)]
        match std::env::var("KLID_APPROVE").as_deref() {
            Ok("allow") => return true,
            Ok("deny") => return false,
            _ => {}
        }
        let alert = ui::question(self.mtm(), a);
        let dialog = Dialog { expires: Some(Instant::now() + patience()), needs_vault: a.needs_vault };
        self.dialog(dialog, || alert.runModal() == NSAlertSecondButtonReturn)
    }

    /// Runs a dialog in front of other apps, and then goes back to the one that was used before.
    fn dialog<T>(&self, dialog: Dialog, run: impl FnOnce() -> T) -> T {
        let before = NSWorkspace::sharedWorkspace().frontmostApplication();
        // Without this, the keys would go to another app.
        #[allow(deprecated)]
        NSApplication::sharedApplication(self.mtm()).activateIgnoringOtherApps(true);
        self.ivars().dialog.set(Some(dialog));
        let out = run();
        self.ivars().dialog.set(None);
        if let Some(b) = before.filter(|b| b.processIdentifier() != std::process::id() as i32) {
            b.activateWithOptions(NSApplicationActivationOptions::empty());
        }
        out
    }

    /// Presses the space bar in the open question, as someone typing in another app might.
    #[cfg(debug_assertions)]
    fn press_space(&self) {
        let app = NSApplication::sharedApplication(self.mtm());
        let Some(w) = app.modalWindow() else { return };
        for kind in [NSEventType::KeyDown, NSEventType::KeyUp] {
            let e = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
                kind, NSPoint::ZERO, NSEventModifierFlags::empty(), 0.0, w.windowNumber(), None, ns_string!(" "), ns_string!(" "), false, 49,
            );
            app.postEvent_atStart(&e.unwrap(), false);
        }
    }

    /// Closes the open dialog, which counts as denied or cancelled.
    fn close_dialog(&self) {
        let app = NSApplication::sharedApplication(self.mtm());
        if app.modalWindow().is_none() {
            return;
        }
        app.stopModalWithCode(NSModalResponseCancel);
        // The dialog notices only when an event arrives.
        let wake = NSEvent::otherEventWithType_location_modifierFlags_timestamp_windowNumber_context_subtype_data1_data2(
            NSEventType::ApplicationDefined, NSPoint::ZERO, NSEventModifierFlags::empty(), 0.0, 0, None, 0, 0, 0,
        );
        if let Some(e) = wake {
            app.postEvent_atStart(&e, true);
        }
    }

    // ---- window ----

    fn show(&self) {
        self.reset();
        let ui = self.ui();
        let mouse = NSEvent::mouseLocation();
        let screens = NSScreen::screens(self.mtm());
        let screen = screens.iter().find(|s| {
            let f = s.frame();
            mouse.x >= f.origin.x && mouse.x < f.origin.x + f.size.width && mouse.y >= f.origin.y && mouse.y <= f.origin.y + f.size.height
        });
        if let Some(f) = screen.or_else(|| NSScreen::mainScreen(self.mtm())).map(|s| s.visibleFrame()) {
            let x = f.origin.x + (f.size.width - ui::W) / 2.0;
            let y = f.origin.y + (f.size.height - ui::H) * 0.6;
            ui.panel.setFrameOrigin(NSPoint::new(x, y));
        }
        ui.panel.makeKeyAndOrderFront(None);
        self.focus();
    }

    fn hide(&self) {
        let ui = self.ui();
        ui.panel.orderOut(None);
        ui.password.setStringValue(ns_string!(""));
        ui.search.setStringValue(ns_string!(""));
        self.ivars().rows.borrow_mut().clear();
        ui.table.reloadData();
    }

    /// Shows the field for the master password or the one for searching, both empty.
    fn reset(&self) {
        let (ui, s) = (self.ui(), self.ivars());
        let locked = s.agent.locked();
        ui.password.setStringValue(ns_string!(""));
        ui.search.setStringValue(ns_string!(""));
        ui.password.setHidden(!locked);
        ui.search.setHidden(locked);
        self.search();
        if locked {
            let problem = s.problem.borrow();
            self.status(problem.as_deref().unwrap_or(if s.agent.exists() { LOCKED } else { NO_VAULT }));
        }
        self.focus();
    }

    fn focus(&self) {
        let ui = self.ui();
        if ui.password.isHidden() {
            ui.panel.makeFirstResponder(Some(&ui.search));
        } else {
            ui.panel.makeFirstResponder(Some(&ui.password));
        }
    }

    fn search(&self) {
        let (ui, s) = (self.ui(), self.ivars());
        let mut rows = vec![];
        if !s.agent.locked() {
            match s.agent.run(Request::List(ui.search.stringValue().to_string())) {
                Ok(Reply::Entries(e)) => {
                    self.status(if e.is_empty() { "Nothing found. Press ⌘N to add an entry." } else { KEYS });
                    rows = e;
                }
                Ok(_) => {}
                Err(e) => self.status(&format!("{e:#}")),
            }
        }
        let any = !rows.is_empty();
        s.rows.replace(rows);
        ui.table.reloadData();
        if any {
            self.select(0);
        }
    }

    fn select(&self, row: usize) {
        let t = &self.ui().table;
        t.selectRowIndexes_byExtendingSelection(&NSIndexSet::indexSetWithIndex(row), false);
        t.scrollRowToVisible(row as isize);
    }

    fn selected(&self) -> Option<usize> {
        usize::try_from(self.ui().table.selectedRow()).ok()
    }

    fn move_by(&self, delta: isize) {
        let len = self.ivars().rows.borrow().len() as isize;
        if len > 0 {
            let at = self.selected().map_or(0, |r| r as isize + delta);
            self.select(at.clamp(0, len - 1) as usize);
        }
    }

    /// Handles a key in the window. Returns false to let macOS handle it.
    fn key_down(&self, e: &NSEvent) -> bool {
        // An input method that is composing text needs Return, Escape and the arrows.
        if let Some(editor) = self.ui().search.currentEditor().and_then(|e| e.downcast::<NSTextView>().ok())
            && NSTextInputClient::hasMarkedText(&*editor) {
                return false;
            }
        let flags = e.modifierFlags();
        let cmd = flags.contains(NSEventModifierFlags::Command);
        let ctrl = flags.contains(NSEventModifierFlags::Control);
        let chars = e.charactersIgnoringModifiers().map(|c| c.to_string().to_lowercase()).unwrap_or_default();
        match e.keyCode() {
            53 => self.hide(),
            36 | 76 if !self.ui().password.isHidden() && !self.ivars().agent.exists() => self.create_vault(),
            36 | 76 if !self.ui().password.isHidden() => self.unlock(),
            36 | 76 => self.copy(self.selected(), Field::Password),
            125 => self.move_by(1),
            126 => self.move_by(-1),
            121 => self.move_by(8),
            116 => self.move_by(-8),
            51 if cmd => self.delete(),
            _ if ctrl && chars == "n" => self.move_by(1),
            _ if ctrl && chars == "p" => self.move_by(-1),
            _ if cmd => {
                let app = NSApplication::sharedApplication(self.mtm());
                let edit = |action: Sel| unsafe { app.sendAction_to_from(action, None, None) };
                match chars.as_str() {
                    "c" => self.copy(self.selected(), Field::Password),
                    "u" => self.copy(self.selected(), Field::Username),
                    "t" => self.copy(self.selected(), Field::Otp),
                    "o" => self.open_site(),
                    "n" => self.edit(None),
                    "e" => {
                        if let Some(i) = self.row(self.selected()) {
                            self.edit(Some(i));
                        }
                    }
                    "l" => self.lock(),
                    "," => self.show_settings(),
                    // An accessory app has no Edit menu to provide these.
                    "v" => drop(edit(sel!(paste:))),
                    "x" => drop(edit(sel!(cut:))),
                    "a" => drop(edit(sel!(selectAll:))),
                    d if d.len() == 1 && ("1"..="9").contains(&d) => {
                        self.copy(d.parse::<usize>().ok().map(|n| n - 1), Field::Password);
                    }
                    _ => return false,
                }
            }
            _ => return false,
        }
        true
    }

    // ---- actions ----

    fn unlock(&self) {
        self.status("Unlocking…");
        // Lets the window show the message first, because this takes a moment.
        self.later(sel!(finishUnlock:), 0.02);
    }

    fn finish_unlock(&self) {
        let ui = self.ui();
        let password = Zeroizing::new(ui.password.stringValue().to_string());
        // Return was pressed twice, or the window was closed.
        if password.is_empty() || ui.password.isHidden() {
            return self.status(LOCKED);
        }
        match self.ivars().agent.unlock(password) {
            Ok(()) => self.reset(),
            Err(e) => {
                ui.password.setStringValue(ns_string!(""));
                self.status(&format!("{e:#}"));
            }
        }
    }

    fn lock(&self) {
        self.ivars().agent.lock();
        if self.ui().panel.isVisible() {
            self.reset();
        }
    }

    fn row(&self, row: Option<usize>) -> Option<Info> {
        self.ivars().rows.borrow().get(row?).cloned()
    }

    fn copy(&self, row: Option<usize>, field: Field) {
        let Some(i) = self.row(row) else { return };
        let s = self.ivars();
        let done = || -> Result<()> {
            let Reply::Text(text) = s.agent.run(Request::GetId(i.id, field))? else { bail!("unexpected answer") };
            clipboard::copy(&Zeroizing::new(text), s.config.borrow().clear_after, true)
        };
        match done() {
            Ok(()) => {
                self.hide();
                self.done("Copied");
            }
            Err(e) => self.status(&format!("{e:#}")),
        }
    }

    /// Shows for a moment in the menu bar that something worked.
    fn done(&self, what: &str) {
        self.icon("checkmark", what);
        self.later(sel!(resetIcon:), 1.2);
    }

    /// Asks for values until `save` accepts them. What was typed stays in the fields after a mistake.
    fn ask(&self, [title, detail, button]: [&str; 3], needs_vault: bool, mut values: Vec<Zeroizing<String>>, fields: impl Fn(&[Zeroizing<String>]) -> Vec<form::Field<'_>>, save: impl Fn(&[Zeroizing<String>]) -> Result<()>) -> bool {
        let mut detail = detail.to_string();
        loop {
            let show = || self.dialog(Dialog { expires: None, needs_vault }, || form::form(self.mtm(), title, &detail, button, &fields(&values)));
            #[cfg(not(debug_assertions))]
            let typed = show();
            // Tests give the text of all fields at once, and don't correct mistakes.
            #[cfg(debug_assertions)]
            let typed = match std::env::var("KLID_FORM") {
                Err(_) => show(),
                Ok(_) if detail.starts_with("Not saved") => {
                    eprintln!("{detail}");
                    None
                }
                Ok(t) => Some(t.split('|').map(String::from).collect()),
            };
            let Some(typed) = typed else { return false };
            values = typed.into_iter().map(Zeroizing::new).collect();
            match save(&values) {
                Ok(()) => return true,
                Err(e) => detail = format!("Not saved: {e:#}"),
            }
        }
    }

    /// Edits an entry, or adds one.
    fn edit(&self, entry: Option<Info>) {
        use form::Field::*;
        let s = self.ivars();
        if s.agent.locked() {
            return;
        }
        self.hide();
        let new = entry.is_none();
        let (id, old) = match entry {
            Some(i) => (i.id, [i.title, i.username, String::new(), "false".into(), i.url, String::new(), i.notes]),
            None => (String::new(), ["", "", "", "true", "", "", ""].map(String::from)),
        };
        let (title, button, detail) = if new {
            ("New entry", "Add", "")
        } else {
            ("Edit entry", "Save", "Leave the password and the one-time code secret empty to keep them.")
        };
        let saved = self.ask([title, detail, button], true, old.map(Zeroizing::new).into(), |v| vec![
            Line("Title", &v[0]),
            Line("User name", &v[1]),
            Secret("Password", &v[2]),
            Check("Generate a password, unless one is typed", v[3].as_str() == "true"),
            Line("Website", &v[4]),
            Secret("One-time code secret or otpauth:// link (optional)", &v[5]),
            Text("Notes", &v[6]),
        ], |v| {
            let password = match (v[2].as_str(), v[3].as_str()) {
                ("", "true") => Some(generate::password(generate::LENGTH, true)?.to_string()),
                ("", _) if new => bail!("type a password, or generate one"),
                ("", _) => None,
                (p, _) => Some(p.to_string()),
            };
            let values = Values {
                title: Some(v[0].trim().into()),
                username: Some(v[1].trim().into()),
                password,
                url: Some(v[4].trim().into()),
                notes: Some(v[6].to_string()),
                otp: Some(v[5].to_string()).filter(|o| !o.trim().is_empty()),
            };
            s.agent.run(if new { Request::Add(values) } else { Request::Edit(id.clone(), values) }).map(drop)
        });
        if saved {
            self.done("Saved");
        }
    }

    /// Moves the selected entry to the recycle bin.
    fn delete(&self) {
        let Some(i) = self.row(self.selected()) else { return };
        self.hide();
        let title = format!("Delete “{}”?", i.title);
        let detail = "It moves to the vault's recycle bin, where KeePass apps can restore it.";
        if self.ask([&title, detail, "Delete"], true, vec![], |_| vec![], |_| self.ivars().agent.run(Request::Remove(i.id.clone())).map(drop)) {
            self.done("Deleted");
        }
    }

    fn create_vault(&self) {
        use form::Field::Secret;
        if let Some(p) = &*self.ivars().problem.borrow() {
            // The file may name a vault somewhere else, so a new one could be a mistake.
            return self.status(p);
        }
        self.hide();
        let detail = "The master password opens the vault. Nobody can recover it if you forget it. Four or more random words work well.";
        let empty = vec![Zeroizing::default(), Zeroizing::default()];
        let made = self.ask(["Create your vault", detail, "Create"], false, empty, |v| vec![Secret("Master password", &v[0]), Secret("The same again", &v[1])], |v| {
            new_master(&v[0], &v[1])?;
            self.ivars().agent.create(v[0].clone())
        });
        if made {
            self.done("Created");
        }
    }

    /// Returns whether the password was changed.
    fn change_master(&self) -> bool {
        use form::Field::Secret;
        let empty = vec![Zeroizing::default(), Zeroizing::default(), Zeroizing::default()];
        let detail = "Nobody can recover it if you forget it. The vault is locked afterwards. The .bak file next to it still opens with the old password until the next change.";
        self.ask(["Change the master password", detail, "Change"], false, empty, |v| {
            vec![Secret("Current master password", &v[0]), Secret("New master password", &v[1]), Secret("The same again", &v[2])]
        }, |v| {
            new_master(&v[1], &v[2])?;
            self.ivars().agent.change_password(v[0].clone(), v[1].clone())
        })
    }

    fn open_site(&self) {
        let Some(i) = self.row(self.selected()) else { return };
        let url = if i.url.contains("://") { i.url } else { format!("https://{}", i.url) };
        // Other schemes could start any app or open any file.
        let web = url.starts_with("https://") || url.starts_with("http://");
        match NSURL::URLWithString(&NSString::from_str(&url)).filter(|_| web && url != "https://") {
            Some(u) => {
                self.hide();
                NSWorkspace::sharedWorkspace().openURL(&u);
            }
            None => self.status("This entry has no web address."),
        }
    }

    // ---- menu bar ----

    fn fill_menu(&self, menu: &NSMenu) {
        menu.removeAllItems();
        let add = |title: &str, action: Sel| {
            let item = unsafe { menu.addItemWithTitle_action_keyEquivalent(&NSString::from_str(title), Some(action), ns_string!("")) };
            unsafe { item.setTarget(Some(self)) };
            item
        };
        add("Search Passwords…", sel!(menuShow:));
        add("New Entry…", sel!(menuNew:)).setEnabled(!self.ivars().agent.locked());
        add("Lock", sel!(lockNow:)).setEnabled(!self.ivars().agent.locked());
        menu.addItem(&NSMenuItem::separatorItem(self.mtm()));
        add("Settings…", sel!(menuSettings:));
        add("Launch at Login", sel!(menuLogin:)).setState(if login::enabled() { NSControlStateValueOn } else { NSControlStateValueOff });
        add("Quit Klid", sel!(menuQuit:));
    }

    fn icon(&self, name: &str, text: &str) {
        if let Some(b) = self.ivars().status_item.get().and_then(|b| b.button(self.mtm())) {
            b.setImage(ui::symbol(name, text).as_deref());
            b.setToolTip(Some(&NSString::from_str(text)));
        }
    }

    fn later(&self, action: Sel, delay: f64) {
        unsafe { self.performSelector_withObject_afterDelay(action, None, delay) };
    }

    fn status(&self, message: &str) {
        self.ui().status.setStringValue(&NSString::from_str(message));
    }

    /// Shows a problem while the window may be closed.
    fn report(&self, message: &str) {
        self.status(message);
        eprintln!("klid: {message}");
        self.icon("exclamationmark.triangle", message);
    }

    /// Presses keys, given as `code+letter`, for example `125,0u` for Down and then Command-U.
    #[cfg(debug_assertions)]
    fn press(&self, keys: &str) {
        for k in keys.split(',').filter(|k| !k.is_empty()) {
            let digits = k.trim_end_matches(|c: char| c.is_alphabetic());
            let letter = NSString::from_str(&k[digits.len()..]);
            let flags = if letter.is_empty() { NSEventModifierFlags::empty() } else { NSEventModifierFlags::Command };
            let e = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
                NSEventType::KeyDown, NSPoint::ZERO, flags, 0.0, 0, None, &letter, &letter, false, digits.parse().unwrap(),
            ).unwrap();
            eprintln!("key {k}: handled {}", self.key_down(&e));
        }
    }

    /// Draws the window into a PNG for development, without showing it. KLID_KEYS are pressed first.
    #[cfg(debug_assertions)]
    fn snapshot(&self, path: &str) {
        let ui = self.ui();
        if let Some(n) = std::env::var("KLID_TAB").ok().and_then(|n| n.parse().ok()) {
            self.settings().select_tab(n);
            self.settings().simulate(&std::env::var("KLID_STEPS").unwrap_or_default());
            self.settings().show();
            // macOS needs a moment to draw it.
            NSRunLoop::mainRunLoop().runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(1.0));
            return capture(self.settings().window(), path);
        }
        self.reset();
        if let Ok(p) = std::env::var("KLID_TYPE_PASSWORD") {
            ui.password.setStringValue(&NSString::from_str(&p));
            self.finish_unlock();
        }
        if let Ok(q) = std::env::var("KLID_QUERY") {
            ui.search.setStringValue(&NSString::from_str(&q));
            self.search();
        }
        self.press(&std::env::var("KLID_KEYS").unwrap_or_default());
        eprintln!("status: {}", ui.status.stringValue());
        let view = ui.panel.contentView().unwrap();
        // For the website: KLID_POSE=light or dark shows the window for a moment and captures it
        // as macOS draws it, on a plain background that hides the desktop.
        if let Ok(look) = std::env::var("KLID_POSE") {
            let name = unsafe { if look == "light" { NSAppearanceNameAqua } else { NSAppearanceNameDarkAqua } };
            NSApplication::sharedApplication(self.mtm()).setAppearance(NSAppearance::appearanceNamed(name).as_deref());
            let back = NSBox::initWithFrame(NSBox::alloc(self.mtm()), view.bounds());
            back.setBoxType(NSBoxType::Custom);
            back.setBorderWidth(0.0);
            back.setFillColor(&NSColor::windowBackgroundColor());
            view.addSubview_positioned_relativeTo(&back, NSWindowOrderingMode::Below, None);
            ui.panel.setSharingType(NSWindowSharingType::ReadOnly);
            ui.panel.center();
            ui.panel.makeKeyAndOrderFront(None);
            return self.later(sel!(capture:), 1.0);
        }
        view.layoutSubtreeIfNeeded();
        let rep = view.bitmapImageRepForCachingDisplayInRect(view.bounds()).unwrap();
        view.cacheDisplayInRect_toBitmapImageRep(view.bounds(), &rep);
        let png = unsafe { rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new()) }.unwrap();
        std::fs::write(path, png.to_vec()).unwrap();
        std::process::exit(0);
    }
}

fn new_master(password: &str, again: &str) -> Result<()> {
    vault::check_master(password)?;
    if password != again {
        bail!("the two are not the same");
    }
    Ok(())
}

/// How long a question stays open. Tests set `KLID_APPROVE` to a number of seconds.
fn patience() -> Duration {
    #[cfg(debug_assertions)]
    if let Some(s) = std::env::var("KLID_APPROVE").ok().and_then(|s| s.parse().ok()) {
        return Duration::from_secs(s);
    }
    Duration::from_secs(PATIENCE)
}

/// Saves the window as macOS shows it. An app may capture its own windows without permission.
#[cfg(debug_assertions)]
fn capture(w: &NSWindow, path: &str) {
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGWindowListCreateImage(bounds: NSRect, list: u32, window: u32, options: u32) -> *mut AnyObject;
    }
    // CGRectNull means the window's own bounds; 8 is "including this window", 1 leaves out the shadow.
    let null = NSRect::new(NSPoint::new(f64::INFINITY, f64::INFINITY), NSSize::ZERO);
    unsafe {
        let image = CGWindowListCreateImage(null, 8, w.windowNumber() as u32, 1);
        assert!(!image.is_null(), "macOS gave no image");
        let rep: Retained<NSBitmapImageRep> = msg_send![<NSBitmapImageRep as objc2::AnyThread>::alloc(), initWithCGImage: image.cast::<CGImage>()];
        let png = rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new()).unwrap();
        std::fs::write(path, png.to_vec()).unwrap();
    }
    std::process::exit(0);
}

/// Only the type's name, for the call above.
#[cfg(debug_assertions)]
#[repr(C)]
struct CGImage([u8; 0]);

#[cfg(debug_assertions)]
unsafe impl objc2::RefEncode for CGImage {
    const ENCODING_REF: objc2::Encoding = objc2::Encoding::Pointer(&objc2::Encoding::Struct("CGImage", &[]));
}
