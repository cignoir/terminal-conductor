//! Remote control over the tailnet: a small HTTP listener that lets a client
//! on another machine take a pane's input lock, type into the AI CLI running
//! there, and read its state and screen. Off by default; see
//! tc_core::remote for the lock and the input rules, and docs/design.md §17.

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager};
use tc_core::messaging::{
    MessageFilter, MessageStatus, MessageStore, ProjectEntry, ResolveError, ResolvedTarget,
    RpcRequest, RpcResponse, check_message_text, classify_delivery_state, format_envelope,
    percent_decode, projects_from_value, resolve_sender, resolve_sender_with_cwd, resolve_target,
    start_rpc_server,
};
use tc_core::remote::{
    InputError, LockError, LockInfo, LockState, LockTable, check_text, descendant_exes, key_bytes,
    new_secret, program_fields, same_secret, text_bytes,
};
use tc_core::store::{load_json, now_ms, save_json};
use tc_core::usage::{UsageStore, pane_project_id};

use crate::AppState;

const DEFAULT_PORT: u16 = 47821;
const MAX_BODY: usize = 64 * 1024;
/// Pause between typed text and the Enter that sends it, so the AI CLI
/// doesn't take both as one paste.
const ENTER_DELAY: Duration = Duration::from_millis(150);
/// Codex CLI's TUI has a longer paste-burst window on Windows ConPTY, so wait
/// longer before sending Enter after text.
const CODEX_ENTER_DELAY: Duration = Duration::from_millis(500);
const MAX_ENTER_DELAY: Duration = Duration::from_millis(1500);
const LOG_MAX_BYTES: u64 = 5 * 1024 * 1024;
const MAX_MESSAGE_CHARS: usize = 16 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RemoteConfig {
    pub enabled: bool,
    pub port: u16,
    /// SHA-256 (hex) of the bearer token; the token itself is never stored.
    pub token_hash: Option<String>,
    /// Tailscale addresses allowed to connect; empty means any tailnet peer.
    pub allowed_peers: Vec<String>,
    /// Pane ids a remote client may lock.
    pub allowed_panes: Vec<String>,
    /// Let the client answer the AI's permission prompts.
    pub allow_permission_answers: bool,
    /// Shown on the pane while the client holds it.
    pub client_name: String,
}

impl Default for RemoteConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            port: DEFAULT_PORT,
            token_hash: None,
            allowed_peers: Vec::new(),
            allowed_panes: Vec::new(),
            allow_permission_answers: false,
            client_name: String::new(),
        }
    }
}

/// What the app knows about the AI in a pane, from hooks and OSC 7501.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PaneStatus {
    /// "claude", "agy" or "codex": the CLI that last reported.
    pub agent: Option<String>,
    /// idle, working, needs_permission, done, error or exited.
    pub status: Option<String>,
    pub last_message: Option<String>,
    pub updated_at: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LastAction {
    pub at: u64,
    pub pane_id: String,
    pub action: String,
    pub detail: String,
}

struct Listener {
    server: Arc<tiny_http::Server>,
    addr: SocketAddr,
}

pub struct Remote {
    data_dir: PathBuf,
    config: Mutex<RemoteConfig>,
    locks: Mutex<LockTable>,
    status: Mutex<HashMap<String, PaneStatus>>,
    listener: Mutex<Option<Listener>>,
    /// Why the listener is not running, when it should be.
    listen_error: Mutex<Option<String>>,
    last_action: Mutex<Option<LastAction>>,
    log_lock: Mutex<()>,
    screens: Mutex<HashMap<u64, std::sync::mpsc::Sender<Option<String>>>>,
    next_screen: AtomicU64,
    /// One input at a time, so a delayed Enter can't interleave with another
    /// request.
    input_gate: Mutex<()>,
    /// Persistent session-to-session message queue (`messages.json`).
    messages: Mutex<MessageStore>,
    /// Shared per-project 30-day usage store (`usage.json`).
    usage: Arc<Mutex<UsageStore>>,
    /// Wakes the background delivery worker whenever a message arrives or a
    /// pane becomes free/idle.
    delivery_wake: Mutex<Option<std::sync::mpsc::SyncSender<()>>>,
    closing: AtomicBool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteView {
    enabled: bool,
    port: u16,
    has_token: bool,
    allowed_peers: Vec<String>,
    allowed_panes: Vec<String>,
    allow_permission_answers: bool,
    client_name: String,
    listening: Option<String>,
    listen_error: Option<String>,
    locks: Vec<LockInfo>,
    last_action: Option<LastAction>,
    log_path: String,
    queued_by_project: HashMap<String, usize>,
}

fn hash_token(t: &str) -> String {
    Sha256::digest(t.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// 100.64.0.0/10 (Tailscale's IPv4 range) or fd7a:115c:a1e0::/48.
fn is_tailnet(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            o[0] == 100 && (o[1] & 0xC0) == 64
        }
        IpAddr::V6(v6) => {
            let s = v6.segments();
            s[0] == 0xfd7a && s[1] == 0x115c && s[2] == 0xa1e0
        }
    }
}

/// This machine's Tailscale IPv4 address, from the Tailscale CLI. The range
/// alone isn't enough: carrier-grade NAT uses the same addresses on ordinary
/// network adapters.
fn tailscale_ip() -> Result<IpAddr, String> {
    let mut candidates: Vec<PathBuf> = vec![PathBuf::from("tailscale")];
    if let Some(pf) = std::env::var_os("ProgramFiles") {
        candidates.push(PathBuf::from(pf).join("Tailscale").join("tailscale.exe"));
    }
    for exe in candidates {
        let mut cmd = std::process::Command::new(&exe);
        cmd.args(["ip", "-4"]);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let Ok(out) = cmd.output() else { continue };
        if !out.status.success() {
            return Err("tailscale_down".into());
        }
        let text = String::from_utf8_lossy(&out.stdout);
        if let Some(ip) = text
            .lines()
            .filter_map(|l| l.trim().parse::<IpAddr>().ok())
            .find(|ip| is_tailnet(*ip))
        {
            return Ok(ip);
        }
        return Err("tailscale_down".into());
    }
    Err("tailscale_missing".into())
}

impl Remote {
    pub fn new(data_dir: PathBuf, usage: Arc<Mutex<UsageStore>>) -> Arc<Self> {
        let config: RemoteConfig = load_json(&data_dir.join("remote.json")).unwrap_or_default();
        let messages = MessageStore::open(data_dir.join("messages.json"));
        Arc::new(Self {
            data_dir,
            config: Mutex::new(config),
            locks: Mutex::new(LockTable::default()),
            status: Mutex::new(HashMap::new()),
            listener: Mutex::new(None),
            listen_error: Mutex::new(None),
            last_action: Mutex::new(None),
            log_lock: Mutex::new(()),
            screens: Mutex::new(HashMap::new()),
            next_screen: AtomicU64::new(1),
            input_gate: Mutex::new(()),
            messages: Mutex::new(messages),
            usage,
            delivery_wake: Mutex::new(None),
            closing: AtomicBool::new(false),
        })
    }

    pub fn all_messages(&self) -> Vec<tc_core::messaging::SessionMessage> {
        self.messages.lock().all_messages().to_vec()
    }

    fn touch_message_usage(
        &self,
        app: &AppHandle,
        from_pane: Option<&str>,
        to_pane: &str,
        now: u64,
    ) {
        let now_i = now as i64;
        let snapshot = {
            let mut u = self.usage.lock();
            let mut changed = false;
            if let Some(pid) = from_pane.and_then(pane_project_id) {
                changed |= u.touch(pid, now_i, true);
            }
            if let Some(pid) = pane_project_id(to_pane) {
                changed |= u.touch(pid, now_i, true);
            }
            changed.then(|| u.snapshot(now_i))
        };
        if let Some(snap) = snapshot {
            let _ = app.emit("usage-changed", snap);
        }
    }

    fn kick_delivery(&self) {
        if let Some(ref tx) = *self.delivery_wake.lock() {
            let _ = tx.try_send(());
        }
    }

    fn save_config(&self) {
        let c = self.config.lock().clone();
        let _ = save_json(&self.data_dir.join("remote.json"), &c);
    }

    fn log_path(&self) -> PathBuf {
        self.data_dir.join("remote-log.jsonl")
    }

