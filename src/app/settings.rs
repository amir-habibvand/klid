//! The settings window. Every control changes the running app and the settings file right away.
use super::{ui, with_app};
use crate::{config, login, skill};
use anyhow::{Context, Result};
use block2::RcBlock;
use objc2::{
    AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::Retained,
    runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject},
    sel,
};
use objc2_app_kit::*;
use objc2_foundation::*;
use std::{
    cell::{OnceCell, RefCell},
    ptr::NonNull,
};

const W: f64 = 600.0;
const H: f64 = 330.0;

pub struct Ivars {
    window: OnceCell<Retained<NSWindow>>,
    tabs: OnceCell<Retained<NSTabView>>,
    status: OnceCell<Retained<NSTextField>>,
    controls: RefCell<Vec<(String, Retained<NSControl>)>>,
    /// The event monitor that waits for the new hotkey.
    recording: RefCell<Option<Retained<AnyObject>>>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and Settings does not implement Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "KlidSettings"]
    #[ivars = Ivars]
    pub struct Settings;

    unsafe impl NSObjectProtocol for Settings {}

    unsafe impl NSWindowDelegate for Settings {
        #[unsafe(method(windowShouldClose:))]
        fn should_close(&self, w: &NSWindow) -> bool {
            // Ends editing, which saves the field that is being typed in.
            w.makeFirstResponder(None);
            self.stop_recording();
            true
        }
    }

    impl Settings {
        #[unsafe(method(changed:))]
        fn changed_(&self, sender: &NSControl) {
            let Some(key) = sender.identifier() else { return };
            let done = self.change(&key.to_string(), sender);
            self.finish(done);
        }

        #[unsafe(method(pressed:))]
        fn pressed_(&self, sender: &NSControl) {
            let Some(command) = sender.identifier() else { return };
            let done = self.press(&command.to_string());
            self.finish(done);
        }
    }
);

fn set(key: &str, text: &str) -> Result<()> {
    with_app(|a| a.change_setting(key, text)).context("the app is not ready")?
}

