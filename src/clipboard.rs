//! Copies secrets, and clears them again.
use anyhow::{Result, bail};
use objc2::rc::Retained;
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
pub fn copy(text: &str, clear_after: u64) -> Result<()> {
    let pb = board();
    // Keeps it off the user's other devices, which Universal Clipboard would send it to.
    pb.prepareForNewContentsWithOptions(NSPasteboardContentsOptions::CurrentHostOnly);
    let mut ok = pb.setString_forType(&NSString::from_str(text), unsafe { NSPasteboardTypeString });
    // Tells clipboard managers, such as Pst, not to record it (nspasteboard.org).
    for t in ["org.nspasteboard.ConcealedType", "org.nspasteboard.TransientType"] {
        let t = NSString::from_str(t);
        unsafe { pb.addTypes_owner(&NSArray::from_retained_slice(std::slice::from_ref(&t)), None) };
        ok &= pb.setData_forType(Some(&NSData::new()), &t);
    }
    if !ok {
        pb.clearContents();
        bail!("the clipboard did not accept the text");
    }
    if clear_after > 0 {
        // A separate process, because the command line ends right away. It gets no secret.
        let mut child = Command::new(std::env::current_exe()?)
            .args(["clear-clipboard", &pb.changeCount().to_string(), &clear_after.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()?;
        std::thread::spawn(move || child.wait());
    }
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
