//! Core of terminal-conductor. Deliberately free of Tauri types so it can be
//! moved into a separate host process later.

pub mod endpoints;
pub mod history;
pub mod hook;
pub mod images;
pub mod launch;
pub mod messaging;
pub mod osc;
pub mod project;
pub mod remote;
pub mod pty;
pub mod status;
pub mod store;
pub mod usage;

/// File paths currently on the Windows clipboard (`CF_HDROP`, e.g. copied in
/// Explorer). Returns an empty list if the clipboard holds text, an image, or
/// cannot be opened.
#[cfg(windows)]
pub fn clipboard_files() -> Vec<String> {
    use windows_sys::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard};
    use windows_sys::Win32::System::Ole::CF_HDROP;
    use windows_sys::Win32::UI::Shell::{DragQueryFileW, HDROP};

    struct ClipboardGuard;
    impl Drop for ClipboardGuard {
        fn drop(&mut self) {
            unsafe {
                CloseClipboard();
            }
        }
    }

    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return Vec::new();
        }
        let _guard = ClipboardGuard;
        let handle = GetClipboardData(CF_HDROP as u32);
        if handle.is_null() {
            return Vec::new();
        }
        let hdrop = handle as HDROP;
        let count = DragQueryFileW(hdrop, u32::MAX, std::ptr::null_mut(), 0);
        let mut out = Vec::with_capacity(count as usize);
        for i in 0..count {
            let len = DragQueryFileW(hdrop, i, std::ptr::null_mut(), 0);
            if len == 0 {
                continue;
            }
            let mut buf = vec![0u16; len as usize + 1];
            let written = DragQueryFileW(hdrop, i, buf.as_mut_ptr(), buf.len() as u32);
            if written > 0 {
                out.push(String::from_utf16_lossy(&buf[..written as usize]));
            }
        }
        out
    }
}

#[cfg(not(windows))]
pub fn clipboard_files() -> Vec<String> {
    Vec::new()
}
