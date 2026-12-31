//! Copies secrets, and clears them again.
use anyhow::{Context, Result, bail};
use objc2::{rc::Retained, runtime::ProtocolObject};
use objc2_app_kit::*;
use objc2_foundation::*;
use std::{
    os::unix::process::CommandExt,
    process::{Command, Stdio},
    time::Duration,
};

fn board() -> Retained<NSPasteboard> {
    // Tests use a pasteboard of their own instead of the user's clipboard.
    #[cfg(debug_assertions)]
    if let Ok(name) = std::env::var("KLID_PASTEBOARD") {
        return NSPasteboard::pasteboardWithName(&NSString::from_str(&name));
    }
    NSPasteboard::generalPasteboard()
}

/// Copies a secret and arranges for it to be cleared after some seconds.
/// `stays` says whether this process goes on running, and could clear it by itself.
pub fn copy(text: &str, clear_after: u64, stays: bool) -> Result<()> {
    let item = NSPasteboardItem::new();
    let mut ok = item.setString_forType(&NSString::from_str(text), unsafe { NSPasteboardTypeString });
    // Tells clipboard managers, such as Pst, not to record it (nspasteboard.org).
    // All types go on the clipboard in one step, so that nobody sees the text without them.
    for t in ["org.nspasteboard.ConcealedType", "org.nspasteboard.TransientType"] {
        ok &= item.setData_forType(&NSData::new(), &NSString::from_str(t));
    }
    let pb = board();
    // Keeps it off the user's other devices, which Universal Clipboard would send it to.
    pb.prepareForNewContentsWithOptions(NSPasteboardContentsOptions::CurrentHostOnly);
    if !ok || !pb.writeObjects(&NSArray::from_retained_slice(&[ProtocolObject::from_retained(item)])) {
        pb.clearContents();
        bail!("the clipboard did not accept the text");
    }
    if clear_after > 0 {
        let change = pb.changeCount();
        match start_clearing(change, clear_after) {
            Ok(()) => {}
            // An upgrade can delete the program while the app is running.
            Err(_) if stays => drop(std::thread::spawn(move || clear_later(change, clear_after))),
            Err(e) => {
                pb.clearContents();
                return Err(e).context("nothing was copied, because it could not be cleared later");
            }
        }
    }
    Ok(())
}

/// Clears the clipboard from a separate process, because the command line ends right away,
/// and the app may quit before. It gets no secret.
fn start_clearing(change: isize, seconds: u64) -> Result<()> {
    let mut child = Command::new(std::env::current_exe()?)
        .args(["clear-clipboard", &change.to_string(), &seconds.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()?;
    std::thread::spawn(move || child.wait());
    Ok(())
}

/// Clears the clipboard later, unless something else was copied in the meantime.
pub fn clear_later(change: isize, seconds: u64) {
    std::thread::sleep(Duration::from_secs(seconds));
    let pb = board();
    if pb.changeCount() == change {
        pb.clearContents();
    }
}