    /// Appends one line to the remote log, rotating it past LOG_MAX_BYTES.
    fn log(&self, peer: &str, pane_id: &str, action: &str, detail: &str) {
        let _g = self.log_lock.lock();
        let path = self.log_path();
        if std::fs::metadata(&path).is_ok_and(|m| m.len() > LOG_MAX_BYTES) {
            let _ = std::fs::rename(&path, self.data_dir.join("remote-log.1.jsonl"));
        }
        let line = json!({"at": now_ms(), "peer": peer, "paneId": pane_id, "action": action, "detail": detail});
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
        {
            let _ = writeln!(f, "{line}");
        }
    }

    fn record(&self, app: &AppHandle, peer: &str, pane_id: &str, action: &str, detail: &str) {
        self.log(peer, pane_id, action, detail);
        *self.last_action.lock() = Some(LastAction {
            at: now_ms(),
            pane_id: pane_id.to_string(),
            action: action.to_string(),
            detail: detail.chars().take(300).collect(),
        });
        self.changed(app);
    }

    pub fn changed(&self, app: &AppHandle) {
        let _ = app.emit("remote-changed", ());
    }

    pub fn view(&self) -> RemoteView {
        let c = self.config.lock().clone();
        RemoteView {
            enabled: c.enabled,
            port: c.port,
            has_token: c.token_hash.is_some(),
            allowed_peers: c.allowed_peers,
            allowed_panes: c.allowed_panes,
            allow_permission_answers: c.allow_permission_answers,
            client_name: c.client_name,
            listening: self.listener.lock().as_ref().map(|l| l.addr.to_string()),
            listen_error: self.listen_error.lock().clone(),
            locks: self.locks.lock().infos(now_ms()),
            last_action: self.last_action.lock().clone(),
            log_path: self.log_path().to_string_lossy().to_string(),
            queued_by_project: self.messages.lock().queued_by_project(),
        }
    }

    // ---- status from hooks and OSC 7501 ----

    pub fn on_hook(&self, pane_id: &str, status: Option<&str>, last_message: Option<&str>) {
        let mut map = self.status.lock();
        let s = map.entry(pane_id.to_string()).or_default();
        if s.agent.as_deref() != Some("claude") {
            s.last_message = None;
        }
        s.agent = Some("claude".into());
        if let Some(st) = status {
            s.status = Some(st.to_string());
        }
        if let Some(m) = last_message {
            s.last_message = Some(m.chars().take(MAX_MESSAGE_CHARS).collect());
        }
        s.updated_at = now_ms();
        drop(map);
        if matches!(status, Some("idle" | "done")) {
            self.kick_delivery();
        }
    }

    pub fn on_program_status(&self, pane_id: &str, payload: &str) {
        let f = program_fields(payload);
        let agent = match f.get("app").copied() {
            Some("antigravity") => "agy",
            Some("codex") => "codex",
            Some(other) => other,
            None => return,
        };
        let status = match f.get("state").copied() {
            Some("working") => "working",
            Some("blocked") => "needs_permission",
            Some("done") => "done",
            Some("idle") => "idle",
            Some("error" | "failed") => "error",
            _ => return,
        };
        let mut map = self.status.lock();
        let s = map.entry(pane_id.to_string()).or_default();
        if s.agent.as_deref() != Some(agent) {
            s.last_message = None;
        }
        // "idle" follows "done" right away; the reply is what matters.
        if !(status == "idle"
            && s.status.as_deref() == Some("done")
            && s.agent.as_deref() == Some(agent))
        {
            s.status = Some(status.to_string());
        }
        s.agent = Some(agent.to_string());
        if status == "done" {
            s.last_message = f.get("msg").and_then(|m| decode_b64(m));
        }
        s.updated_at = now_ms();
        drop(map);
        if matches!(status, "idle" | "done") {
            self.kick_delivery();
        }
    }

    /// Esc while Claude Code works interrupts it, and no hook reports that:
    /// it is back at its prompt.
    fn interrupted(&self, pane_id: &str) {
        let mut map = self.status.lock();
        if let Some(s) = map.get_mut(pane_id)
            && s.agent.as_deref() == Some("claude")
            && s.status.as_deref() == Some("working")
        {
            s.status = Some("idle".into());
            s.updated_at = now_ms();
        }
    }

    pub fn pane_started(&self, pane_id: &str) {
        self.status.lock().remove(pane_id);
    }

    pub fn pane_exited(&self, app: &AppHandle, pane_id: &str) {
        if let Some(s) = self.status.lock().get_mut(pane_id) {
            s.status = Some("exited".into());
        }
        if self.locks.lock().revoke(pane_id, now_ms()) {
            self.log("app", pane_id, "revoked", "pane exited");
            self.changed(app);
        }
    }

    // ---- the user's side ----

    /// Keyboard input from the user. Err while the remote client holds the
    /// pane.
    pub fn user_input(&self, app: &AppHandle, pane_id: &str, data: &str) -> Result<(), String> {
        let was = self.locks.lock().state(pane_id, now_ms());
        self.locks
            .lock()
            .user_input(pane_id, data, now_ms())
            .map_err(|_| "remote_locked".to_string())?;
        if data == "\x1b" {
            self.interrupted(pane_id);
        }
        if was == LockState::Free
            && self
                .config
                .lock()
                .allowed_panes
                .iter()
                .any(|p| p == pane_id)
        {
            self.changed(app);
        }
        Ok(())
    }

    /// Err while the remote client holds the pane (for launch and resume).
    pub fn check_user_write(&self, pane_id: &str) -> Result<(), String> {
        if self.locks.lock().remote_holds(pane_id, now_ms()) {
            Err("remote_locked".into())
        } else {
            Ok(())
        }
    }

    pub fn reclaim(&self, app: &AppHandle, pane_id: &str) {
        if self.locks.lock().reclaim(pane_id, now_ms()) {
            self.log("user", pane_id, "reclaimed", "");
        }
        self.changed(app);
    }

    /// The user is done with the pane: it is free again.
    pub fn user_release(&self, app: &AppHandle, pane_id: &str) {
        if self.locks.lock().user_release(pane_id, now_ms()) {
            self.log("user", pane_id, "user_released", "");
        }
        self.changed(app);
        self.kick_delivery();
    }

    pub fn set_pane_allowed(&self, app: &AppHandle, pane_id: &str, allowed: bool) {
        {
            let mut c = self.config.lock();
            c.allowed_panes.retain(|p| p != pane_id);
            if allowed {
                c.allowed_panes.push(pane_id.to_string());
            }
        }
        if !allowed && self.locks.lock().revoke(pane_id, now_ms()) {
            self.log("user", pane_id, "revoked", "permission withdrawn");
        }
        self.save_config();
        self.changed(app);
    }

    pub fn new_token(&self, app: &AppHandle) -> String {
        let token = new_secret();
        self.config.lock().token_hash = Some(hash_token(&token));
        self.save_config();
        self.log("user", "", "token_regenerated", "");
        self.changed(app);
        token
    }

    pub fn set_config(
        self: &Arc<Self>,
        app: &AppHandle,
        enabled: bool,
        port: u16,
        allowed_peers: Vec<String>,
        allow_permission_answers: bool,
        client_name: String,
    ) {
        let restart = {
            let mut c = self.config.lock();
            let restart = c.port != port || c.allowed_peers != allowed_peers;
            c.enabled = enabled;
            c.port = port.max(1024);
            c.allowed_peers = allowed_peers
                .into_iter()
                .map(|p| p.trim().to_string())
                .filter(|p| !p.is_empty())
                .collect();
            c.allow_permission_answers = allow_permission_answers;
            c.client_name = client_name.trim().chars().take(40).collect();
            restart
        };
        self.save_config();
        if !enabled || restart {
            self.stop_listener(app);
        }
        if enabled {
            self.ensure_listener(app);
        }
        self.changed(app);
    }

    /// Ends every lease and turns the feature off.
    pub fn stop_all(self: &Arc<Self>, app: &AppHandle) {
        for p in self.locks.lock().revoke_all(now_ms()) {
            self.log("user", &p, "revoked", "stopped all");
        }
        self.config.lock().enabled = false;
        self.save_config();
        self.stop_listener(app);
        self.changed(app);
    }

    fn stop_listener(&self, app: &AppHandle) {
        if let Some(l) = self.listener.lock().take() {
            l.server.unblock();
            for p in self.locks.lock().revoke_all(now_ms()) {
                self.log("app", &p, "revoked", "listener stopped");
            }
            self.log("app", "", "listener_stopped", &l.addr.to_string());
        }
        *self.listen_error.lock() = None;
        self.changed(app);
    }

