//! Remote control of panes: the input lock, the rules for remote input, and
//! the helpers the HTTP listener in the app uses. Pure logic except
//! `descendant_exes` (a process snapshot); times are passed in as epoch ms so
//! the rules can be tested without waiting.
//!
//! The lock of a pane is in one of three states:
//! - remote: a remote client holds a lease. Its input is accepted; the
//!   user's keyboard input is not. The lease runs out unless it is renewed.
//! - user: the user took the pane back (until they hand it over again),
//!   typed in it a moment ago, or left typed text there without sending it
//!   (remote text would be appended to it, and a leading `!` would turn it
//!   into a shell command). A remote client can't take it.
//! - free: a remote client may take it.

use serde::Serialize;
use std::collections::HashMap;

/// A lease lasts this long unless it is renewed.
pub const LEASE_MS: u64 = 60_000;
/// Typing in a pane keeps it for the user this long.
pub const USER_HOLD_MS: u64 = 30_000;
/// Text typed but not sent keeps the pane for the user this long after the
/// last key. The prompt's real content can't be seen (Backspace, a digit
/// that answered a menu), so the hold can't wait for Enter forever.
pub const UNSENT_HOLD_MS: u64 = 120_000;
/// Longest text one input request may carry.
pub const MAX_TEXT_BYTES: usize = 16 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum LockState {
    Free,
    User,
    Remote,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockError {
    /// The user holds the pane.
    UserHolds,
    /// Another lease is active.
    Held,
    /// No lease, a different lease, or an expired one.
    BadLease,
}

#[derive(Default)]
struct PaneLock {
    remote: Option<(String, u64)>,
    /// Taken back by the user; stays until handed over.
    reclaimed: bool,
    last_user_input: u64,
    /// The user typed text after their last Enter.
    unsent: bool,
    /// The user handed the pane to the remote client: their input is held
    /// back (as while the client holds it) until they take it back, even
    /// between the client's leases.
    handed: bool,
}

impl PaneLock {
    fn remote_valid(&self, now: u64) -> bool {
        self.remote.as_ref().is_some_and(|(_, exp)| *exp > now)
    }

    /// The user's input is held back.
    fn blocks_user(&self, now: u64) -> bool {
        self.handed || self.remote_valid(now)
    }

    fn state(&self, now: u64) -> LockState {
        if self.remote_valid(now) {
            LockState::Remote
        } else if self.reclaimed
            || self.last_user_input > 0 && {
                let idle = now.saturating_sub(self.last_user_input);
                idle < USER_HOLD_MS || self.unsent && idle < UNSENT_HOLD_MS
            }
        {
            LockState::User
        } else {
            LockState::Free
        }
    }
}

/// Lock entry as shown to the user and to clients.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LockInfo {
    pub pane_id: String,
    pub state: LockState,
    /// When the remote lease runs out (epoch ms), if one is held.
    pub expires_at: Option<u64>,
    /// The user took the pane back and hasn't handed it over.
    pub reclaimed: bool,
    /// Handed to the remote client; the user's input is held back until
    /// they take the pane back.
    pub handed: bool,
}

#[derive(Default)]
pub struct LockTable {
    panes: HashMap<String, PaneLock>,
}