impl Settings {
    pub fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Ivars {
            window: OnceCell::new(),
            tabs: OnceCell::new(),
            status: OnceCell::new(),
            controls: RefCell::default(),
            recording: RefCell::default(),
        });
        unsafe { msg_send![super(this), init] }
    }

    pub fn window(&self) -> &NSWindow {
        self.ivars().window.get_or_init(|| self.build())
    }

    pub fn show(&self) {
        let w = self.window();
        if !w.isVisible() {
            w.center();
            self.note("");
        }
        #[allow(deprecated)]
        NSApplication::sharedApplication(self.mtm()).activateIgnoringOtherApps(true);
        w.makeKeyAndOrderFront(None);
        self.refresh();
    }

    #[cfg(debug_assertions)]
    pub fn select_tab(&self, n: isize) {
        self.window();
        self.ivars().tabs.get().unwrap().selectTabViewItemAtIndex(n);
        self.refresh();
    }

    /// Uses controls like a person would: `approve` clicks and `clear_after=5` types.
    /// `hotkey=8` presses the recorder and then Control with key code 8.
    #[cfg(debug_assertions)]
    pub fn simulate(&self, steps: &str) {
        for step in steps.split_whitespace() {
            let (key, value) = step.split_once('=').unwrap_or((step, ""));
            let control = self.ivars().controls.borrow().iter().find(|c| c.0 == key).expect("a control").1.clone();
            if let Some(b) = control.downcast_ref::<NSButton>() {
                unsafe { b.performClick(None) };
                if let Ok(code) = value.parse() {
                    let e = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
                        NSEventType::KeyDown, NSPoint::ZERO, NSEventModifierFlags::Control, 0.0, 0, None, ns_string!(""), ns_string!(""), false, code,
                    );
                    self.recorded(&e.unwrap());
                }
            } else {
                control.setStringValue(&NSString::from_str(value));
                unsafe { control.sendAction_to(control.action(), control.target().as_deref()) };
            }
            eprintln!("{step}: {}", self.ivars().status.get().unwrap().stringValue());
        }
    }

    fn note(&self, text: &str) {
        if let Some(s) = self.ivars().status.get() {
            s.setStringValue(&NSString::from_str(text));
            s.setToolTip(Some(&NSString::from_str(text)));
        }
    }

    fn finish(&self, done: Result<&str>) {
        match done {
            Ok(m) => self.note(m),
            Err(e) => self.note(&format!("Not changed: {e:#}")),
        }
        self.refresh();
    }

    /// Shows the current values, except in a field that is being edited.
    pub fn refresh(&self) {
        let Some(config) = with_app(|a| a.ivars().config.borrow().clone()) else { return };
        for (key, c) in self.ivars().controls.borrow().iter() {
            let state = |on: bool| {
                if let Some(b) = c.downcast_ref::<NSButton>() {
                    b.setState(if on { NSControlStateValueOn } else { NSControlStateValueOff });
                }
            };
            let text = |t: &str| {
                if c.currentEditor().is_none() {
                    c.setStringValue(&NSString::from_str(t));
                    c.setToolTip(Some(&NSString::from_str(t)));
                }
            };
            match key.as_str() {
                "login" => state(login::enabled()),
                "approve" => state(config.approve),
                "clear_after" => text(&config.clear_after.to_string()),
                "lock_after" => text(&config.lock_after.to_string()),
                "vault" => text(&config.vault_path().map(|p| p.display().to_string()).unwrap_or_default()),
                "skill" => text(if skill::installed() { "The skill is installed." } else { "The skill is not installed." }),
                "hotkey" => {
                    let title = if self.ivars().recording.borrow().is_some() { "Press keys, or Esc".into() } else { pretty(&config.hotkey) };
                    if let Some(b) = c.downcast_ref::<NSButton>() {
                        b.setTitle(&NSString::from_str(&title));
                    }
                }
                _ => {}
            }
        }
    }

    fn change(&self, key: &str, sender: &NSControl) -> Result<&'static str> {
        let on = sender.downcast_ref::<NSButton>().map(|b| b.state() == NSControlStateValueOn);
        let value = on.map_or_else(|| sender.stringValue().to_string().trim().to_owned(), |on| on.to_string());
        let current = with_app(|a| a.ivars().config.borrow().clone()).context("the app is not ready")?;
        match key {
            "login" => login::set(on == Some(true))?,
            // Leaving a field also ends up here, without a change.
            "clear_after" if value == current.clear_after.to_string() => return Ok(""),
            "lock_after" if value == current.lock_after.to_string() => return Ok(""),
            _ => set(key, &value)?,
        }
        Ok("Saved.")
    }

    fn press(&self, command: &str) -> Result<&'static str> {
        match command {
            "record" => {
                self.record();
                Ok("")
            }
            "choose" => {
                let p = NSOpenPanel::openPanel(self.mtm());
                p.setMessage(Some(ns_string!("Choose a KeePass file (.kdbx).")));
                if p.runModal() != NSModalResponseOK {
                    return Ok("");
                }
                let path = p.URLs().firstObject().and_then(|u| u.path()).context("that is not a file")?.to_string();
                set("vault", &path)?;
                Ok("Saved. Unlock it with its own master password.")
            }
            "default" => {
                set("vault", "")?;
                Ok("Klid uses the vault in its own folder.")
            }
            "file" => {
                let path = config::file()?;
                if !std::process::Command::new("/usr/bin/open").arg("-t").arg(path).status()?.success() {
                    anyhow::bail!("macOS could not open it");
                }
                Ok("Restart Klid after changing the file.")
            }
            "master" => {
                let changed = with_app(|a| a.change_master()).unwrap_or(false);
                Ok(if changed { "The master password is changed." } else { "" })
            }
            "reset" => {
                let detail = "The hotkey, the times and the approvals go back to the defaults. The vault stays where it is. Your current file is saved as config.toml.old.";
                let sure = with_app(|a| a.ask(["Restore the default settings?", detail, "Restore"], false, vec![], |_| vec![], |_| a.reset_settings()));
                Ok(if sure == Some(true) { "The default settings are back." } else { "" })
            }
            "install" => skill::install(None, false).map(|_| "Installed. It is updated together with Klid."),
            "remove" => skill::remove(None).map(|_| "Removed."),
            _ => Ok(""),
        }
    }

    // ---- hotkey ----

    fn record(&self) {
        self.stop_recording();
        // The current hotkey would otherwise catch the key press.
        with_app(|a| a.release_hotkey());
        let handler = RcBlock::new(|e: NonNull<NSEvent>| {
            with_app(|a| a.settings().recorded(unsafe { e.as_ref() }));
            std::ptr::null_mut()
        });
        let monitor = unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(NSEventMask::KeyDown, &handler) };
        self.ivars().recording.replace(monitor);
    }

    fn stop_recording(&self) {
        if let Some(monitor) = self.ivars().recording.take() {
            unsafe { NSEvent::removeMonitor(&monitor) };
            with_app(|a| a.register_hotkey().unwrap_or_else(|e| a.report(&format!("{e:#}"))));
        }
    }

    fn recorded(&self, e: &NSEvent) {
        const ESC: u16 = 53;
        let flags = e.modifierFlags();
        let mut keys: Vec<&str> = vec![];
        for (flag, name) in [
            (NSEventModifierFlags::Control, "ctrl"),
            (NSEventModifierFlags::Option, "alt"),
            (NSEventModifierFlags::Shift, "shift"),
            (NSEventModifierFlags::Command, "cmd"),
        ] {
            if flags.contains(flag) {
                keys.push(name);
            }
        }
        if e.keyCode() == ESC && keys.is_empty() {
            self.stop_recording();
            return self.finish(Ok(""));
        }
        let Some(name) = key_name(e.keyCode()) else { return self.note("This key cannot be used.") };
        // Without one of these, the hotkey would block normal typing.
        let safe = keys.iter().any(|k| *k != "shift") || (name.len() > 1 && name.starts_with('f'));
        if !safe {
            return self.note("Add ⌃, ⌥ or ⌘ to the key.");
        }
        keys.push(name);
        let hotkey = keys.join("+");
        self.stop_recording();
        self.finish(set("hotkey", &hotkey).map(|_| "Saved."));
    }

    // ---- layout ----

    fn build(&self) -> Retained<NSWindow> {
        let mtm = self.mtm();
        let style = NSWindowStyleMask::Titled | NSWindowStyleMask::Closable | NSWindowStyleMask::Miniaturizable;
        let w = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(NSWindow::alloc(mtm), ui::rect(0.0, 0.0, W, H), style, NSBackingStoreType::Buffered, false)
        };
        unsafe { w.setReleasedWhenClosed(false) };
        w.setTitle(ns_string!("Klid Settings"));
        w.setDelegate(Some(ProtocolObject::from_ref(self)));
        let content = w.contentView().expect("a content view");
        let tabs = NSTabView::initWithFrame(NSTabView::alloc(mtm), ui::rect(12.0, 34.0, W - 24.0, H - 42.0));
        content.addSubview(&tabs);
        let status = ui::label(mtm, ui::rect(18.0, 10.0, W - 36.0, 18.0), 12.0, "");
        content.addSubview(&status);
        let _ = self.ivars().status.set(status);

        let size = tabs.contentRect().size;
        let page = |title: &str, fill: &dyn Fn(&mut Page)| {
            let view = NSView::initWithFrame(NSView::alloc(mtm), NSRect::new(NSPoint::ZERO, size));
            let mut p = Page { s: self, view, w: size.width - 32.0, y: size.height - 14.0 };
            fill(&mut p);
            let item = unsafe { NSTabViewItem::initWithIdentifier(NSTabViewItem::alloc(), None) };
            item.setLabel(&NSString::from_str(title));
            item.setView(Some(&p.view));
            tabs.addTabViewItem(&item);
        };
        page("General", &|p| {
            p.hotkey("hotkey", "Open the search window:");
            p.check("login", "Launch at login");
            p.gap();
            p.text("These settings are also in a text file. After changing that file, restart Klid.", 1);
            p.buttons(&[("file", "Open Settings File"), ("reset", "Restore Defaults…")]);
            p.gap();
            p.text(
                &format!(
                    "Klid {}. Free software under the GNU General Public License, version 3. It comes with absolutely no warranty. You may share and change it under that license.",
                    env!("CARGO_PKG_VERSION")
                ),
                2,
            );
        });
        page("Vault", &|p| {
            p.text("The vault is a KeePass file. Choosing another one locks this one.", 1);
            p.state("vault");
            p.buttons(&[("choose", "Choose…"), ("default", "Use Default"), ("master", "Change Master Password…")]);
            p.gap();
            p.field("lock_after", "Lock after", 60.0, "minutes without use (0 keeps it open)");
            p.text("It also locks when the screen locks and when the Mac sleeps.", 1);
            p.gap();
            p.field("clear_after", "Clear copied passwords after", 60.0, "seconds (0 keeps them)");
        });
        page("Programs & AI", &|p| {
            p.check("approve", "Ask me before a program reads a password, or changes or deletes an entry");
            p.text("Without this, any program that runs as you can read every password while the vault is unlocked. AI agents such as Claude Code are programs too, and so is the klid command.", 2);
            p.gap();
            p.text("A skill teaches Claude Code, Codex, Cursor and other AI agents to use passwords without seeing them.", 2);
            p.state("skill");
            p.buttons(&[("install", "Install Skill"), ("remove", "Remove Skill")]);
        });
        let _ = self.ivars().tabs.set(tabs);
        w
    }
}

