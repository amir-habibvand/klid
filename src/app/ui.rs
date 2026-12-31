//! Builds the search window. Behavior lives in mod.rs.
use super::Delegate;
use crate::{agent::Approval, vault::Info};
use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send, rc::Retained, runtime::ProtocolObject, sel};
use objc2_app_kit::*;
use objc2_foundation::*;

pub const W: f64 = 620.0;
pub const H: f64 = 400.0;
const TOP: f64 = 56.0;
const BOTTOM: f64 = 28.0;
const ROW: f64 = 40.0;
const CELL: f64 = W - 34.0;

define_class!(
    // SAFETY: NSPanel may be subclassed, and this class does not implement Drop.
    #[unsafe(super(NSPanel))]
    #[thread_kind = MainThreadOnly]
    #[name = "KlidPanel"]
    pub struct Panel;

    impl Panel {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key(&self) -> bool {
            true
        }

        #[unsafe(method(performKeyEquivalent:))]
        fn key_equivalent(&self, event: &NSEvent) -> bool {
            let command = event.modifierFlags().contains(NSEventModifierFlags::Command);
            command && super::with_app(|a| a.key_down(event)).unwrap_or(false) || unsafe { msg_send![super(self), performKeyEquivalent: event] }
        }

        #[unsafe(method(sendEvent:))]
        fn send_event(&self, event: &NSEvent) {
            if event.r#type() == NSEventType::KeyDown && super::with_app(|a| a.key_down(event)).unwrap_or(false) {
                return;
            }
            unsafe { msg_send![super(self), sendEvent: event] }
        }
    }
);

pub struct Ui {
    pub panel: Retained<Panel>,
    pub search: Retained<NSTextField>,
    pub password: Retained<NSSecureTextField>,
    pub table: Retained<NSTableView>,
    pub status: Retained<NSTextField>,
}

fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
}

fn label(mtm: MainThreadMarker, frame: NSRect, size: f64, text: &str) -> Retained<NSTextField> {
    let l = NSTextField::labelWithString(&NSString::from_str(text), mtm);
    l.setFrame(frame);
    l.setFont(Some(&NSFont::systemFontOfSize(size)));
    l.setTextColor(Some(&NSColor::secondaryLabelColor()));
    l.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    l
}

pub fn symbol(name: &str, description: &str) -> Option<Retained<NSImage>> {
    NSImage::imageWithSystemSymbolName_accessibilityDescription(&NSString::from_str(name), Some(&NSString::from_str(description)))
}

fn style(field: &NSTextField, hint: &NSString) {
    field.setBordered(false);
    field.setDrawsBackground(false);
    field.setFocusRingType(NSFocusRingType::None);
    field.setFont(Some(&NSFont::systemFontOfSize(21.0)));
    field.setPlaceholderString(Some(hint));
    field.setAccessibilityLabel(Some(hint));
}

pub fn build(mtm: MainThreadMarker, app: &Delegate) -> Ui {
    let mask = NSWindowStyleMask::Titled | NSWindowStyleMask::FullSizeContentView | NSWindowStyleMask::NonactivatingPanel;
    let panel: Retained<Panel> = unsafe {
        msg_send![Panel::alloc(mtm), initWithContentRect: rect(0.0, 0.0, W, H), styleMask: mask, backing: NSBackingStoreType::Buffered, defer: false]
    };
    unsafe { panel.setReleasedWhenClosed(false) };
    panel.setTitle(ns_string!("Klid"));
    panel.setTitleVisibility(NSWindowTitleVisibility::Hidden);
    panel.setTitlebarAppearsTransparent(true);
    panel.setMovableByWindowBackground(true);
    panel.setLevel(NSPopUpMenuWindowLevel);
    panel.setHidesOnDeactivate(false);
    // Leaves the window out of screenshots and screen sharing.
    panel.setSharingType(NSWindowSharingType::None);
    panel.setCollectionBehavior(
        NSWindowCollectionBehavior::MoveToActiveSpace | NSWindowCollectionBehavior::FullScreenAuxiliary | NSWindowCollectionBehavior::Transient,
    );
    panel.setDelegate(Some(ProtocolObject::from_ref(app)));

    let back = NSVisualEffectView::initWithFrame(NSVisualEffectView::alloc(mtm), rect(0.0, 0.0, W, H));
    back.setMaterial(NSVisualEffectMaterial::Popover);
    back.setState(NSVisualEffectState::Active);
    panel.setContentView(Some(&back));

    let field = rect(18.0, H - 44.0, W - 36.0, 30.0);
    let search = NSTextField::initWithFrame(NSTextField::alloc(mtm), field);
    style(&search, ns_string!("Search passwords"));
    unsafe { search.setDelegate(Some(ProtocolObject::from_ref(app))) };
    back.addSubview(&search);
    let password = NSSecureTextField::initWithFrame(NSSecureTextField::alloc(mtm), field);
    style(&password, ns_string!("Master password"));
    back.addSubview(&password);

    let area = rect(0.0, BOTTOM, W, H - TOP - BOTTOM);
    let table = NSTableView::initWithFrame(NSTableView::alloc(mtm), area);
    let column = NSTableColumn::initWithIdentifier(NSTableColumn::alloc(mtm), ns_string!("entry"));
    column.setWidth(CELL);
    table.addTableColumn(&column);
    table.setHeaderView(None);
    table.setRowHeight(ROW);
    table.setBackgroundColor(&NSColor::clearColor());
    table.setAccessibilityLabel(Some(ns_string!("Entries")));
    unsafe {
        table.setDataSource(Some(ProtocolObject::from_ref(app)));
        table.setDelegate(Some(ProtocolObject::from_ref(app)));
        table.setTarget(Some(app));
        table.setDoubleAction(Some(sel!(rowDoubleClicked:)));
    }
    let list = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), area);
    list.setDocumentView(Some(&table));
    list.setHasVerticalScroller(true);
    list.setDrawsBackground(false);
    back.addSubview(&list);

    let status = label(mtm, rect(16.0, 6.0, W - 32.0, 17.0), 11.0, "");
    back.addSubview(&status);
    for y in [H - TOP, BOTTOM] {
        let line = NSBox::initWithFrame(NSBox::alloc(mtm), rect(0.0, y, W, 1.0));
        line.setBoxType(NSBoxType::Separator);
        back.addSubview(&line);
    }
    Ui { panel, search, password, table, status }
}