/// Compares two secrets without stopping at the first difference.
pub fn same_secret(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// A random token of 64 hex characters.
pub fn new_secret() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

impl LockTable {
    pub fn state(&self, pane_id: &str, now: u64) -> LockState {
        self.panes
            .get(pane_id)
            .map(|p| p.state(now))
            .unwrap_or(LockState::Free)
    }

    pub fn info(&self, pane_id: &str, now: u64) -> LockInfo {
        let p = self.panes.get(pane_id);
        let state = p.map(|p| p.state(now)).unwrap_or(LockState::Free);
        LockInfo {
            pane_id: pane_id.to_string(),
            state,
            expires_at: p
                .filter(|_| state == LockState::Remote)
                .and_then(|p| p.remote.as_ref().map(|(_, e)| *e)),
            reclaimed: p.is_some_and(|p| p.reclaimed),
            handed: p.is_some_and(|p| p.handed),
        }
    }

    /// Panes with any lock state worth showing.
    pub fn infos(&self, now: u64) -> Vec<LockInfo> {
        let mut v: Vec<LockInfo> = self
            .panes
            .keys()
            .map(|k| self.info(k, now))
            .filter(|i| i.state != LockState::Free || i.reclaimed || i.handed)
            .collect();
        v.sort_by(|a, b| a.pane_id.cmp(&b.pane_id));
        v
    }

    /// Takes the lock for a remote client. The caller checks permission and
    /// that an AI CLI runs in the pane first.
    pub fn acquire(&mut self, pane_id: &str, now: u64) -> Result<(String, u64), LockError> {
        let p = self.panes.entry(pane_id.to_string()).or_default();
        match p.state(now) {
            LockState::Remote => Err(LockError::Held),
            LockState::User => Err(LockError::UserHolds),
            LockState::Free => {
                let lease = new_secret();
                let exp = now + LEASE_MS;
                p.remote = Some((lease.clone(), exp));
                Ok((lease, exp))
            }
        }
    }

    /// Checks a lease and renews it. Returns the new expiry.
    pub fn renew(&mut self, pane_id: &str, lease: &str, now: u64) -> Result<u64, LockError> {
        let p = self.panes.get_mut(pane_id).ok_or(LockError::BadLease)?;
        match &mut p.remote {
            Some((l, exp)) if *exp > now && same_secret(l, lease) => {
                *exp = now + LEASE_MS;
                Ok(*exp)
            }
            _ => Err(LockError::BadLease),
        }
    }

    /// Checks a lease without renewing it.
    pub fn check(&self, pane_id: &str, lease: &str, now: u64) -> Result<(), LockError> {
        match self.panes.get(pane_id).and_then(|p| p.remote.as_ref()) {
            Some((l, exp)) if *exp > now && same_secret(l, lease) => Ok(()),
            _ => Err(LockError::BadLease),
        }
    }

    /// Gives the lock up from the remote side.
    pub fn release(&mut self, pane_id: &str, lease: &str, now: u64) -> Result<(), LockError> {
        self.check(pane_id, lease, now)?;
        if let Some(p) = self.panes.get_mut(pane_id) {
            p.remote = None;
        }
        Ok(())
    }

    /// The user takes the pane back. True if a remote lease was cut.
    pub fn reclaim(&mut self, pane_id: &str, now: u64) -> bool {
        let p = self.panes.entry(pane_id.to_string()).or_default();
        let had = p.remote_valid(now);
        p.remote = None;
        p.reclaimed = true;
        p.handed = false;
        had
    }

    /// The user hands the pane to the remote client: it may take the pane,
    /// and the user's input is held back until they take it back.
    pub fn hand_over(&mut self, pane_id: &str) {
        let p = self.panes.entry(pane_id.to_string()).or_default();
        p.reclaimed = false;
        p.last_user_input = 0;
        p.unsent = false;
        p.handed = true;
    }

    /// Records keyboard input from the user. Err while a remote client holds
    /// the pane (the input must then be dropped).
    pub fn user_input(&mut self, pane_id: &str, data: &str, now: u64) -> Result<(), LockError> {
        let p = self.panes.entry(pane_id.to_string()).or_default();
        // Programs that track the mouse (Claude Code does) get a report for
        // every move over the pane. Mouse input is not typing: it never
        // keeps the pane for the user, and only clicks wait for the remote
        // client to let go (moving and scrolling change no input).
        if let Some(mouse) = mouse_report(data) {
            return if mouse == Mouse::Click && p.blocks_user(now) {
                Err(LockError::Held)
            } else {
                Ok(())
            };
        }
        if p.blocks_user(now) {
            return Err(LockError::Held);
        }
        p.last_user_input = now;
        // Esc, Ctrl+C and Ctrl+U leave the prompt empty (or dismiss it).
        if data == "\x1b" || data.contains('\x03') || data.contains('\x15') {
            p.unsent = false;
            return Ok(());
        }
        // Keys (escape sequences) aren't text. Enter sends what was typed.
        if !data.starts_with('\x1b') {
            let after_enter = match data.rfind('\r') {
                Some(i) => {
                    p.unsent = false;
                    &data[i + 1..]
                }
                None => data,
            };
            if after_enter.chars().any(|c| !c.is_control()) {
                p.unsent = true;
            }
        }
        Ok(())
    }

    /// True while a remote client holds the pane.
    pub fn remote_holds(&self, pane_id: &str, now: u64) -> bool {
        self.state(pane_id, now) == LockState::Remote
    }

    /// True while the user's input to the pane is held back: the remote
    /// client holds it, or the user handed it over.
    pub fn blocks_user(&self, pane_id: &str, now: u64) -> bool {
        self.panes.get(pane_id).is_some_and(|p| p.blocks_user(now))
    }

    /// Ends a remote lease (the AI exited, the pane closed, permission was
    /// withdrawn). True if one was active.
    pub fn revoke(&mut self, pane_id: &str, now: u64) -> bool {
        match self.panes.get_mut(pane_id) {
            Some(p) => {
                let had = p.remote_valid(now) || p.handed;
                p.remote = None;
                p.handed = false;
                had
            }
            None => false,
        }
    }

    /// Ends every remote lease. Returns the panes that had one.
    pub fn revoke_all(&mut self, now: u64) -> Vec<String> {
        let mut out = Vec::new();
        for (k, p) in self.panes.iter_mut() {
            if p.remote_valid(now) || p.handed {
                out.push(k.clone());
            }
            p.remote = None;
            p.handed = false;
        }
        out
    }

    /// Drops leases that ran out. Returns their panes.
    pub fn expire(&mut self, now: u64) -> Vec<String> {
        let mut out = Vec::new();
        for (k, p) in self.panes.iter_mut() {
            if p.remote.as_ref().is_some_and(|(_, exp)| *exp <= now) {
                p.remote = None;
                out.push(k.clone());
            }
        }
        out
    }
}

/// Why remote input was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputError {
    TooLong,
    /// Control characters other than newline and tab.
    ControlChar,
    /// A line starting with `/` or `!` (commands and shell escapes), or
    /// text starting with `#`.
    Command,
    UnknownKey,
    Empty,
}