    /// Starts the listener if the feature is on and it isn't running.
    fn ensure_listener(self: &Arc<Self>, app: &AppHandle) {
        let (enabled, port) = {
            let c = self.config.lock();
            (c.enabled, c.port)
        };
        if !enabled || self.listener.lock().is_some() || self.closing.load(Ordering::SeqCst) {
            return;
        }
        let ip = match tailscale_ip() {
            Ok(ip) => ip,
            Err(e) => {
                let mut err = self.listen_error.lock();
                if err.as_deref() != Some(e.as_str()) {
                    *err = Some(e);
                    drop(err);
                    self.changed(app);
                }
                return;
            }
        };
        let addr = SocketAddr::new(ip, port);
        match tiny_http::Server::http(addr) {
            Ok(server) => {
                let server = Arc::new(server);
                *self.listener.lock() = Some(Listener {
                    server: server.clone(),
                    addr,
                });
                *self.listen_error.lock() = None;
                self.log("app", "", "listener_started", &addr.to_string());
                let (me, app2) = (self.clone(), app.clone());
                let _ = std::thread::Builder::new()
                    .name("remote-http".into())
                    .spawn(move || {
                        for req in server.incoming_requests() {
                            me.handle(&app2, req);
                        }
                    });
                self.changed(app);
            }
            Err(e) => {
                *self.listen_error.lock() = Some(format!("bind_failed: {e}"));
                self.changed(app);
            }
        }
    }

    /// Runs every few seconds: ends expired leases and leases on panes whose
    /// AI has exited, (re)starts the listener once Tailscale is up, and starts
    /// the local Named Pipe RPC server plus the queued-message delivery worker.
    pub fn start_ticker(self: &Arc<Self>, app: AppHandle) {
        {
            let (tx, rx) = std::sync::mpsc::sync_channel::<()>(1);
            *self.delivery_wake.lock() = Some(tx);
            let me_deliver = self.clone();
            let app_deliver = app.clone();
            let _ = std::thread::Builder::new()
                .name("message-delivery".into())
                .spawn(move || {
                    while rx.recv().is_ok() {
                        if me_deliver.closing.load(Ordering::SeqCst) {
                            return;
                        }
                        me_deliver.deliver_ready_messages(&app_deliver);
                    }
                });
        }
        {
            let me_rpc = self.clone();
            let app_rpc = app.clone();
            start_rpc_server(move |req| me_rpc.handle_rpc(&app_rpc, req));
        }
        let me = self.clone();
        let _ = std::thread::Builder::new()
            .name("remote-tick".into())
            .spawn(move || {
                let mut n: u64 = 0;
                loop {
                    std::thread::sleep(Duration::from_secs(2));
                    if me.closing.load(Ordering::SeqCst) {
                        return;
                    }
                    let now = now_ms();
                    let expired = me.locks.lock().expire(now);
                    for p in &expired {
                        me.log("app", p, "expired", "");
                    }
                    let held: Vec<String> = me
                        .locks
                        .lock()
                        .infos(now)
                        .into_iter()
                        .filter(|i| i.state == LockState::Remote)
                        .map(|i| i.pane_id)
                        .collect();
                    let mut changed = !expired.is_empty();
                    for p in held {
                        if me.ai_in_pane(&app, &p).is_none() && me.locks.lock().revoke(&p, now) {
                            me.log("app", &p, "revoked", "AI not running");
                            changed = true;
                        }
                    }
                    if n.is_multiple_of(5) {
                        let stale = me.messages.lock().expire_stale(now);
                        for m in &stale {
                            me.log(
                                "app",
                                &m.to_pane,
                                "message_expired",
                                &format!("from {} ({})", m.from, m.id),
                            );
                        }
                        if !stale.is_empty() {
                            changed = true;
                        }
                    }
                    if changed {
                        me.changed(&app);
                    }
                    me.kick_delivery();
                    // Tailscale may come up after the app; retry every 10 s.
                    if n.is_multiple_of(5) {
                        me.ensure_listener(&app);
                    }
                    n += 1;
                }
            });
    }

    pub fn shutdown(&self) {
        self.closing.store(true, Ordering::SeqCst);
        let _ = self.delivery_wake.lock().take();
        if let Some(l) = self.listener.lock().take() {
            l.server.unblock();
        }
    }

    // ---- screen text from the frontend's terminal ----

    pub fn screen_reply(&self, id: u64, text: Option<String>) {
        if let Some(tx) = self.screens.lock().remove(&id) {
            let _ = tx.send(text);
        }
    }

    fn screen(&self, app: &AppHandle, pane_id: &str) -> Option<String> {
        let id = self.next_screen.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = std::sync::mpsc::channel();
        self.screens.lock().insert(id, tx);
        let _ = app.emit(
            "remote-screen-request",
            json!({"id": id, "paneId": pane_id}),
        );
        let r = rx.recv_timeout(Duration::from_secs(3)).ok().flatten();
        self.screens.lock().remove(&id);
        r
    }

    // ---- the AI in a pane ----