/// Asks whether a program may do something. Return denies, so that typing in another app cannot allow it.
pub fn question(mtm: MainThreadMarker, a: &Approval) -> Retained<NSAlert> {
    let alert = NSAlert::new(mtm);
    let one_line = |s: &str| -> String { s.chars().map(|c| if c.is_control() { ' ' } else { c }).take(100).collect() };
    let user = if a.entry.username.is_empty() { String::new() } else { format!(" ({})", one_line(&a.entry.username)) };
    alert.setMessageText(&NSString::from_str(&format!("Allow a program to {} “{}”{user}?", a.action, one_line(&a.entry.title))));
    alert.setInformativeText(&NSString::from_str(&format!("{}\n\nReturn denies, ⌘Y allows.", a.from)));
    let deny = alert.addButtonWithTitle(ns_string!("Deny"));
    let allow = alert.addButtonWithTitle(ns_string!("Allow Once"));
    allow.setKeyEquivalent(ns_string!("y"));
    allow.setKeyEquivalentModifierMask(NSEventModifierFlags::Command);
    // Or else the space bar would press it.
    allow.setRefusesFirstResponder(true);
    alert.layout();
    alert.window().setInitialFirstResponder(Some(&deny));
    alert.window().setLevel(NSPopUpMenuWindowLevel);
    alert
}

/// A URL without the parts that say little.
fn site(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |u| u.1);
    let host = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    host.strip_prefix("www.").unwrap_or(host)
}

pub fn row(mtm: MainThreadMarker, i: &Info, index: usize) -> Retained<NSView> {
    let cell = NSTableCellView::initWithFrame(NSTableCellView::alloc(mtm), rect(0.0, 0.0, CELL, ROW));
    let icon = NSImageView::initWithFrame(NSImageView::alloc(mtm), rect(4.0, 11.0, 18.0, 18.0));
    let (name, text) = if i.otp { ("key.viewfinder", "Password with one-time code") } else { ("key", "Password") };
    icon.setImage(symbol(name, text).as_deref());
    let title = label(mtm, rect(30.0, 19.0, CELL - 90.0, 17.0), 13.0, &i.title);
    title.setTextColor(Some(&NSColor::labelColor()));
    let detail: Vec<&str> = [i.username.as_str(), site(&i.url), &i.group].into_iter().filter(|s| !s.is_empty()).collect();
    let detail = label(mtm, rect(30.0, 4.0, CELL - 90.0, 15.0), 11.0, &detail.join("  ·  "));
    let hint = label(mtm, rect(CELL - 46.0, 12.0, 42.0, 16.0), 11.0, &if index < 9 { format!("⌘{}", index + 1) } else { String::new() });
    hint.setAlignment(NSTextAlignment::Right);
    for v in [&*icon as &NSView, &title, &detail, &hint] {
        cell.addSubview(v);
    }
    unsafe {
        cell.setTextField(Some(&title));
        cell.setImageView(Some(&icon));
    }
    cell.into_super()
}

#[cfg(test)]
mod tests {
    #[test]
    fn sites() {
        assert_eq!(super::site("https://www.example.com/login?x"), "example.com");
        assert_eq!(super::site("example.com"), "example.com");
        assert_eq!(super::site(""), "");
    }
}