impl InputError {
    pub fn code(self) -> &'static str {
        match self {
            Self::TooLong => "text_too_long",
            Self::ControlChar => "control_characters",
            Self::Command => "command_not_allowed",
            Self::UnknownKey => "unknown_key",
            Self::Empty => "empty_input",
        }
    }
}

/// Checks text a remote client wants typed into an AI CLI's prompt.
///
/// Slash commands can change permission modes or settings, `!` runs a shell
/// command in Claude Code without asking, and `#` writes to memory files, so
/// all of them are refused. Control characters are refused so no key (Ctrl+C,
/// Shift+Tab, Esc) can be smuggled in as text.
pub fn check_text(text: &str) -> Result<(), InputError> {
    if text.len() > MAX_TEXT_BYTES {
        return Err(InputError::TooLong);
    }
    if text
        .chars()
        .any(|c| c.is_control() && c != '\n' && c != '\t')
    {
        return Err(InputError::ControlChar);
    }
    if text.trim_start().starts_with('#') {
        return Err(InputError::Command);
    }
    if text
        .lines()
        .any(|l| matches!(l.trim_start().chars().next(), Some('/' | '!')))
    {
        return Err(InputError::Command);
    }
    Ok(())
}

/// The bytes that type `text`. Text with line breaks goes in as one
/// bracketed paste, so the breaks don't submit it line by line.
pub fn text_bytes(text: &str) -> Vec<u8> {
    if text.contains('\n') {
        let body = text.replace("\r\n", "\n").replace('\n', "\r");
        format!("\x1b[200~{body}\x1b[201~").into_bytes()
    } else {
        text.as_bytes().to_vec()
    }
}