struct Page<'a> {
    s: &'a Settings,
    view: Retained<NSView>,
    w: f64,
    /// Where the next control starts, counted from the bottom as AppKit does.
    y: f64,
}

const LEFT: f64 = 16.0;
const LABEL: f64 = 200.0;

impl Page<'_> {
    fn place(&mut self, height: f64) -> f64 {
        self.y -= height;
        self.y
    }

    fn gap(&mut self) {
        self.y -= 10.0;
    }

    fn add(&self, key: &str, c: Retained<NSControl>) {
        c.setIdentifier(Some(&NSString::from_str(key)));
        self.view.addSubview(&c);
        self.s.ivars().controls.borrow_mut().push((key.into(), c));
    }

    fn label(&self, text: &str, y: f64) {
        let l = NSTextField::labelWithString(&NSString::from_str(text), self.s.mtm());
        l.setFrame(ui::rect(LEFT, y, LABEL, 18.0));
        l.setAlignment(NSTextAlignment::Right);
        self.view.addSubview(&l);
    }

    fn text(&mut self, text: &str, lines: usize) {
        let h = lines as f64 * 15.0 + 2.0;
        let y = self.place(h + 6.0);
        let l = NSTextField::wrappingLabelWithString(&NSString::from_str(text), self.s.mtm());
        l.setFrame(ui::rect(LEFT, y + 4.0, self.w, h));
        l.setFont(Some(&NSFont::systemFontOfSize(11.5)));
        l.setTextColor(Some(&NSColor::secondaryLabelColor()));
        self.view.addSubview(&l);
    }

    /// A line of text that changes.
    fn state(&mut self, key: &str) {
        let y = self.place(26.0);
        let l = ui::label(self.s.mtm(), ui::rect(LEFT, y + 4.0, self.w, 18.0), 12.5, "");
        self.add(key, l.into_super());
    }

    fn check(&mut self, key: &str, title: &str) {
        let y = self.place(26.0);
        let b = unsafe { NSButton::checkboxWithTitle_target_action(&NSString::from_str(title), Some(self.s), Some(sel!(changed:)), self.s.mtm()) };
        b.setFrame(ui::rect(LEFT, y + 3.0, self.w, 20.0));
        self.add(key, b.into_super());
    }

    fn named(&self, c: &NSControl, label: &str) {
        c.setAccessibilityLabel(Some(&NSString::from_str(label.trim_end_matches(':'))));
        unsafe {
            c.setTarget(Some(self.s));
            c.setAction(Some(sel!(changed:)));
        }
    }

    fn field(&mut self, key: &str, label: &str, width: f64, unit: &str) {
        let y = self.place(30.0);
        self.label(label, y + 5.0);
        let f = NSTextField::initWithFrame(NSTextField::alloc(self.s.mtm()), ui::rect(LEFT + LABEL + 8.0, y + 3.0, width, 22.0));
        self.named(&f, label);
        if let Some(c) = f.cell() {
            c.setSendsActionOnEndEditing(true);
        }
        if !unit.is_empty() {
            let u = NSTextField::labelWithString(&NSString::from_str(unit), self.s.mtm());
            let x = LEFT + LABEL + 16.0 + width;
            u.setFrame(ui::rect(x, y + 5.0, self.w - x + LEFT, 18.0));
            self.view.addSubview(&u);
        }
        self.add(key, f.into_super());
    }

    fn button(&self, command: &str, title: &str, x: f64, y: f64, width: Option<f64>) -> Retained<NSButton> {
        let b = unsafe { NSButton::buttonWithTitle_target_action(&NSString::from_str(title), Some(self.s), Some(sel!(pressed:)), self.s.mtm()) };
        b.sizeToFit();
        b.setFrame(ui::rect(x, y, width.unwrap_or(b.frame().size.width), 28.0));
        b.setIdentifier(Some(&NSString::from_str(command)));
        self.view.addSubview(&b);
        b
    }

    fn buttons(&mut self, all: &[(&str, &str)]) {
        let y = self.place(36.0);
        let mut x = LEFT - 4.0;
        for (command, title) in all {
            x += self.button(command, title, x, y + 4.0, None).frame().size.width + 6.0;
        }
    }

    fn hotkey(&mut self, key: &str, label: &str) {
        let y = self.place(34.0);
        self.label(label, y + 7.0);
        let b = self.button("record", "", LEFT + LABEL + 4.0, y + 2.0, Some(170.0));
        b.setAccessibilityLabel(Some(&NSString::from_str(label.trim_end_matches(':'))));
        self.s.ivars().controls.borrow_mut().push((key.into(), b.into_super()));
    }
}