    /// The AI CLI running in the pane right now ("claude", "agy" or "codex"),
    /// found among the processes below the pane's shell.
    fn ai_in_pane(&self, app: &AppHandle, pane_id: &str) -> Option<&'static str> {
        let state = app.try_state::<AppState>()?;
        let pid = state.pty.pid(pane_id)?;
        let names = descendant_exes(pid);
        let has = |n: &str| names.iter().any(|x| x == n);
        if has("agy.exe") {
            return Some("agy");
        }
        if has("codex.exe") {
            return Some("codex");
        }
        let claude_name = state
            .launcher
            .claude_exe
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().to_lowercase());
        let st = self.status.lock().get(pane_id).cloned().unwrap_or_default();
        let claude_session = st.agent.as_deref() == Some("claude")
            && !matches!(st.status.as_deref(), None | Some("exited"));
        if has("claude.exe")
            || claude_name
                .as_deref()
                .is_some_and(|n| n.ends_with(".exe") && has(n))
        {
            return Some("claude");
        }
        // Installed through npm, Claude Code runs as node.exe; trust it only
        // while its hooks say a session is open.
        if claude_session && has("node.exe") {
            return Some("claude");
        }
        None
    }

    /// Whether input of this kind may go to the pane in its current state.
    /// Text and most keys only while the AI waits for a prompt; Esc also
    /// while it works; nothing while it asks for permission unless the
    /// user allowed answering. An unknown state refuses everything.
    fn status_allows(&self, pane_id: &str, ai: &str) -> Result<(), &'static str> {
        let st = self.status.lock().get(pane_id).cloned().unwrap_or_default();
        match effective_status(&st, ai) {
            // While the AI works, Claude Code and agy queue what is typed
            // and send it next; Esc interrupts.
            Some("idle" | "done" | "error" | "working") => Ok(()),
            Some("needs_permission") if self.config.lock().allow_permission_answers => Ok(()),
            Some("needs_permission") => Err("waiting_for_user_permission"),
            _ => Err("status_unknown"),
        }
    }

    // ---- HTTP ----

    fn handle(self: &Arc<Self>, app: &AppHandle, mut req: tiny_http::Request) {
        let peer = req.remote_addr().map(|a| a.ip());
        let peer_s = peer.map(|p| p.to_string()).unwrap_or_default();
        let mut image: Option<(Vec<u8>, &'static str)> = None;
        let (status, body) = match self.check_request(&req, peer) {
            Err(e) => e,
            Ok(()) => {
                let mut buf = Vec::new();
                let read = req
                    .as_reader()
                    .take(MAX_BODY as u64 + 1)
                    .read_to_end(&mut buf);
                if read.is_err() || buf.len() > MAX_BODY {
                    (413, json!({"error": "body_too_large"}))
                } else {
                    let method = req.method().as_str().to_string();
                    let url = req.url().to_string();
                    let (path, query) = url.split_once('?').unwrap_or((&url, ""));
                    let parts: Vec<&str> = path.trim_matches('/').split('/').collect();
                    match (method.as_str(), parts.as_slice()) {
                        // The only answer that isn't JSON.
                        ("GET", ["sessions", pane, "media", id]) => {
                            let pane = self.resolve_pane_arg(app, pane);
                            let thumb = query_param(query, "size") == "thumb";
                            match self.media_file(app, &pane, id, thumb) {
                                Ok(img) => {
                                    image = Some(img);
                                    (200, Value::Null)
                                }
                                Err(e) => e,
                            }
                        }
                        _ => self.route(app, &peer_s, &method, &url, &buf),
                    }
                }
            }
        };
        if status >= 400 {
            // Every refusal, unauthenticated ones included. The query may
            // carry a lease, so only the path is written.
            let path = req.url().split('?').next().unwrap_or("");
            let pane = path.trim_matches('/').split('/').nth(1).unwrap_or("");
            let code = body.get("error").and_then(|v| v.as_str()).unwrap_or("");
            let detail = format!("{code} {} {path}", req.method().as_str());
            self.log(&peer_s, pane, "refused", &detail);
        }
        let (data, mime) = match image {
            Some((data, mime)) => (data, mime),
            None => (
                serde_json::to_vec(&body).unwrap_or_default(),
                "application/json",
            ),
        };
        let resp = tiny_http::Response::from_data(data)
            .with_status_code(status)
            .with_header(tiny_http::Header::from_bytes("Content-Type", mime).unwrap())
            .with_header(
                tiny_http::Header::from_bytes("X-Content-Type-Options", "nosniff").unwrap(),
            )
            .with_header(tiny_http::Header::from_bytes("Cache-Control", "no-store").unwrap());
        let _ = req.respond(resp);
    }

    fn check_request(
        &self,
        req: &tiny_http::Request,
        peer: Option<IpAddr>,
    ) -> Result<(), (u16, Value)> {
        let c = self.config.lock().clone();
        let Some(peer) = peer.filter(|p| is_tailnet(*p)) else {
            return Err((403, json!({"error": "not_tailnet"})));
        };
        if !c.allowed_peers.is_empty()
            && !c
                .allowed_peers
                .iter()
                .any(|a| a.parse::<IpAddr>().ok() == Some(peer))
        {
            return Err((403, json!({"error": "peer_not_allowed"})));
        }
        let header = |name: &str| {
            req.headers()
                .iter()
                .find(|h| h.field.as_str().as_str().eq_ignore_ascii_case(name))
                .map(|h| h.value.as_str().to_string())
        };
        // Browsers send Origin; a page in a browser on the tailnet must not
        // be able to drive the panes.
        if header("Origin").is_some() {
            return Err((403, json!({"error": "browser_requests_refused"})));
        }
        let token = header("Authorization")
            .and_then(|v| v.strip_prefix("Bearer ").map(|t| t.trim().to_string()));
        match (token, c.token_hash) {
            (Some(t), Some(h)) if same_secret(&hash_token(&t), &h) => Ok(()),
            _ => Err((401, json!({"error": "unauthorized"}))),
        }
    }

    fn route(
        self: &Arc<Self>,
        app: &AppHandle,
        peer: &str,
        method: &str,
        url: &str,
        body: &[u8],
    ) -> (u16, Value) {
        let (path, query) = url.split_once('?').unwrap_or((url, ""));
        let parts: Vec<&str> = path.trim_matches('/').split('/').collect();
        let body: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
        let lease = body
            .get("lease")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        match (method, parts.as_slice()) {
            ("GET", ["sessions"]) => (200, self.sessions(app)),
            ("POST", ["sessions", target, "messages"]) => {
                self.http_send_message(app, peer, target, &body)
            }
            ("GET", ["sessions", target, "messages"]) => {
                self.http_list_messages(app, target, query)
            }
            ("POST", ["sessions", target, "messages", "ack"]) => {
                self.http_ack_messages(app, peer, target, None, &body)
            }
            ("POST", ["sessions", target, "messages", msg_id, "ack"]) => {
                self.http_ack_messages(app, peer, target, Some(msg_id), &body)
            }
            ("GET", ["messages", msg_id]) => self.http_get_message(msg_id),
            ("POST", ["sessions", pane, "lock"]) => {
                let pane = self.resolve_pane_arg(app, pane);
                self.acquire(app, peer, &pane)
            }
            ("POST", ["sessions", pane, "lock", "heartbeat"]) => {
                let pane = self.resolve_pane_arg(app, pane);
                match self.locks.lock().renew(&pane, &lease, now_ms()) {
                    Ok(exp) => (200, json!({"expiresAt": exp})),
                    Err(_) => (409, json!({"error": "bad_lease"})),
                }
            }
            ("DELETE", ["sessions", pane, "lock"]) => {
                let pane = self.resolve_pane_arg(app, pane);
                let lease = if lease.is_empty() {
                    query_param(query, "lease")
                } else {
                    lease
                };
                match self.locks.lock().release(&pane, &lease, now_ms()) {
                    Ok(()) => {
                        self.record(app, peer, &pane, "released", "");
                        self.kick_delivery();
                        (200, json!({"ok": true}))
                    }
                    Err(_) => (409, json!({"error": "bad_lease"})),
                }
            }
            ("POST", ["sessions", pane, "input"]) => {
                let pane = self.resolve_pane_arg(app, pane);
                self.input(app, peer, &pane, &lease, &body)
            }
            ("GET", ["sessions", pane, "screen"]) => {
                let pane = self.resolve_pane_arg(app, pane);
                if let Err(e) = self.may_read(app, &pane) {
                    return e;
                }
                match self.screen(app, &pane) {
                    Some(text) => (200, json!({"paneId": pane, "text": text})),
                    None => (503, json!({"error": "screen_unavailable"})),
                }
            }
            ("GET", ["sessions", pane, "media"]) => {
                let pane = self.resolve_pane_arg(app, pane);
                self.media_list(app, &pane)
            }
            ("GET", ["sessions", pane, "output"]) => {
                let pane = self.resolve_pane_arg(app, pane);
                if let Err(e) = self.may_read(app, &pane) {
                    return e;
                }
                let since: u64 = query_param(query, "since").parse().unwrap_or(0);
                let Some(state) = app.try_state::<AppState>() else {
                    return (503, json!({"error": "not_ready"}));
                };
                match state.pty.read_since(&pane, since, 1024 * 1024) {
                    Some((data, start, end)) => (
                        200,
                        json!({"start": start, "end": end, "truncated": start > since, "data": encode_b64(&data)}),
                    ),
                    None => (404, json!({"error": "unknown_pane"})),
                }
            }
            _ => (404, json!({"error": "not_found"})),
        }
    }

    /// The media panel of the pane's project. Files linked in either pane
    /// are listed under the top pane, like in the panel.
    fn media_key(pane: &str) -> String {
        let project = pane.rsplit_once(':').map(|(p, _)| p).unwrap_or(pane);
        format!("{project}:claude")
    }

    fn media_list(&self, app: &AppHandle, pane: &str) -> (u16, Value) {
        if let Err(e) = self.may_read(app, pane) {
            return e;
        }
        let Some(state) = app.try_state::<AppState>() else {
            return (503, json!({"error": "not_ready"}));
        };
        let key = Self::media_key(pane);
        let items = {
            let images = state.images.lock();
            // After a restart the list is rebuilt from the saved session,
            // as when the panel opens; the client can ask again.
            if !images.has_session(&key)
                && let Some(id) = state
                    .sessions
                    .lock()
                    .map
                    .get(&key)
                    .and_then(|e| e.session_id.clone())
            {
                state.image_scans.request(&key, &id);
            }
            images.items(&key)
        };
        let list: Vec<Value> = items
            .iter()
            .map(|i| {
                json!({
                    "id": i.id,
                    "kind": i.kind,
                    "name": i.name,
                    "path": i.path,
                    "size": i.size,
                    "modified": i.modified,
                    "foundAt": i.found_at,
                })
            })
            .collect();
        (200, json!({"paneId": pane, "items": list}))
    }

    /// An image from the pane's media list, whole or as a thumbnail. Only
    /// ids in that list resolve, and only images are served.
    fn media_file(
        &self,
        app: &AppHandle,
        pane: &str,
        id: &str,
        thumb: bool,
    ) -> Result<(Vec<u8>, &'static str), (u16, Value)> {
        self.may_read(app, pane)?;
        let Some(state) = app.try_state::<AppState>() else {
            return Err((503, json!({"error": "not_ready"})));
        };
        let item = state
            .images
            .lock()
            .items(&Self::media_key(pane))
            .into_iter()
            .find(|i| i.id == id)
            .ok_or((404, json!({"error": "unknown_media"})))?;
        if item.kind != "image" {
            return Err((415, json!({"error": "not_an_image"})));
        }
        let path = state
            .images
            .lock()
            .file(&item.id)
            .ok_or((404, json!({"error": "unknown_media"})))?;
        crate::image_bytes(&state, id, &path, thumb).ok_or((404, json!({"error": "unreadable"})))
    }

    /// Screen and output: only an allowed pane, and only while an AI CLI
    /// runs in it (not a plain shell).
    fn may_read(&self, app: &AppHandle, pane: &str) -> Result<(), (u16, Value)> {
        if !self.allowed(pane) {
            return Err((403, json!({"error": "pane_not_allowed"})));
        }
        if self.ai_in_pane(app, pane).is_none() {
            return Err((409, json!({"error": "ai_not_running"})));
        }
        Ok(())
    }

    fn allowed(&self, pane: &str) -> bool {
        self.config.lock().allowed_panes.iter().any(|p| p == pane)
    }

    fn sessions(&self, app: &AppHandle) -> Value {
        let Some(state) = app.try_state::<AppState>() else {
            return json!({"sessions": []});
        };
        let projects: Value =
            load_json(&state.data_dir.join("projects.json")).unwrap_or(Value::Null);
        // { "version": n, "projects": [...] }; older files were a bare list.
        let list = projects.get("projects").unwrap_or(&projects);
        let names: HashMap<String, String> = list
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|p| {
                        Some((
                            p.get("id")?.as_str()?.to_string(),
                            p.get("name")?.as_str()?.to_string(),
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let allowed = self.config.lock().allowed_panes.clone();
        let project_entries = projects_from_value(&projects);
        {
            let mut store = self.messages.lock();
            let _ = store.expire_stale(now_ms());
            store.rebind_recreated_projects(&project_entries);
        }
        let mut panes = state.pty.alive_panes();
        panes.sort();
        let now = now_ms();
        let list: Vec<Value> = panes
            .iter()
            .map(|pane| {
                let (project, role) = pane.rsplit_once(':').unwrap_or((pane.as_str(), ""));
                let st = self.status.lock().get(pane).cloned().unwrap_or_default();
                let ok = allowed.contains(pane);
                // Panes the user didn't allow show only that they exist.
                let ai = if ok {
                    self.ai_in_pane(app, pane)
                } else {
                    None
                };
                let status = ai.and_then(|a| effective_status(&st, a)).map(str::to_string);
                let last_message = if ai.is_some() && st.agent.as_deref() == ai {
                    st.last_message.clone()
                } else {
                    None
                };
                let (queued_messages, unread_messages) = if ok {
                    let store = self.messages.lock();
                    (
                        Some(store.queued_count(pane)),
                        Some(store.unread_count(pane)),
                    )
                } else {
                    (None, None)
                };
                json!({
                    "paneId": pane,
                    "project": names.get(project).cloned().unwrap_or_default(),
                    "role": if role == "claude" { "top" } else { "bottom" },
                    "allowed": ok,
                    "ai": ai,
                    "status": status,
                    "lastMessage": last_message,
                    "queuedMessages": queued_messages,
                    "unreadMessages": unread_messages,
                    "lock": self.locks.lock().state(pane, now),
                })
            })
            .collect();

        // Surface projects (including closed/offline ones!) that have queued
        // messages waiting in their project inbox so external monitors can see
        // undelivered messages even before a session is opened.
        let mut queued_inboxes = Vec::new();
        for p in &project_entries {
            let top_pane = format!("{}:claude", p.id);
            let (queued, unread) = {
                let store = self.messages.lock();
                (store.queued_count(&top_pane), store.unread_count(&top_pane))
            };
            if queued == 0 {
                continue;
            }
            let open = panes.contains(&top_pane);
            let ok = allowed.contains(&top_pane);
            let (ai, status) = if ok && open {
                let (a, s) = self.pane_ai_and_status(app, &top_pane);
                (a, Some(s))
            } else if ok {
                (None, Some("offline".to_string()))
            } else {
                (None, None)
            };
            queued_inboxes.push(json!({
                "project": p.name,
                "paneId": top_pane,
                "open": open,
                "allowed": ok,
                "ai": ai,
                "status": status,
                "queuedMessages": queued,
                "unreadMessages": unread,
            }));
        }

        json!({
            "sessions": list,
            "queuedInboxes": queued_inboxes,
        })
    }

    fn acquire(&self, app: &AppHandle, peer: &str, pane: &str) -> (u16, Value) {
        if !self.allowed(pane) {
            return (403, json!({"error": "pane_not_allowed"}));
        }
        if self.ai_in_pane(app, pane).is_none() {
            return (409, json!({"error": "ai_not_running"}));
        }
        match self.locks.lock().acquire(pane, now_ms()) {
            Ok((lease, exp)) => {
                self.record(app, peer, pane, "acquired", "");
                (200, json!({"lease": lease, "expiresAt": exp}))
            }
            Err(LockError::UserHolds) => (409, json!({"error": "user_holds"})),
            Err(_) => (409, json!({"error": "already_locked"})),
        }
    }

    /// Checks everything that must hold right before bytes go to the pane.
    /// Returns the running AI name ("claude", "agy" or "codex").
    fn may_write(&self, app: &AppHandle, pane: &str, lease: &str) -> Result<&'static str, (u16, Value)> {
        if !self.allowed(pane) {
            return Err((403, json!({"error": "pane_not_allowed"})));
        }
        if self.locks.lock().check(pane, lease, now_ms()).is_err() {
            return Err((409, json!({"error": "bad_lease"})));
        }
        let Some(ai) = self.ai_in_pane(app, pane) else {
            self.locks.lock().revoke(pane, now_ms());
            return Err((409, json!({"error": "ai_not_running"})));
        };
        self.status_allows(pane, ai)
            .map(|()| ai)
            .map_err(|e| (409, json!({"error": e})))
    }

    fn input(
        &self,
        app: &AppHandle,
        peer: &str,
        pane: &str,
        lease: &str,
        body: &Value,
    ) -> (u16, Value) {
        match self.try_input(app, peer, pane, lease, body) {
            Ok(r) | Err(r) => r,
        }
    }

    fn try_input(
        &self,
        app: &AppHandle,
        peer: &str,
        pane: &str,
        lease: &str,
        body: &Value,
    ) -> Result<(u16, Value), (u16, Value)> {
        let _one = self.input_gate.lock();
        let text = body.get("text").and_then(|v| v.as_str());
        let enter = body.get("enter").and_then(|v| v.as_bool()).unwrap_or(false);
        let keys: Vec<&str> = body
            .get("keys")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|k| k.as_str()).collect())
            .unwrap_or_default();
        let bad = |e: InputError| (400, json!({"error": e.code()}));
        if text.is_none() && keys.is_empty() {
            return Err(bad(InputError::Empty));
        }
        if let Some(t) = text {
            if t.is_empty() && !enter {
                return Err(bad(InputError::Empty));
            }
            check_text(t).map_err(bad)?;
        }
        let mut key_data: Vec<&'static [u8]> = Vec::new();
        for k in &keys {
            match key_bytes(k) {
                Ok(b) => key_data.push(b),
                Err(e) => return Err(bad(e)),
            }
        }
        let ai = self.may_write(app, pane, lease)?;
        let Some(state) = app.try_state::<AppState>() else {
            return Err((503, json!({"error": "not_ready"})));
        };
        let write = |b: &[u8]| {
            state
                .pty
                .write(pane, b)
                .map_err(|e| (500, json!({"error": e})))
        };
        let sent_len = if let Some(t) = text.filter(|t| !t.is_empty()) {
            let bytes = text_bytes(t);
            write(&bytes)?;
            bytes.len()
        } else {
            0
        };
        if enter {
            let delay = enter_delay(ai, sent_len);
            if !delay.is_zero() {
                std::thread::sleep(delay);
                // The user may have taken the pane back, or the AI may have
                // changed state, during the pause.
                self.may_write(app, pane, lease)?;
            }
            write(b"\r")?;
        }
        for k in &key_data {
            write(k)?;
            if *k == b"\x1b" {
                self.interrupted(pane);
            }
        }
        let renewed = self.locks.lock().renew(pane, lease, now_ms()).ok();
        let detail = match text {
            Some(t) => format!("{t}{}", if enter { " ⏎" } else { "" }),
            None => format!("keys: {}", keys.join(",")),
        };
        self.record(app, peer, pane, "input", &detail);
        Ok((200, json!({"ok": true, "expiresAt": renewed})))
    }

    // ---- session-to-session messaging (HTTP + local Named Pipe RPC) ----

    fn load_projects(&self) -> Vec<ProjectEntry> {
        let doc: Value = load_json(&self.data_dir.join("projects.json")).unwrap_or(Value::Null);
        projects_from_value(&doc)
    }

    fn alive_panes(app: &AppHandle) -> Vec<String> {
        app.try_state::<AppState>()
            .map(|s| s.pty.alive_panes())
            .unwrap_or_default()
    }

    fn resolve_session_target(
        &self,
        app: &AppHandle,
        raw: &str,
    ) -> Result<ResolvedTarget, ResolveError> {
        let projects = self.load_projects();
        let alive = Self::alive_panes(app);
        resolve_target(&projects, &alive, raw)
    }

    /// Resolves a URL path `{pane}` segment: percent-decodes it and maps a
    /// project name to its `<uuid>:claude` pane while preserving raw `paneId`s.
    fn resolve_pane_arg(&self, app: &AppHandle, raw: &str) -> String {
        let decoded = percent_decode(raw);
        self.resolve_session_target(app, &decoded)
            .map(|r| r.pane_id)
            .unwrap_or(decoded)
    }

    fn pane_ai_and_status(&self, app: &AppHandle, pane_id: &str) -> (Option<&'static str>, String) {
        let ai = self.ai_in_pane(app, pane_id);
        let st = self.status.lock().get(pane_id).cloned().unwrap_or_default();
        let status = ai
            .and_then(|a| effective_status(&st, a))
            .unwrap_or("offline")
            .to_string();
        (ai, status)
    }

    fn http_resolve_allowed(
        &self,
        app: &AppHandle,
        raw_target: &str,
    ) -> Result<ResolvedTarget, (u16, Value)> {
        let decoded = percent_decode(raw_target);
        let resolved = self.resolve_session_target(app, &decoded).map_err(|e| {
            let code = match e {
                ResolveError::UnknownSession => 404,
                ResolveError::AmbiguousTarget => 409,
            };
            (code, json!({ "error": e.code() }))
        })?;
        if !self.allowed(&resolved.pane_id) {
            return Err((403, json!({ "error": "pane_not_allowed" })));
        }
        Ok(resolved)
    }

    fn http_send_message(
        &self,
        app: &AppHandle,
        peer: &str,
        raw_target: &str,
        body: &Value,
    ) -> (u16, Value) {
        let resolved = match self.http_resolve_allowed(app, raw_target) {
            Ok(r) => r,
            Err(e) => return e,
        };
        let text = body
            .get("text")
            .or_else(|| body.get("message"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if let Err(code) = check_message_text(text) {
            return (400, json!({ "error": code }));
        }
        let projects = self.load_projects();
        let explicit_from = body.get("from").and_then(|v| v.as_str());
        let fallback_name = {
            let c = self.config.lock();
            if c.client_name.trim().is_empty() {
                "remote".to_string()
            } else {
                c.client_name.clone()
            }
        };
        let (from, from_pane) = resolve_sender(&projects, None, explicit_from, &fallback_name);
        let to_label = resolved
            .project_name
            .clone()
            .unwrap_or_else(|| resolved.pane_id.clone());
        let now = now_ms();
        let (msg, queued_total) = {
            let mut store = self.messages.lock();
            store.rebind_recreated_projects(&projects);
            let msg = match store.enqueue(
                to_label.clone(),
                resolved.pane_id.clone(),
                from.clone(),
                from_pane,
                text.to_string(),
                true,
                now,
            ) {
                Ok(m) => m,
                Err(code) => return (429, json!({ "error": code })),
            };
            let q = store.queued_count(&resolved.pane_id);
            (msg, q)
        };
        let (ai, recipient_status) = self.pane_ai_and_status(app, &resolved.pane_id);
        let lock_free = self.locks.lock().state(&resolved.pane_id, now) == LockState::Free;
        let (delivery_state, notice) = classify_delivery_state(
            &to_label,
            &msg.id,
            ai,
            &recipient_status,
            lock_free,
            queued_total.saturating_sub(1),
        );
        self.touch_message_usage(app, msg.from_pane.as_deref(), &resolved.pane_id, now);
        self.record(
            app,
            peer,
            &resolved.pane_id,
            "message_queued",
            &format!("from {from} ({}, {delivery_state})", msg.id),
        );
        self.kick_delivery();
        (
            200,
            json!({
                "ok": true,
                "message": msg,
                "deliveryState": delivery_state,
                "notice": notice,
                "recipientAi": ai,
                "recipientStatus": recipient_status,
                "queuedCount": queued_total,
            }),
        )
    }

    fn http_list_messages(&self, app: &AppHandle, raw_target: &str, query: &str) -> (u16, Value) {
        let resolved = match self.http_resolve_allowed(app, raw_target) {
            Ok(r) => r,
            Err(e) => return e,
        };
        let projects = self.load_projects();
        let unread_flag = matches!(
            query_param(query, "unread").to_ascii_lowercase().as_str(),
            "1" | "true" | "yes"
        );
        let status_q = query_param(query, "status");
        let filter = if unread_flag {
            MessageFilter::Unread
        } else {
            MessageFilter::parse_or(
                (!status_q.is_empty()).then_some(status_q.as_str()),
                MessageFilter::All,
            )
        };
        let (unread, list) = {
            let mut store = self.messages.lock();
            let _ = store.expire_stale(now_ms());
            store.rebind_recreated_projects(&projects);
            store.list_for_target(&resolved.pane_id, filter)
        };
        (
            200,
            json!({
                "paneId": resolved.pane_id,
                "project": resolved.project_name,
                "unreadCount": unread,
                "messages": list,
            }),
        )
    }

    fn http_ack_messages(
        &self,
        app: &AppHandle,
        peer: &str,
        raw_target: &str,
        path_msg_id: Option<&str>,
        body: &Value,
    ) -> (u16, Value) {
        let resolved = match self.http_resolve_allowed(app, raw_target) {
            Ok(r) => r,
            Err(e) => return e,
        };
        let projects = self.load_projects();
        let all = body.get("all").and_then(|v| v.as_bool()).unwrap_or(false);
        let id = path_msg_id
            .map(percent_decode)
            .or_else(|| body.get("id").and_then(|v| v.as_str()).map(str::to_string));

        if all && id.is_none() {
            let count = {
                let mut store = self.messages.lock();
                store.rebind_recreated_projects(&projects);
                store.ack_all_delivered(&resolved.pane_id, now_ms())
            };
            if count > 0 {
                self.record(
                    app,
                    peer,
                    &resolved.pane_id,
                    "message_acked",
                    &format!("{count} delivered"),
                );
            }
            return (200, json!({ "ok": true, "ackedCount": count }));
        }

        let Some(msg_id) = id.filter(|s| !s.trim().is_empty()) else {
            return (400, json!({ "error": "missing_message_id" }));
        };
        let res = {
            let mut store = self.messages.lock();
            store.rebind_recreated_projects(&projects);
            store.ack_one(&msg_id, Some(&resolved.pane_id), now_ms())
        };
        match res {
            Ok(msg) => {
                self.record(app, peer, &resolved.pane_id, "message_acked", &msg.id);
                (200, json!({ "ok": true, "message": msg }))
            }
            Err(code) => (404, json!({ "error": code })),
        }
    }

    fn http_get_message(&self, raw_id: &str) -> (u16, Value) {
        let id = percent_decode(raw_id);
        let projects = self.load_projects();
        let msg = {
            let mut store = self.messages.lock();
            let _ = store.expire_stale(now_ms());
            store.rebind_recreated_projects(&projects);
            store.get(&id)
        };
        let Some(msg) = msg else {
            return (404, json!({ "error": "unknown_message" }));
        };
        if !self.allowed(&msg.to_pane) {
            return (403, json!({ "error": "pane_not_allowed" }));
        }
        (200, json!({ "message": msg }))
    }

    fn handle_rpc(&self, app: &AppHandle, req: RpcRequest) -> RpcResponse {
        let projects = self.load_projects();
        let alive = Self::alive_panes(app);
        let now = now_ms();
        match req {
            RpcRequest::ListSessions {
                caller_pane,
                caller_cwd,
            } => {
                {
                    let mut store = self.messages.lock();
                    let _ = store.expire_stale(now);
                    store.rebind_recreated_projects(&projects);
                }
                let (_, inferred_pane) = resolve_sender_with_cwd(
                    &projects,
                    caller_pane.as_deref(),
                    caller_cwd.as_deref(),
                    None,
                    "",
                );
                let effective_caller = caller_pane.or(inferred_pane);
                let caller_proj = effective_caller
                    .as_deref()
                    .map(|p| p.rsplit_once(':').map(|(id, _)| id).unwrap_or(p));
                let mut sessions = Vec::new();
                for p in &projects {
                    let top_pane = format!("{}:claude", p.id);
                    let open = alive.contains(&top_pane);
                    let (ai, status) = if open {
                        self.pane_ai_and_status(app, &top_pane)
                    } else {
                        (None, "offline".to_string())
                    };
                    let (queued, unread) = {
                        let store = self.messages.lock();
                        (store.queued_count(&top_pane), store.unread_count(&top_pane))
                    };
                    let is_self = caller_proj == Some(p.id.as_str());
                    sessions.push(json!({
                        "project": p.name,
                        "paneId": top_pane,
                        "open": open,
                        "ai": ai,
                        "status": status,
                        "queuedMessages": queued,
                        "unreadMessages": unread,
                        "isSelf": is_self,
                    }));
                }
                let self_name = caller_proj
                    .and_then(|id| projects.iter().find(|p| p.id == id))
                    .map(|p| p.name.clone());
                RpcResponse::ok(json!({
                    "self": self_name,
                    "selfPaneId": effective_caller,
                    "sessions": sessions,
                }))
            }
            RpcRequest::SendMessage {
                caller_pane,
                caller_cwd,
                to,
                text,
                from,
            } => {
                if let Err(code) = check_message_text(&text) {
                    return RpcResponse::err(code);
                }
                let resolved = match resolve_target(&projects, &alive, &to) {
                    Ok(r) => r,
                    Err(e) => return RpcResponse::err(e.code()),
                };
                let (sender, from_pane) = resolve_sender_with_cwd(
                    &projects,
                    caller_pane.as_deref(),
                    caller_cwd.as_deref(),
                    from.as_deref(),
                    "local",
                );
                let to_label = resolved
                    .project_name
                    .clone()
                    .unwrap_or_else(|| resolved.pane_id.clone());
                let (msg, queued_total) = {
                    let mut store = self.messages.lock();
                    store.rebind_recreated_projects(&projects);
                    let msg = match store.enqueue(
                        to_label.clone(),
                        resolved.pane_id.clone(),
                        sender.clone(),
                        from_pane,
                        text,
                        false,
                        now,
                    ) {
                        Ok(m) => m,
                        Err(code) => return RpcResponse::err(code),
                    };
                    let q = store.queued_count(&resolved.pane_id);
                    (msg, q)
                };
                let (ai, recipient_status) = self.pane_ai_and_status(app, &resolved.pane_id);
                let lock_free = self.locks.lock().state(&resolved.pane_id, now) == LockState::Free;
                let (delivery_state, notice) = classify_delivery_state(
                    &to_label,
                    &msg.id,
                    ai,
                    &recipient_status,
                    lock_free,
                    queued_total.saturating_sub(1),
                );
                self.touch_message_usage(app, msg.from_pane.as_deref(), &resolved.pane_id, now);
                self.record(
                    app,
                    "local",
                    &resolved.pane_id,
                    "message_queued",
                    &format!("from {sender} ({}, {delivery_state})", msg.id),
                );
                self.kick_delivery();
                RpcResponse::ok(json!({
                    "ok": true,
                    "message": msg,
                    "deliveryState": delivery_state,
                    "notice": notice,
                    "recipientAi": ai,
                    "recipientStatus": recipient_status,
                    "queuedCount": queued_total,
                }))
            }
            RpcRequest::ListMessages {
                caller_pane,
                caller_cwd,
                target,
                status,
                sent_by_me,
            } => {
                if sent_by_me {
                    let (sender_name, sender_pane) = resolve_sender_with_cwd(
                        &projects,
                        caller_pane.as_deref(),
                        caller_cwd.as_deref(),
                        target.as_deref(),
                        "",
                    );
                    if sender_name == "external" && sender_pane.is_none() {
                        return RpcResponse::err("missing_caller_session");
                    }
                    let filter = MessageFilter::parse_or(status.as_deref(), MessageFilter::All);
                    let list = {
                        let mut store = self.messages.lock();
                        let _ = store.expire_stale(now);
                        store.rebind_recreated_projects(&projects);
                        store.list_sent_by(&sender_name, sender_pane.as_deref(), filter)
                    };
                    return RpcResponse::ok(json!({
                        "from": sender_name,
                        "count": list.len(),
                        "messages": list,
                    }));
                }

                let (_, inferred_pane) = resolve_sender_with_cwd(
                    &projects,
                    caller_pane.as_deref(),
                    caller_cwd.as_deref(),
                    None,
                    "",
                );
                let effective_caller = caller_pane.or(inferred_pane);
                let Some(raw_target) = target
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| {
                        // Default to the caller's project top pane (`:claude`) so
                        // `tc-msg inbox` in the bottom shell sees project messages too.
                        effective_caller.map(|p| {
                            let proj = p.rsplit_once(':').map(|(id, _)| id).unwrap_or(&p);
                            format!("{proj}:claude")
                        })
                    })
                else {
                    return RpcResponse::err("missing_target_session");
                };
                let resolved = match resolve_target(&projects, &alive, &raw_target) {
                    Ok(r) => r,
                    Err(e) => return RpcResponse::err(e.code()),
                };
                let filter = MessageFilter::parse_or(status.as_deref(), MessageFilter::Unread);
                let (queued, unread, list) = {
                    let mut store = self.messages.lock();
                    let _ = store.expire_stale(now);
                    store.rebind_recreated_projects(&projects);
                    let q = store.queued_count(&resolved.pane_id);
                    let (u, l) = store.list_for_target(&resolved.pane_id, filter);
                    (q, u, l)
                };
                RpcResponse::ok(json!({
                    "project": resolved.project_name,
                    "paneId": resolved.pane_id,
                    "queuedCount": queued,
                    "unreadCount": unread,
                    "messages": list,
                }))
            }
            RpcRequest::GetMessage { id, .. } => {
                let msg = {
                    let mut store = self.messages.lock();
                    let _ = store.expire_stale(now);
                    store.rebind_recreated_projects(&projects);
                    store.get(id.trim())
                };
                match msg {
                    Some(m) => RpcResponse::ok(json!({ "message": m })),
                    None => RpcResponse::err("unknown_message"),
                }
            }
            RpcRequest::AckMessage {
                caller_pane,
                caller_cwd,
                target,
                id,
                all,
            } => {
                let (_, inferred_pane) = resolve_sender_with_cwd(
                    &projects,
                    caller_pane.as_deref(),
                    caller_cwd.as_deref(),
                    None,
                    "",
                );
                let effective_caller = caller_pane.or(inferred_pane);
                if all && id.is_none() {
                    let Some(raw_target) = target
                        .filter(|s| !s.trim().is_empty())
                        .or_else(|| {
                            effective_caller.map(|p| {
                                let proj = p.rsplit_once(':').map(|(id, _)| id).unwrap_or(&p);
                                format!("{proj}:claude")
                            })
                        })
                    else {
                        return RpcResponse::err("missing_target_session");
                    };
                    let resolved = match resolve_target(&projects, &alive, &raw_target) {
                        Ok(r) => r,
                        Err(e) => return RpcResponse::err(e.code()),
                    };
                    let count = {
                        let mut store = self.messages.lock();
                        store.rebind_recreated_projects(&projects);
                        store.ack_all_delivered(&resolved.pane_id, now_ms())
                    };
                    if count > 0 {
                        self.record(
                            app,
                            "local",
                            &resolved.pane_id,
                            "message_acked",
                            &format!("{count} delivered"),
                        );
                    }
                    return RpcResponse::ok(json!({
                        "ok": true,
                        "ackedCount": count,
                        "paneId": resolved.pane_id,
                    }));
                }

                let Some(msg_id) = id.filter(|s| !s.trim().is_empty()) else {
                    return RpcResponse::err("missing_message_id");
                };
                let expected_pane = match target.filter(|s| !s.trim().is_empty()) {
                    Some(raw) => match resolve_target(&projects, &alive, &raw) {
                        Ok(r) => Some(r.pane_id),
                        Err(e) => return RpcResponse::err(e.code()),
                    },
                    None => None,
                };
                let res = {
                    let mut store = self.messages.lock();
                    store.rebind_recreated_projects(&projects);
                    store.ack_one(msg_id.trim(), expected_pane.as_deref(), now_ms())
                };
                match res {
                    Ok(msg) => {
                        self.record(app, "local", &msg.to_pane, "message_acked", &msg.id);
                        RpcResponse::ok(json!({ "ok": true, "message": msg }))
                    }
                    Err(code) => RpcResponse::err(code),
                }
            }
        }
    }

    /// Delivers the oldest queued message for each pane that is currently free
    /// (`LockState::Free`) and waiting at a prompt (`idle` or `done`).
    fn deliver_ready_messages(&self, app: &AppHandle) {
        let Some(state) = app.try_state::<AppState>() else {
            return;
        };
        let projects = self.load_projects();
        let (stale, heads) = {
            let mut store = self.messages.lock();
            let stale = store.expire_stale(now_ms());
            store.rebind_recreated_projects(&projects);
            (stale, store.queued_heads())
        };
        if !stale.is_empty() {
            for m in &stale {
                self.log(
                    "app",
                    &m.to_pane,
                    "message_expired",
                    &format!("from {} ({})", m.from, m.id),
                );
            }
            self.changed(app);
        }
        if heads.is_empty() {
            return;
        }

        for candidate in heads {
            if self.closing.load(Ordering::SeqCst) {
                return;
            }
            if candidate.via_remote && !self.allowed(&candidate.to_pane) {
                continue;
            }
            if self.ai_in_pane(app, &candidate.to_pane).is_none() {
                continue;
            }
            if self.locks.lock().state(&candidate.to_pane, now_ms()) != LockState::Free {
                continue;
            }

            let _one = self.input_gate.lock();
            let Some(fresh) = self
                .messages
                .lock()
                .get(&candidate.id)
                .filter(|m| m.status == MessageStatus::Queued)
            else {
                continue;
            };
            if fresh.via_remote && !self.allowed(&fresh.to_pane) {
                continue;
            }
            let Some(ai) = self.ai_in_pane(app, &fresh.to_pane) else {
                continue;
            };
            let st = self
                .status
                .lock()
                .get(&fresh.to_pane)
                .cloned()
                .unwrap_or_default();
            if !matches!(effective_status(&st, ai), Some("idle" | "done")) {
                continue;
            }
            let now = now_ms();
            if !self
                .messages
                .lock()
                .can_deliver_to_pane(&fresh.to_pane, st.updated_at, now)
            {
                continue;
            }

            // Hold a transient lease across paste + enter_delay + Enter so
            // neither user keystrokes nor an external /lock can interleave.
            let Ok((lease, _)) = self.locks.lock().acquire(&fresh.to_pane, now) else {
                continue;
            };

            let envelope = format_envelope(&fresh);
            let bytes = text_bytes(&envelope);
            if state.pty.write(&fresh.to_pane, &bytes).is_err() {
                let _ = self.locks.lock().release(&fresh.to_pane, &lease, now_ms());
                continue;
            }

            let delay = enter_delay(ai, bytes.len());
            if !delay.is_zero() {
                std::thread::sleep(delay);
            }

            // If the user explicitly reclaimed the pane or the AI exited
            // during `enter_delay`, abort before sending Enter.
            let still_ours = self
                .locks
                .lock()
                .check(&fresh.to_pane, &lease, now_ms())
                .is_ok();
            if !still_ours || self.ai_in_pane(app, &fresh.to_pane).is_none() {
                let _ = self.locks.lock().release(&fresh.to_pane, &lease, now_ms());
                continue;
            }

            let sent = state.pty.write(&fresh.to_pane, b"\r").is_ok();
            let _ = self.locks.lock().release(&fresh.to_pane, &lease, now_ms());
            if !sent {
                continue;
            }

            if let Some(delivered) =
                self.messages
                    .lock()
                    .mark_delivered(&fresh.id, &fresh.to_pane, now_ms())
            {
                let peer = if delivered.via_remote {
                    "remote-msg"
                } else {
                    "local-msg"
                };
                self.touch_message_usage(
                    app,
                    delivered.from_pane.as_deref(),
                    &delivered.to_pane,
                    now_ms(),
                );
                self.record(
                    app,
                    peer,
                    &delivered.to_pane,
                    "message_delivered",
                    &format!("from {} ({})", delivered.from, delivered.id),
                );
            }
        }
    }
}

fn query_param(query: &str, key: &str) -> String {
    query
        .split('&')
        .filter_map(|kv| kv.split_once('='))
        .find(|(k, _)| *k == key)
        .map(|(_, v)| v.to_string())
        .unwrap_or_default()
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn encode_b64(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16
            | (*c.get(1).unwrap_or(&0) as u32) << 8
            | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= c.len() {
                out.push(B64[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn decode_b64(s: &str) -> Option<String> {
    let mut bits: u32 = 0;
    let mut n = 0;
    let mut out = Vec::new();
    for c in s.bytes() {
        if c == b'=' {
            break;
        }
        let v = B64.iter().position(|b| *b == c)? as u32;
        bits = bits << 6 | v;
        n += 6;
        if n >= 8 {
            n -= 8;
            out.push((bits >> n) as u8);
            bits &= (1 << n) - 1;
        }
    }
    String::from_utf8(out)
        .ok()
        .map(|m| m.chars().take(MAX_MESSAGE_CHARS).collect())
}

/// Effective status for `ai` running in a pane.
///
/// Unlike Claude Code (which fires a SessionStart hook on launch), Antigravity
/// CLI and Codex CLI only emit OSC 7501 once a turn starts. When `agy.exe` or
/// `codex.exe` is already running in the pane before any OSC 7501 from it has
/// arrived (or right after switching a pane from another agent), treat it as
/// `idle`. Once it reports a status (including `needs_permission` or `exited`),
/// honour it.
fn effective_status<'a>(st: &'a PaneStatus, ai: &str) -> Option<&'a str> {
    if st.agent.as_deref() == Some(ai) {
        st.status.as_deref()
    } else if matches!(ai, "agy" | "codex") {
        Some("idle")
    } else {
        None
    }
}

/// How long to wait between writing `sent_len` bytes of text and sending the
/// trailing Enter (`\r`), so the AI CLI doesn't absorb Enter into the paste.
fn enter_delay(ai: &str, sent_len: usize) -> Duration {
    if sent_len == 0 {
        return Duration::ZERO;
    }
    let base = if ai == "codex" {
        CODEX_ENTER_DELAY
    } else {
        ENTER_DELAY
    };
    let extra = Duration::from_millis((sent_len / 512) as u64 * 50);
    (base + extra).min(MAX_ENTER_DELAY)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tailnet_ranges() {
        assert!(is_tailnet("100.64.0.1".parse().unwrap()));
        assert!(is_tailnet("100.127.255.254".parse().unwrap()));
        assert!(!is_tailnet("100.128.0.1".parse().unwrap()));
        assert!(!is_tailnet("100.63.0.1".parse().unwrap()));
        assert!(!is_tailnet("192.168.1.10".parse().unwrap()));
        assert!(is_tailnet("fd7a:115c:a1e0::1".parse().unwrap()));
        assert!(!is_tailnet("fe80::1".parse().unwrap()));
    }

    #[test]
    fn base64_round_trip() {
        for s in ["", "a", "ab", "abc", "日本語のテキスト", "line\nbreak"] {
            assert_eq!(decode_b64(&encode_b64(s.as_bytes())).as_deref(), Some(s));
        }
        assert_eq!(encode_b64(b"hello"), "aGVsbG8=");
    }

    #[test]
    fn query_params() {
        assert_eq!(query_param("since=42&x=1", "since"), "42");
        assert_eq!(query_param("", "since"), "");
    }

    #[test]
    fn token_hash_is_stable() {
        assert_eq!(
            hash_token("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn osc7501_agents_default_to_idle_before_first_status() {
        let empty = PaneStatus::default();
        assert_eq!(effective_status(&empty, "agy"), Some("idle"));
        assert_eq!(effective_status(&empty, "codex"), Some("idle"));
        assert_eq!(effective_status(&empty, "claude"), None);

        // Switching a pane from Claude Code to agy or codex before its first turn.
        let prev_claude = PaneStatus {
            agent: Some("claude".into()),
            status: Some("idle".into()),
            last_message: Some("hi".into()),
            updated_at: 1,
        };
        assert_eq!(effective_status(&prev_claude, "agy"), Some("idle"));
        assert_eq!(effective_status(&prev_claude, "codex"), Some("idle"));

        // Once agy or codex reports blocked or exited, honour it strictly.
        for agent in ["agy", "codex"] {
            let blocked = PaneStatus {
                agent: Some(agent.into()),
                status: Some("needs_permission".into()),
                ..Default::default()
            };
            assert_eq!(effective_status(&blocked, agent), Some("needs_permission"));

            let exited = PaneStatus {
                agent: Some(agent.into()),
                status: Some("exited".into()),
                ..Default::default()
            };
            assert_eq!(effective_status(&exited, agent), Some("exited"));
        }
    }

    #[test]
    fn enter_delay_scales_for_codex_and_long_text() {
        assert_eq!(enter_delay("codex", 0), Duration::ZERO);
        assert_eq!(enter_delay("claude", 200), ENTER_DELAY);
        assert_eq!(enter_delay("codex", 200), CODEX_ENTER_DELAY);
        assert_eq!(enter_delay("codex", 1024), CODEX_ENTER_DELAY + Duration::from_millis(100));
        assert_eq!(enter_delay("codex", 100_000), MAX_ENTER_DELAY);
    }
}