/// The few keys a remote client may press. Ctrl+C, Ctrl+D and the like are
/// left out because they end the AI CLI and drop the pane to its shell.
pub fn key_bytes(name: &str) -> Result<&'static [u8], InputError> {
    Ok(match name.to_ascii_lowercase().as_str() {
        "esc" | "escape" => b"\x1b",
        "enter" | "return" => b"\r",
        "tab" => b"\t",
        "up" => b"\x1b[A",
        "down" => b"\x1b[B",
        "right" => b"\x1b[C",
        "left" => b"\x1b[D",
        _ => return Err(InputError::UnknownKey),
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mouse {
    /// Movement without a button held, or the wheel.
    MoveOrWheel,
    /// A button pressed, released or dragged.
    Click,
}

/// Classifies data made only of mouse reports (SGR `ESC [ < b ; x ; y M|m`
/// or X10 `ESC [ M bxy`). None for anything else.
pub fn mouse_report(s: &str) -> Option<Mouse> {
    let mut rest = s;
    let mut kind = None;
    while !rest.is_empty() {
        let (b, len) = if let Some(r) = rest.strip_prefix("\x1b[<") {
            let end = r.find(['M', 'm'])?;
            let mut f = r[..end].split(';');
            let b: u32 = f.next()?.parse().ok()?;
            let x_ok = f.next()?.parse::<u32>().is_ok();
            let y_ok = f.next()?.parse::<u32>().is_ok();
            if !x_ok || !y_ok || f.next().is_some() {
                return None;
            }
            (b, 3 + end + 1)
        } else {
            let r = rest.strip_prefix("\x1b[M")?;
            let c: Vec<char> = r.chars().take(3).collect();
            if c.len() < 3 {
                return None;
            }
            let len = 3 + c.iter().map(|c| c.len_utf8()).sum::<usize>();
            ((c[0] as u32).checked_sub(32)?, len)
        };
        let wheel = b & 64 != 0;
        let motion_no_button = b & 32 != 0 && b & 3 == 3;
        let this = if wheel || motion_no_button {
            Mouse::MoveOrWheel
        } else {
            Mouse::Click
        };
        if kind != Some(Mouse::Click) {
            kind = Some(this);
        }
        rest = &rest[len..];
    }
    kind
}

/// True for data a terminal sends by itself in answer to a query (cursor
/// position, device attributes, mode reports, OSC and DCS replies) or to
/// report focus. These must reach the program even while the user's typing
/// is held back, or programs waiting for them stall.
pub fn is_terminal_reply(s: &str) -> bool {
    let Some(rest) = s.strip_prefix('\x1b') else {
        return false;
    };
    if let Some(osc) = rest.strip_prefix(']').or_else(|| rest.strip_prefix('P')) {
        return osc.ends_with('\x07') || osc.ends_with("\x1b\\");
    }
    let Some(csi) = rest.strip_prefix('[') else {
        return false;
    };
    if csi == "I" || csi == "O" {
        return true;
    }
    let Some(last) = csi.chars().last() else {
        return false;
    };
    let body = &csi[..csi.len() - 1];
    match last {
        // Cursor position report: row;col R. F3 with modifiers is
        // 1;2..8 R; a report on row 1 at those columns counts as a key.
        'R' => {
            let mut it = body.split(';');
            match (it.next(), it.next(), it.next()) {
                (Some(r), Some(c), None) => {
                    let (Ok(_), Ok(col)) = (r.parse::<u32>(), c.parse::<u32>()) else {
                        return false;
                    };
                    r != "1" || col == 1 || col > 8
                }
                _ => false,
            }
        }
        // Device attributes.
        'c' => {
            (body.starts_with('?') || body.starts_with('>') || body.starts_with('='))
                && body[1..].bytes().all(|b| b.is_ascii_digit() || b == b';')
        }
        // Mode reports: ?mode;value$y
        'y' => body.ends_with('$') && body.starts_with('?'),
        // Window size reports: 4;h;w t / 8;rows;cols t
        't' => body.bytes().all(|b| b.is_ascii_digit() || b == b';') && body.contains(';'),
        // Device status: 0 n
        'n' => body == "0",
        _ => false,
    }
}

/// State fields of an OSC 7501 payload ("state=working:app=codex").
pub fn program_fields(payload: &str) -> HashMap<&str, &str> {
    payload
        .split(':')
        .filter_map(|p| p.split_once('='))
        .collect()
}

/// Lowercased file names of the processes below `root` (not `root` itself).
#[cfg(windows)]
pub fn descendant_exes(root: u32) -> Vec<String> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    let mut procs: Vec<(u32, u32, String)> = Vec::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return Vec::new();
        }
        let mut e: PROCESSENTRY32W = std::mem::zeroed();
        e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut ok = Process32FirstW(snap, &mut e) != 0;
        while ok {
            let len = e
                .szExeFile
                .iter()
                .position(|c| *c == 0)
                .unwrap_or(e.szExeFile.len());
            let name = String::from_utf16_lossy(&e.szExeFile[..len]).to_lowercase();
            procs.push((e.th32ProcessID, e.th32ParentProcessID, name));
            ok = Process32NextW(snap, &mut e) != 0;
        }
        CloseHandle(snap);
    }
    descendants(&procs, root)
}

