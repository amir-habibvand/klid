//! The menu bar app: holds the unlocked vault, and shows the search window.
mod ui;

use crate::{
    agent::{self, Agent, Approval, Event},
    clipboard, config::{self, Config}, login,
    vault::{Field, Info, Reply, Request},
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
use ui::Ui;
use zeroize::Zeroizing;

const KEYS: &str = "↩ copy password   ⌘U user name   ⌘T one-time code   ⌘O open site   ⌘L lock";
const LOCKED: &str = "Locked. Type the master password and press ↩.";
const POLL: f64 = 0.3;
/// Seconds until a question that nobody answers counts as denied.
const PATIENCE: u64 = 60;

pub struct State {
    agent: Arc<Agent>,
    config: Config,
    rows: RefCell<Vec<Info>>,
    ui: OnceCell<Ui>,
    status_item: OnceCell<Retained<NSStatusItem>>,
    hotkeys: OnceCell<GlobalHotKeyManager>,
    events: Receiver<Event>,
    approvals: RefCell<VecDeque<Box<Approval>>>,
    /// When the open question expires. `None` means that none is open.
    asking: Cell<Option<Instant>>,
    _lock: File,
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
    let config = Config::load()?;
    let agent = Arc::new(Agent::new(&config)?);
    let (sender, events) = channel();
    agent::listen(agent.clone(), sender)?;
    let state = State {
        agent,
        config,
        rows: RefCell::default(),
        ui: OnceCell::new(),
        status_item: OnceCell::new(),
        hotkeys: OnceCell::new(),
        events,
        approvals: RefCell::default(),
        asking: Cell::new(None),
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
        self.icon("key.horizontal", "Klid");
        if let Err(e) = self.register_hotkey() {
            self.report(&format!("The hotkey does not work: {e:#}"));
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

    fn register_hotkey(&self) -> Result<()> {
        let s = self.ivars();
        let name = &s.config.hotkey;
        let key: HotKey = name.parse().with_context(|| format!("{name:?} is not a hotkey"))?;
        let manager = GlobalHotKeyManager::new()?;
        manager.register(key).with_context(|| format!("another app may be using {name}"))?;
        let _ = s.hotkeys.set(manager);
        // Carbon calls this on the main thread, where APP lives.
        GlobalHotKeyEvent::set_event_handler(Some(|e: GlobalHotKeyEvent| {
            if e.state() == HotKeyState::Pressed {
                with_app(|a| if a.ui().panel.isVisible() { a.hide() } else { a.show() });
            }
        }));
        Ok(())
    }

    fn tick(&self) {
        let s = self.ivars();
        while let Ok(e) = s.events.try_recv() {
            match e {
                Event::Show => self.show(),
                Event::Quit => self.quit(),
                Event::Approve(a) => s.approvals.borrow_mut().push_back(a),
            }
        }
        s.agent.lock_if_idle(s.config.lock_after);
        #[cfg(debug_assertions)]
        if std::env::var("KLID_APPROVE").is_ok_and(|v| v == "space") {
            self.press_space();
        }
        match s.asking.get() {
            // This also runs while a question is open.
            Some(end) if Instant::now() > end || s.agent.locked() => self.stop_asking(),
            None if !s.approvals.borrow().is_empty() => {
                s.asking.set(Some(Instant::now() + patience()));
                // Not from here, because the timer has to go on while the question is open.
                self.later(sel!(askNext:), 0.0);
            }
            _ => {}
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
        s.asking.set(None);
    }

    fn allows(&self, a: &Approval) -> bool {
        #[cfg(debug_assertions)]
        match std::env::var("KLID_APPROVE").as_deref() {
            Ok("allow") => return true,
            Ok("deny") => return false,
            _ => {}
        }
        let alert = ui::question(self.mtm(), a);
        // Without this, the keys would go to another app.
        #[allow(deprecated)]
        NSApplication::sharedApplication(self.mtm()).activateIgnoringOtherApps(true);
        self.ivars().asking.set(Some(Instant::now() + patience()));
        alert.runModal() == NSAlertSecondButtonReturn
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

    /// Closes the open question, which counts as denied.
    fn stop_asking(&self) {
        let app = NSApplication::sharedApplication(self.mtm());
        if app.modalWindow().is_none() {
            return;
        }
        app.stopModalWithCode(NSModalResponseCancel);
        // The question notices only when an event arrives.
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
            self.status(if s.agent.exists() { LOCKED } else { "There is no vault yet. Run `klid init` in Terminal." });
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
                    self.status(if e.is_empty() { "Nothing found. Add entries with `klid add` in Terminal." } else { KEYS });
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
            36 | 76 if !self.ui().password.isHidden() => self.unlock(),
            36 | 76 => self.copy(self.selected(), Field::Password),
            125 => self.move_by(1),
            126 => self.move_by(-1),
            121 => self.move_by(8),
            116 => self.move_by(-8),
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
                    "l" => self.lock(),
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
            clipboard::copy(&Zeroizing::new(text), s.config.clear_after)
        };
        match done() {
            Ok(()) => {
                self.hide();
                self.icon("checkmark", "Copied");
                self.later(sel!(resetIcon:), 1.2);
            }
            Err(e) => self.status(&format!("{e:#}")),
        }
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
        add("Lock", sel!(lockNow:)).setEnabled(!self.ivars().agent.locked());
        menu.addItem(&NSMenuItem::separatorItem(self.mtm()));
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

    /// Draws the window into a PNG for development, without showing it.
    /// KLID_KEYS holds keys as `code+letter`, for example `125,0u` for Down and then Command-U.
    #[cfg(debug_assertions)]
    fn snapshot(&self, path: &str) {
        let ui = self.ui();
        self.reset();
        if let Ok(p) = std::env::var("KLID_TYPE_PASSWORD") {
            ui.password.setStringValue(&NSString::from_str(&p));
            self.finish_unlock();
        }
        if let Ok(q) = std::env::var("KLID_QUERY") {
            ui.search.setStringValue(&NSString::from_str(&q));
            self.search();
        }
        for k in std::env::var("KLID_KEYS").unwrap_or_default().split(',').filter(|k| !k.is_empty()) {
            let digits = k.trim_end_matches(|c: char| c.is_alphabetic());
            let letter = NSString::from_str(&k[digits.len()..]);
            let flags = if letter.is_empty() { NSEventModifierFlags::empty() } else { NSEventModifierFlags::Command };
            let e = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
                NSEventType::KeyDown, NSPoint::ZERO, flags, 0.0, 0, None, &letter, &letter, false, digits.parse().unwrap(),
            ).unwrap();
            eprintln!("key {k}: handled {}", self.key_down(&e));
        }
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
