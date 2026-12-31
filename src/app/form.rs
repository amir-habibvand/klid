//! A dialog with fields.
use super::ui;
use objc2::{MainThreadMarker, MainThreadOnly, rc::Retained};
use objc2_app_kit::*;
use objc2_foundation::*;

pub enum Field<'a> {
    Line(&'a str, &'a str),
    Text(&'a str, &'a str),
    Secret(&'a str, &'a str),
    Check(&'a str, bool),
}

/// Shows a dialog and returns the value of each field, or `None` if it was cancelled.
pub fn form(mtm: MainThreadMarker, title: &str, detail: &str, button: &str, fields: &[Field]) -> Option<Vec<String>> {
    const WIDTH: f64 = 380.0;
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(title));
    alert.setInformativeText(&NSString::from_str(detail));
    alert.addButtonWithTitle(&NSString::from_str(button));
    alert.addButtonWithTitle(ns_string!("Cancel"));
    let height = |f: &Field| match f {
        Field::Line(..) | Field::Secret(..) => 50.0,
        Field::Text(..) => 108.0,
        Field::Check(..) => 28.0,
    };
    let mut y: f64 = fields.iter().map(height).sum();
    let view = NSView::initWithFrame(NSView::alloc(mtm), ui::rect(0.0, 0.0, WIDTH, y));
    let mut read: Vec<Box<dyn Fn() -> String>> = vec![];
    let mut first: Option<Retained<NSView>> = None;
    for f in fields {
        let top = y;
        y -= height(f);
        if let Field::Line(name, _) | Field::Text(name, _) | Field::Secret(name, _) = f {
            let l = ui::label(mtm, ui::rect(0.0, top - 18.0, WIDTH, 16.0), 11.0, name);
            view.addSubview(&l);
        }
        let input: Retained<NSView> = match f {
            Field::Line(name, v) => {
                let t = NSTextField::initWithFrame(NSTextField::alloc(mtm), ui::rect(0.0, y + 6.0, WIDTH, 24.0));
                t.setStringValue(&NSString::from_str(v));
                t.setAccessibilityLabel(Some(&NSString::from_str(name)));
                let r = t.clone();
                read.push(Box::new(move || r.stringValue().to_string()));
                t.into_super().into_super()
            }
            Field::Secret(name, v) => {
                let t = NSSecureTextField::initWithFrame(NSSecureTextField::alloc(mtm), ui::rect(0.0, y + 6.0, WIDTH, 24.0));
                t.setStringValue(&NSString::from_str(v));
                t.setAccessibilityLabel(Some(&NSString::from_str(name)));
                let r = t.clone();
                read.push(Box::new(move || r.stringValue().to_string()));
                t.into_super().into_super().into_super()
            }
            Field::Text(name, v) => {
                let scroll = NSTextView::scrollableTextView(mtm);
                scroll.setFrame(ui::rect(0.0, y + 6.0, WIDTH, 82.0));
                scroll.setBorderType(NSBorderType::BezelBorder);
                let t = scroll.documentView().and_then(|d| d.downcast::<NSTextView>().ok()).expect("a text view");
                t.setRichText(false);
                // Typed text must stay as it is, for code and commands.
                t.setAutomaticQuoteSubstitutionEnabled(false);
                t.setAutomaticDashSubstitutionEnabled(false);
                t.setAutomaticTextReplacementEnabled(false);
                t.setFont(Some(&NSFont::systemFontOfSize(13.0)));
                t.setString(&NSString::from_str(v));
                t.setAccessibilityLabel(Some(&NSString::from_str(name)));
                read.push(Box::new(move || t.string().to_string()));
                scroll.into_super()
            }
            Field::Check(name, on) => {
                let b = unsafe { NSButton::checkboxWithTitle_target_action(&NSString::from_str(name), None, None, mtm) };
                b.setFrame(ui::rect(0.0, y + 4.0, WIDTH, 20.0));
                b.setState(if *on { NSControlStateValueOn } else { NSControlStateValueOff });
                let r = b.clone();
                read.push(Box::new(move || (r.state() == NSControlStateValueOn).to_string()));
                b.into_super().into_super()
            }
        };
        view.addSubview(&input);
        first.get_or_insert(input);
    }
    if let Some(f) = &first {
        alert.setAccessoryView(Some(&view));
        alert.window().setInitialFirstResponder(Some(f));
    }
    // For checking the layout during development.
    #[cfg(debug_assertions)]
    if let Ok(path) = std::env::var("KLID_DIALOG") {
        let window = alert.window();
        let shot = block2::RcBlock::new(move |_: std::ptr::NonNull<NSTimer>| {
            // Alerts cannot be captured like other windows.
            let view = window.contentView().unwrap();
            let rep = view.bitmapImageRepForCachingDisplayInRect(view.bounds()).unwrap();
            view.cacheDisplayInRect_toBitmapImageRep(view.bounds(), &rep);
            let png = unsafe { rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new()) }.unwrap();
            std::fs::write(&path, png.to_vec()).unwrap();
            std::process::exit(0);
        });
        let timer = unsafe { NSTimer::timerWithTimeInterval_repeats_block(1.0, false, &shot) };
        unsafe { NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes) };
    }
    let ok = alert.runModal() == NSAlertFirstButtonReturn;
    ok.then(|| read.iter().map(|r| r()).collect())
}