#[cfg(not(windows))]
pub fn descendant_exes(_root: u32) -> Vec<String> {
    Vec::new()
}

/// Names of the processes below `root` in a (pid, parent pid, name) list.
fn descendants(procs: &[(u32, u32, String)], root: u32) -> Vec<String> {
    let mut found = vec![root];
    let mut names = Vec::new();
    let mut i = 0;
    while i < found.len() {
        let parent = found[i];
        for (pid, ppid, name) in procs {
            // A pid can be reused by a process whose recorded parent is gone;
            // the guard against cycles keeps the walk finite.
            if *ppid == parent && *pid != parent && !found.contains(pid) {
                found.push(*pid);
                names.push(name.clone());
            }
        }
        i += 1;
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn acquire_renew_expire() {
        let mut t = LockTable::default();
        let (lease, exp) = t.acquire("p", 1_000).unwrap();
        assert_eq!(exp, 1_000 + LEASE_MS);
        assert_eq!(t.state("p", 1_000), LockState::Remote);
        assert_eq!(t.acquire("p", 2_000), Err(LockError::Held));
        assert_eq!(t.renew("p", "wrong", 2_000), Err(LockError::BadLease));
        assert_eq!(t.renew("p", &lease, 30_000), Ok(30_000 + LEASE_MS));
        // Without renewal the lease runs out.
        let late = 30_000 + LEASE_MS;
        assert_eq!(t.state("p", late), LockState::Free);
        assert_eq!(t.check("p", &lease, late), Err(LockError::BadLease));
        assert_eq!(t.expire(late), vec!["p".to_string()]);
        assert!(t.acquire("p", late).is_ok(), "free again");
    }

    #[test]
    fn user_input_is_refused_while_remote_holds() {
        let mut t = LockTable::default();
        let (lease, _) = t.acquire("p", 0).unwrap();
        assert_eq!(t.user_input("p", "x", 10), Err(LockError::Held));
        assert!(t.remote_holds("p", 10));
        t.release("p", &lease, 20).unwrap();
        assert_eq!(t.user_input("p", "x\r", 30), Ok(()));
    }

    #[test]
    fn recent_typing_keeps_the_pane_for_the_user() {
        let mut t = LockTable::default();
        t.user_input("p", "\x1b[A", 1_000).unwrap();
        assert_eq!(
            t.acquire("p", 1_000 + USER_HOLD_MS - 1),
            Err(LockError::UserHolds)
        );
        assert!(t.acquire("p", 1_000 + USER_HOLD_MS).is_ok());
    }

    #[test]
    fn mouse_reports() {
        assert_eq!(mouse_report("\x1b[<35;13;7M"), Some(Mouse::MoveOrWheel));
        assert_eq!(mouse_report("\x1b[<65;28;10M"), Some(Mouse::MoveOrWheel));
        assert_eq!(mouse_report("\x1b[<0;42;14M"), Some(Mouse::Click));
        assert_eq!(mouse_report("\x1b[<0;42;14m"), Some(Mouse::Click));
        assert_eq!(mouse_report("\x1b[<32;5;5M"), Some(Mouse::Click), "drag");
        assert_eq!(
            mouse_report("\x1b[<35;1;1M\x1b[<0;1;1M"),
            Some(Mouse::Click)
        );
        assert_eq!(mouse_report("\x1b[M#!!"), Some(Mouse::Click));
        assert_eq!(mouse_report("\x1b[MC!!"), Some(Mouse::MoveOrWheel));
        assert_eq!(mouse_report("\x1b[<35;1;1Mx"), None);
        assert_eq!(mouse_report("\x1b[A"), None);
        assert_eq!(mouse_report("a"), None);
    }

    #[test]
    fn the_mouse_never_keeps_the_pane_for_the_user() {
        let mut t = LockTable::default();
        t.user_input("p", "\x1b[<35;13;7M", 0).unwrap();
        t.user_input("p", "\x1b[<0;42;14M", 1).unwrap();
        assert_eq!(t.state("p", 2), LockState::Free);
        let (_lease, _) = t.acquire("p", 2).unwrap();
        assert!(t.user_input("p", "\x1b[<35;13;7M", 3).is_ok(), "moving");
        assert!(t.user_input("p", "\x1b[<65;13;7M", 3).is_ok(), "wheel");
        assert_eq!(
            t.user_input("p", "\x1b[<0;13;7M", 3),
            Err(LockError::Held),
            "click"
        );
        assert_eq!(t.state("p", 4), LockState::Remote);
    }

    #[test]
    fn unsent_text_keeps_the_pane_for_the_user() {
        let mut t = LockTable::default();
        t.user_input("p", "!", 0).unwrap();
        t.user_input("p", "\x7f", 1).unwrap();
        let later = 3 * USER_HOLD_MS;
        assert_eq!(
            t.acquire("p", later),
            Err(LockError::UserHolds),
            "typed but never sent"
        );
        assert_eq!(
            t.state("p", 1 + UNSENT_HOLD_MS),
            LockState::Free,
            "not forever"
        );
        for clear in ["\x1b", "\x03", "\x15"] {
            let mut t = LockTable::default();
            t.user_input("p", "abc", 0).unwrap();
            t.user_input("p", clear, 1).unwrap();
            assert_eq!(t.state("p", 1 + USER_HOLD_MS), LockState::Free, "{clear:?}");
        }
        t.user_input("p", "ls\r", later).unwrap();
        assert!(
            t.acquire("p", later + USER_HOLD_MS).is_ok(),
            "sent with Enter"
        );
        let mut t = LockTable::default();
        t.user_input("p", "half a line", 0).unwrap();
        t.hand_over("p");
        assert!(t.acquire("p", 1).is_ok(), "handing over clears it");
    }

    #[test]
    fn handing_over_holds_the_user_back_until_they_take_it_back() {
        let mut t = LockTable::default();
        t.user_input("p", "abc", 0).unwrap();
        t.hand_over("p");
        assert_eq!(t.state("p", 1), LockState::Free, "the client may take it");
        assert!(t.blocks_user("p", 1));
        assert_eq!(t.user_input("p", "x", 1), Err(LockError::Held), "typing");
        assert_eq!(
            t.user_input("p", "\x1b[<0;1;1M", 1),
            Err(LockError::Held),
            "click"
        );
        assert!(t.user_input("p", "\x1b[<35;1;1M", 1).is_ok(), "moving");
        let (lease, _) = t.acquire("p", 2).unwrap();
        t.release("p", &lease, 3).unwrap();
        assert!(t.blocks_user("p", 4), "still handed between leases");
        assert!(
            t.acquire("p", 5).is_ok(),
            "and the client may take it again"
        );
        t.reclaim("p", 6);
        assert!(!t.blocks_user("p", 7));
        assert!(t.user_input("p", "x", 7).is_ok());
        t.hand_over("p");
        assert!(t.revoke("p", 8), "revoking ends the hand-over too");
        assert!(!t.blocks_user("p", 8));
    }

    #[test]
    fn reclaim_cuts_the_lease_and_sticks_until_handed_over() {
        let mut t = LockTable::default();
        let (lease, _) = t.acquire("p", 0).unwrap();
        assert!(t.reclaim("p", 5));
        assert_eq!(t.check("p", &lease, 6), Err(LockError::BadLease));
        assert_eq!(t.renew("p", &lease, 6), Err(LockError::BadLease));
        assert_eq!(t.state("p", 10 * LEASE_MS), LockState::User, "sticky");
        assert_eq!(t.acquire("p", 10 * LEASE_MS), Err(LockError::UserHolds));
        t.hand_over("p");
        assert!(t.acquire("p", 10 * LEASE_MS).is_ok());
    }

    #[test]
    fn revoke_and_revoke_all() {
        let mut t = LockTable::default();
        let (a, _) = t.acquire("a", 0).unwrap();
        t.acquire("b", 0).unwrap();
        assert!(t.revoke("a", 1));
        assert_eq!(t.check("a", &a, 1), Err(LockError::BadLease));
        assert!(!t.revoke("a", 1));
        assert_eq!(t.revoke_all(1), vec!["b".to_string()]);
        assert_eq!(t.state("b", 1), LockState::Free);
    }

    #[test]
    fn text_rules() {
        assert_eq!(check_text("make the logo bigger"), Ok(()));
        assert_eq!(check_text("line one\n\tline two"), Ok(()));
        assert_eq!(check_text("a path like C:/x/y.png is fine"), Ok(()));
        assert_eq!(check_text("/exit"), Err(InputError::Command));
        assert_eq!(check_text("  /permissions"), Err(InputError::Command));
        assert_eq!(check_text("ok\n/model opus"), Err(InputError::Command));
        assert_eq!(check_text("!rm -rf x"), Err(InputError::Command));
        assert_eq!(check_text("fine\n  !whoami"), Err(InputError::Command));
        assert_eq!(check_text("# remember this"), Err(InputError::Command));
        assert_eq!(check_text("step 1\n# heading is fine later"), Ok(()));
        assert_eq!(check_text("hi\x03"), Err(InputError::ControlChar));
        assert_eq!(check_text("hi\x1b[Z"), Err(InputError::ControlChar));
        assert_eq!(check_text("hi\r"), Err(InputError::ControlChar));
        assert_eq!(
            check_text(&"x".repeat(MAX_TEXT_BYTES + 1)),
            Err(InputError::TooLong)
        );
    }

    #[test]
    fn text_and_key_bytes() {
        assert_eq!(text_bytes("hello"), b"hello");
        assert_eq!(text_bytes("a\nb"), b"\x1b[200~a\rb\x1b[201~");
        assert_eq!(key_bytes("Esc").unwrap(), b"\x1b");
        assert_eq!(key_bytes("enter").unwrap(), b"\r");
        assert_eq!(key_bytes("ctrl+c"), Err(InputError::UnknownKey));
    }

    #[test]
    fn terminal_replies() {
        for s in [
            "\x1b[12;40R",
            "\x1b[1;1R",
            "\x1b[1;20R",
            "\x1b[?1;2c",
            "\x1b[>0;276;0c",
            "\x1b[I",
            "\x1b[O",
            "\x1b[?2026;2$y",
            "\x1b]11;rgb:1111/1111/1111\x1b\\",
            "\x1b]10;rgb:ffff/ffff/ffff\x07",
            "\x1bP>|xterm.js(5.5.0)\x1b\\",
            "\x1b[8;30;120t",
            "\x1b[0n",
        ] {
            assert!(is_terminal_reply(s), "{s:?}");
        }
        for s in [
            "a",
            "\r",
            "\x1b",
            "\x1b[A",
            "\x1bOA",
            "\x1b[1;5R",
            "\x1b[15~",
            "\x1b[<0;10;5M",
            "\x1b[Z",
            "\x1b[200~x\x1b[201~",
        ] {
            assert!(!is_terminal_reply(s), "{s:?}");
        }
    }

    #[test]
    fn descendant_walk() {
        let procs = vec![
            (1, 0, "cmd.exe".to_string()),
            (2, 1, "claude.exe".to_string()),
            (3, 2, "bash.exe".to_string()),
            (4, 9, "other.exe".to_string()),
            (5, 5, "self.exe".to_string()),
        ];
        assert_eq!(descendants(&procs, 1), vec!["claude.exe", "bash.exe"]);
        assert!(descendants(&procs, 5).is_empty());
    }

    #[test]
    fn program_status_fields() {
        let f = program_fields("state=blocked:kind=permission:app=antigravity:msg=eA==");
        assert_eq!(f.get("state"), Some(&"blocked"));
        assert_eq!(f.get("kind"), Some(&"permission"));
        assert_eq!(f.get("app"), Some(&"antigravity"));
    }

    #[test]
    fn secrets() {
        let a = new_secret();
        assert_eq!(a.len(), 64);
        assert!(same_secret(&a, &a.clone()));
        assert!(!same_secret(&a, &new_secret()));
        assert!(!same_secret("ab", "abc"));
    }
}