/// The physical key's name, as the hotkey settings spell it.
fn key_name(code: u16) -> Option<&'static str> {
    const ROW: [&str; 51] = [
        "a", "s", "d", "f", "h", "g", "z", "x", "c", "v", "", "b", "q", "w", "e", "r", "y", "t", "1", "2", "3", "4", "6", "5", "=", "9", "7",
        "-", "8", "0", "]", "o", "u", "[", "i", "p", "enter", "l", "j", "'", "k", ";", "\\", ",", "/", "n", "m", ".", "tab", "space", "`",
    ];
    let name = match code {
        0..=50 => ROW[code as usize],
        122 => "f1",
        120 => "f2",
        99 => "f3",
        118 => "f4",
        96 => "f5",
        97 => "f6",
        98 => "f7",
        100 => "f8",
        101 => "f9",
        109 => "f10",
        103 => "f11",
        111 => "f12",
        123 => "left",
        124 => "right",
        125 => "down",
        126 => "up",
        _ => "",
    };
    Some(name).filter(|n| !n.is_empty())
}

/// `ctrl+shift+v` as `⌃⇧V`.
fn pretty(hotkey: &str) -> String {
    let part = |p: &str| match p.trim().to_lowercase().as_str() {
        "ctrl" | "control" => "⌃".into(),
        "alt" | "option" => "⌥".into(),
        "shift" => "⇧".into(),
        "cmd" | "command" | "super" => "⌘".into(),
        "enter" => "↩".into(),
        "tab" => "⇥".into(),
        "space" => "Space".into(),
        "left" => "←".into(),
        "right" => "→".into(),
        "up" => "↑".into(),
        "down" => "↓".into(),
        k => k.to_uppercase(),
    };
    hotkey.split('+').map(|p| p.trim().strip_prefix("Key").unwrap_or(p)).map(part).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use global_hotkey::hotkey::HotKey;

    #[test]
    fn recorded_keys_are_valid_hotkeys() {
        let names: Vec<_> = (0..128).filter_map(key_name).collect();
        assert_eq!(names.len(), 66);
        for n in names {
            assert!(format!("ctrl+{n}").parse::<HotKey>().is_ok(), "{n}");
        }
        assert_eq!(pretty("ctrl+shift+KeyK"), "⌃⇧K");
    }
}
