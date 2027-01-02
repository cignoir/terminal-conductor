//! Session-to-session queued messaging, name-based target resolution, local
//! Named Pipe RPC, and the built-in `mcp` / `msg` client subcommands.

use crate::hook::{PANE_ENV, rpc_pipe_name};
use crate::remote::MAX_TEXT_BYTES;
use crate::store::{load_json, save_json};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// Environment variable set on every pane with the running instance's RPC pipe.
pub const RPC_PIPE_ENV: &str = "TC_RPC_PIPE";

/// Maximum number of terminal (`acked` / `expired`) messages retained on disk.
pub const MAX_ACKED_HISTORY: usize = 500;

/// Maximum number of undelivered (`queued`) messages allowed per target project.
pub const MAX_QUEUED_PER_PROJECT: usize = 50;

/// How long an undelivered (`queued`) message remains eligible for automatic
/// push injection when the target session starts (7 days). Older queued
/// messages transition to `expired` so stale instructions never auto-execute,
/// while their text remains readable.
pub const QUEUED_TTL_MS: u64 = 7 * 24 * 60 * 60 * 1000;

/// Minimum wait before auto-delivering a second message to the same pane when
/// no new `idle`/`done` status event has arrived yet after the previous delivery.
pub const DELIVERY_TURN_COOLDOWN_MS: u64 = 8_000;

/// Embedded shared skill markdown so packaged builds can install/update the
/// skill on any machine directly from Settings without needing the repo tree.
pub const EMBEDDED_MESSAGING_SKILL: &str =
    include_str!("../../../skills/conductor-messaging/SKILL.md");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MessageStatus {
    Queued,
    Delivered,
    Acked,
    Expired,
}

impl MessageStatus {
    pub fn is_unread(self) -> bool {
        matches!(self, Self::Queued | Self::Delivered)
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Acked | Self::Expired)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageFilter {
    Unread,
    Queued,
    Delivered,
    Acked,
    Expired,
    All,
}

impl MessageFilter {
    pub fn parse_or(raw: Option<&str>, default: Self) -> Self {
        match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
            Some("unread") => Self::Unread,
            Some("queued") => Self::Queued,
            Some("delivered") => Self::Delivered,
            Some("acked" | "read") => Self::Acked,
            Some("expired") => Self::Expired,
            Some("all") => Self::All,
            _ => default,
        }
    }

    pub fn matches(self, st: MessageStatus) -> bool {
        match self {
            Self::Unread => st.is_unread(),
            Self::Queued => st == MessageStatus::Queued,
            Self::Delivered => st == MessageStatus::Delivered,
            Self::Acked => st == MessageStatus::Acked,
            Self::Expired => st == MessageStatus::Expired,
            Self::All => true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SessionMessage {
    pub id: String,
    /// Target project/session name when known, otherwise `to_pane`.
    pub to: String,
    /// Canonical target paneId (`<project_uuid>:claude` or `:shell`).
    pub to_pane: String,
    /// Sender session name or external client name.
    pub from: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_pane: Option<String>,
    pub text: String,
    pub status: MessageStatus,
    /// True when submitted over the external Tailscale HTTP API (must remain
    /// permitted by `allowed_panes` at delivery time).
    #[serde(default)]
    pub via_remote: bool,
    pub created_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivered_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acked_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expired_at: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectEntry {
    pub id: String,
    pub name: String,
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedTarget {
    pub pane_id: String,
    pub project_name: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolveError {
    UnknownSession,
    AmbiguousTarget,
}

impl ResolveError {
    pub fn code(self) -> &'static str {
        match self {
            Self::UnknownSession => "unknown_session",
            Self::AmbiguousTarget => "ambiguous_target",
        }
    }
}

/// Extracts `(id, name)` entries from a `projects.json` value (`{ "projects": [...] }`
/// or a legacy top-level array).
pub fn projects_from_value(doc: &Value) -> Vec<ProjectEntry> {
    let list = doc.get("projects").unwrap_or(doc);
    list.as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|p| {
                    Some(ProjectEntry {
                        id: p.get("id")?.as_str()?.to_string(),
                        name: p.get("name")?.as_str()?.to_string(),
                        path: p
                            .get("path")
                            .and_then(|v| v.as_str())
                            .unwrap_or_default()
                            .to_string(),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn split_target_role(raw: &str) -> (&str, &'static str, bool) {
    if let Some((base, suffix)) = raw.rsplit_once(':') {
        if !base.is_empty() {
            match suffix {
                "claude" | "top" => return (base, "claude", true),
                "shell" | "bottom" => return (base, "shell", true),
                _ => {}
            }
        }
    }
    (raw, "claude", false)
}

/// Resolves a target identifier (project/session name, project UUID, or full
/// `paneId`) to a canonical `paneId` and project name.
pub fn resolve_target(
    projects: &[ProjectEntry],
    alive_panes: &[String],
    raw: &str,
) -> Result<ResolvedTarget, ResolveError> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err(ResolveError::UnknownSession);
    }
    let (base, role, had_role) = split_target_role(raw);

    // 1. Exact project ID match (`<uuid>` or `<uuid>:claude` / `<uuid>:shell`).
    if let Some(p) = projects.iter().find(|p| p.id == base) {
        return Ok(ResolvedTarget {
            pane_id: format!("{}:{role}", p.id),
            project_name: Some(p.name.clone()),
        });
    }

    // 2. Exact alive pane ID even if not in `projects.json`.
    if had_role && alive_panes.iter().any(|p| p == &format!("{base}:{role}")) {
        return Ok(ResolvedTarget {
            pane_id: format!("{base}:{role}"),
            project_name: projects.iter().find(|p| p.id == base).map(|p| p.name.clone()),
        });
    }
    if alive_panes.iter().any(|p| p == raw) {
        let proj = raw.rsplit_once(':').map(|(p, _)| p).unwrap_or(raw);
        return Ok(ResolvedTarget {
            pane_id: raw.to_string(),
            project_name: projects.iter().find(|p| p.id == proj).map(|p| p.name.clone()),
        });
    }

    // 3. Project name match (exact case first, then ASCII/Unicode case-insensitive).
    let pick = |matches: Vec<&ProjectEntry>| -> Result<Option<ResolvedTarget>, ResolveError> {
        match matches.as_slice() {
            [] => Ok(None),
            [p] => Ok(Some(ResolvedTarget {
                pane_id: format!("{}:{role}", p.id),
                project_name: Some(p.name.clone()),
            })),
            many => {
                let alive: Vec<&&ProjectEntry> = many
                    .iter()
                    .filter(|p| {
                        let pid = format!("{}:{role}", p.id);
                        alive_panes.contains(&pid)
                    })
                    .collect();
                if let [p] = alive.as_slice() {
                    Ok(Some(ResolvedTarget {
                        pane_id: format!("{}:{role}", p.id),
                        project_name: Some(p.name.clone()),
                    }))
                } else {
                    Err(ResolveError::AmbiguousTarget)
                }
            }
        }
    };

    let exact: Vec<&ProjectEntry> = projects.iter().filter(|p| p.name == base).collect();
    if let Some(found) = pick(exact)? {
        return Ok(found);
    }

    let lower = base.to_lowercase();
    let folded: Vec<&ProjectEntry> = projects
        .iter()
        .filter(|p| p.name.to_lowercase() == lower)
        .collect();
    if let Some(found) = pick(folded)? {
        return Ok(found);
    }

    Err(ResolveError::UnknownSession)
}

/// Resolves the sender display name and optional `paneId`, falling back to
/// matching `caller_cwd` against registered project folders when `TC_PANE_ID`
/// is unavailable (for example when an MCP server is hosted by a shared daemon).
pub fn resolve_sender_with_cwd(
    projects: &[ProjectEntry],
    caller_pane: Option<&str>,
    caller_cwd: Option<&str>,
    explicit_from: Option<&str>,
    fallback: &str,
) -> (String, Option<String>) {
    let pane = caller_pane
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if let Some(from) = explicit_from.map(str::trim).filter(|s| !s.is_empty()) {
        let clean: String = from
            .chars()
            .filter(|c| !c.is_control())
            .take(80)
            .collect();
        if !clean.is_empty() {
            return (clean, pane);
        }
    }
    if let Some(ref p) = pane {
        let proj_id = p.rsplit_once(':').map(|(id, _)| id).unwrap_or(p.as_str());
        if let Some(proj) = projects.iter().find(|x| x.id == proj_id) {
            return (proj.name.clone(), pane);
        }
        return (p.clone(), pane);
    }
    if let Some(cwd) = caller_cwd.map(str::trim).filter(|s| !s.is_empty()) {
        let norm = |s: &str| s.trim_end_matches(['\\', '/']).replace('\\', "/").to_lowercase();
        let cwd_n = norm(cwd);
        // Prefer exact or deepest matching project path.
        let mut best: Option<&ProjectEntry> = None;
        for proj in projects {
            if proj.path.is_empty() {
                continue;
            }
            let pn = norm(&proj.path);
            if (cwd_n == pn || cwd_n.starts_with(&format!("{pn}/")))
                && best.is_none_or(|b| pn.len() > norm(&b.path).len())
            {
                best = Some(proj);
            }
        }
        if let Some(proj) = best {
            return (proj.name.clone(), Some(format!("{}:claude", proj.id)));
        }
    }
    let fb = if fallback.trim().is_empty() {
        "external"
    } else {
        fallback.trim()
    };
    (fb.chars().take(80).collect(), None)
}

pub fn resolve_sender(
    projects: &[ProjectEntry],
    caller_pane: Option<&str>,
    explicit_from: Option<&str>,
    fallback: &str,
) -> (String, Option<String>) {
    resolve_sender_with_cwd(projects, caller_pane, None, explicit_from, fallback)
}

/// Classifies immediate delivery expectations for the sender right when a
/// message is queued (`delivering`, `queued_busy`, or `queued_no_session`).
pub fn classify_delivery_state(
    to_label: &str,
    msg_id: &str,
    recipient_ai: Option<&str>,
    recipient_status: &str,
    lock_is_free: bool,
    queued_ahead: usize,
) -> (&'static str, String) {
    if recipient_ai.is_none() || matches!(recipient_status, "offline" | "exited") {
        (
            "queued_no_session",
            format!(
                "宛先 '{to_label}' は現在セッション未起動です。メッセージ ({msg_id}) はプロジェクトの受け箱に保存され（保持期間7日）、セッション起動時に自動配送されます。すぐには返信されないため、即時の返答待ちでブロックしないでください。"
            ),
        )
    } else if matches!(recipient_status, "idle" | "done") && lock_is_free && queued_ahead == 0 {
        (
            "delivering",
            format!("宛先 '{to_label}' は待機中 ({recipient_status}) のため、ただちに自動配送します。"),
        )
    } else {
        (
            "queued_busy",
            format!(
                "宛先 '{to_label}' は現在作業中またはロック中 ({recipient_status}) です。受け箱に保持され、手が空き次第 (idle/done) 自動配送されます。"
            ),
        )
    }
}

/// Percent-decodes a URL path segment (e.g. `%3A` -> `:`, UTF-8 project names).
pub fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Validates message body text before queueing.
///
/// Unlike raw `/input`, message bodies are always delivered below a
/// `[Conductor Message | ...]` header inside a bracketed paste, so markdown
/// `#` headings and `/path` lines are safe. Control characters (such as `\x1b`
/// or Ctrl+C) are strictly rejected so a message can never break out of
/// bracketed paste or send terminal control keys.
pub fn check_message_text(text: &str) -> Result<(), &'static str> {
    if text.trim().is_empty() {
        return Err("empty_input");
    }
    if text.len() > MAX_TEXT_BYTES {
        return Err("text_too_long");
    }
    if text
        .chars()
        .any(|c| c.is_control() && c != '\n' && c != '\r' && c != '\t')
    {
        return Err("control_characters");
    }
    Ok(())
}

/// Formats a queued message for injection into the recipient AI's prompt.
pub fn format_envelope(msg: &SessionMessage) -> String {
    let clean_from: String = msg
        .from
        .chars()
        .filter(|c| !c.is_control() && *c != ']' && *c != '|')
        .take(80)
        .collect();
    let from = clean_from.trim();
    let from = if from.is_empty() { "unknown" } else { from };
    let body = msg.text.replace("\r\n", "\n").replace('\r', "\n");
    format!("[Conductor Message | from: {from} | id: {}]\n{body}", msg.id)
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct PersistedMessages {
    version: u32,
    messages: Vec<SessionMessage>,
}

pub struct MessageStore {
    path: Option<PathBuf>,
    messages: Vec<SessionMessage>,
    last_delivered_at: HashMap<String, u64>,
}

impl MessageStore {
    pub fn open(path: PathBuf) -> Self {
        let loaded: PersistedMessages = load_json(&path).unwrap_or_default();
        Self {
            path: Some(path),
            messages: loaded.messages,
            last_delivered_at: HashMap::new(),
        }
    }

    pub fn all_messages(&self) -> &[SessionMessage] {
        &self.messages
    }

    pub fn in_memory() -> Self {
        Self {
            path: None,
            messages: Vec::new(),
            last_delivered_at: HashMap::new(),
        }
    }

    fn save(&self) {
        if let Some(ref path) = self.path {
            let doc = PersistedMessages {
                version: 1,
                messages: self.messages.clone(),
            };
            let _ = save_json(path, &doc);
        }
    }

    fn prune(&mut self) {
        let terminal_total = self
            .messages
            .iter()
            .filter(|m| m.status.is_terminal())
            .count();
        if terminal_total <= MAX_ACKED_HISTORY {
            return;
        }
        let mut to_drop = terminal_total - MAX_ACKED_HISTORY;
        self.messages.retain(|m| {
            if m.status.is_terminal() && to_drop > 0 {
                to_drop -= 1;
                false
            } else {
                true
            }
        });
    }

    /// Transitions any `Queued` message older than `QUEUED_TTL_MS` (7 days) to
    /// `Expired` so stale instructions are never auto-injected on startup while
    /// keeping the message text readable.
    pub fn expire_stale(&mut self, now: u64) -> Vec<SessionMessage> {
        let mut expired = Vec::new();
        for m in &mut self.messages {
            if m.status == MessageStatus::Queued
                && now.saturating_sub(m.created_at) > QUEUED_TTL_MS
            {
                m.status = MessageStatus::Expired;
                m.expired_at = Some(now);
                expired.push(m.clone());
            }
        }
        if !expired.is_empty() {
            self.prune();
            self.save();
        }
        expired
    }

    fn project_key_of(pane: &str) -> &str {
        pane.rsplit_once(':').map(|(id, _)| id).unwrap_or(pane)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn enqueue(
        &mut self,
        to: String,
        to_pane: String,
        from: String,
        from_pane: Option<String>,
        text: String,
        via_remote: bool,
        now: u64,
    ) -> Result<SessionMessage, &'static str> {
        let _ = self.expire_stale(now);
        let proj_key = Self::project_key_of(&to_pane);
        let active_queued = self
            .messages
            .iter()
            .filter(|m| {
                m.status == MessageStatus::Queued
                    && Self::project_key_of(&m.to_pane) == proj_key
            })
            .count();
        if active_queued >= MAX_QUEUED_PER_PROJECT {
            return Err("queue_full");
        }

        let raw_id = uuid::Uuid::new_v4().simple().to_string();
        let msg = SessionMessage {
            id: format!("msg_{}", &raw_id[..12]),
            to,
            to_pane,
            from,
            from_pane,
            text: text.replace("\r\n", "\n").replace('\r', "\n"),
            status: MessageStatus::Queued,
            via_remote,
            created_at: now,
            delivered_at: None,
            acked_at: None,
            expired_at: None,
        };
        self.messages.push(msg.clone());
        self.prune();
        self.save();
        Ok(msg)
    }

    /// Re-binds queued/unread messages by project name if a project was deleted
    /// and recreated under a new UUID with the same session name.
    pub fn rebind_recreated_projects(&mut self, projects: &[ProjectEntry]) {
        let known_ids: HashSet<&str> = projects.iter().map(|p| p.id.as_str()).collect();
        let mut dirty = false;
        for m in &mut self.messages {
            if m.status.is_terminal() {
                continue;
            }
            let (proj_id, role) = m
                .to_pane
                .rsplit_once(':')
                .unwrap_or((m.to_pane.as_str(), "claude"));
            if known_ids.contains(proj_id) {
                continue;
            }
            let lower = m.to.to_lowercase();
            let matches: Vec<&ProjectEntry> = projects
                .iter()
                .filter(|p| p.name.to_lowercase() == lower)
                .collect();
            if let [p] = matches.as_slice() {
                let new_pane = format!("{}:{role}", p.id);
                if m.to_pane != new_pane {
                    m.to_pane = new_pane;
                    m.to = p.name.clone();
                    dirty = true;
                }
            }
        }
        if dirty {
            self.save();
        }
    }

    /// Returns the oldest `Queued` message for each distinct `to_pane` so FIFO
    /// order per session is strictly preserved.
    pub fn queued_heads(&self) -> Vec<SessionMessage> {
        let mut seen = HashSet::new();
        let mut heads = Vec::new();
        for m in &self.messages {
            if m.status == MessageStatus::Queued && seen.insert(m.to_pane.clone()) {
                heads.push(m.clone());
            }
        }
        heads
    }

    /// Prevents pasting a second queued message into the same pane before the
    /// AI CLI has transitioned into `working` for the message just delivered.
    pub fn can_deliver_to_pane(&self, pane_id: &str, status_updated_at: u64, now: u64) -> bool {
        let Some(&last) = self.last_delivered_at.get(pane_id) else {
            return true;
        };
        status_updated_at > last.saturating_add(300)
            || now.saturating_sub(last) >= DELIVERY_TURN_COOLDOWN_MS
    }

    pub fn mark_delivered(
        &mut self,
        id: &str,
        delivered_pane: &str,
        now: u64,
    ) -> Option<SessionMessage> {
        let pos = self
            .messages
            .iter()
            .position(|m| m.id == id && m.status == MessageStatus::Queued)?;
        self.messages[pos].status = MessageStatus::Delivered;
        self.messages[pos].delivered_at = Some(now);
        self.messages[pos].to_pane = delivered_pane.to_string();
        let out = self.messages[pos].clone();
        self.last_delivered_at
            .insert(delivered_pane.to_string(), now);
        self.save();
        Some(out)
    }

    pub fn ack_one(
        &mut self,
        id: &str,
        expected_pane: Option<&str>,
        now: u64,
    ) -> Result<SessionMessage, &'static str> {
        let Some(pos) = self.messages.iter().position(|m| m.id == id) else {
            return Err("unknown_message");
        };
        if expected_pane.is_some_and(|pane| self.messages[pos].to_pane != pane) {
            return Err("unknown_message");
        }
        if self.messages[pos].status != MessageStatus::Acked {
            self.messages[pos].status = MessageStatus::Acked;
            self.messages[pos].acked_at = Some(now);
            let out = self.messages[pos].clone();
            self.prune();
            self.save();
            return Ok(out);
        }
        Ok(self.messages[pos].clone())
    }

    /// Marks all `Delivered` messages for `target_pane` as `Acked`. Messages
    /// still `Queued` (not yet injected into the pane) remain queued.
    pub fn ack_all_delivered(&mut self, target_pane: &str, now: u64) -> usize {
        let mut count = 0;
        for m in &mut self.messages {
            if m.to_pane == target_pane && m.status == MessageStatus::Delivered {
                m.status = MessageStatus::Acked;
                m.acked_at = Some(now);
                count += 1;
            }
        }
        if count > 0 {
            self.prune();
            self.save();
        }
        count
    }

    pub fn get(&self, id: &str) -> Option<SessionMessage> {
        self.messages.iter().find(|m| m.id == id).cloned()
    }

    pub fn unread_count(&self, target_pane: &str) -> usize {
        self.messages
            .iter()
            .filter(|m| m.to_pane == target_pane && m.status.is_unread())
            .count()
    }

    pub fn queued_count(&self, target_pane: &str) -> usize {
        self.messages
            .iter()
            .filter(|m| m.to_pane == target_pane && m.status == MessageStatus::Queued)
            .count()
    }

    /// Active `Queued` (undelivered) message counts keyed by project id.
    pub fn queued_by_project(&self) -> HashMap<String, usize> {
        let mut map = HashMap::new();
        for m in &self.messages {
            if m.status == MessageStatus::Queued {
                let proj = Self::project_key_of(&m.to_pane).to_string();
                *map.entry(proj).or_insert(0) += 1;
            }
        }
        map
    }

    pub fn list_for_target(
        &self,
        target_pane: &str,
        filter: MessageFilter,
    ) -> (usize, Vec<SessionMessage>) {
        let mut unread = 0;
        let mut out = Vec::new();
        for m in &self.messages {
            if m.to_pane == target_pane {
                if m.status.is_unread() {
                    unread += 1;
                }
                if filter.matches(m.status) {
                    out.push(m.clone());
                }
            }
        }
        (unread, out)
    }

    pub fn list_sent_by(
        &self,
        sender_name: &str,
        sender_pane: Option<&str>,
        filter: MessageFilter,
    ) -> Vec<SessionMessage> {
        let lower = sender_name.to_lowercase();
        self.messages
            .iter()
            .filter(|m| {
                let by_name = !lower.is_empty() && m.from.to_lowercase() == lower;
                let by_pane = sender_pane.is_some() && m.from_pane.as_deref() == sender_pane;
                (by_name || by_pane) && filter.matches(m.status)
            })
            .cloned()
            .collect()
    }
}

// ---- Local Named Pipe RPC ----

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum RpcRequest {
    ListSessions {
        caller_pane: Option<String>,
        #[serde(default)]
        caller_cwd: Option<String>,
    },
    SendMessage {
        caller_pane: Option<String>,
        #[serde(default)]
        caller_cwd: Option<String>,
        to: String,
        text: String,
        from: Option<String>,
    },
    ListMessages {
        caller_pane: Option<String>,
        #[serde(default)]
        caller_cwd: Option<String>,
        target: Option<String>,
        status: Option<String>,
        #[serde(default)]
        sent_by_me: bool,
    },
    GetMessage {
        caller_pane: Option<String>,
        id: String,
    },
    AckMessage {
        caller_pane: Option<String>,
        #[serde(default)]
        caller_cwd: Option<String>,
        target: Option<String>,
        id: Option<String>,
        #[serde(default)]
        all: bool,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpcResponse {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl RpcResponse {
    pub fn ok(data: Value) -> Self {
        Self {
            ok: true,
            data: Some(data),
            error: None,
        }
    }

    pub fn err(code: impl Into<String>) -> Self {
        Self {
            ok: false,
            data: None,
            error: Some(code.into()),
        }
    }
}

pub fn active_rpc_pipe() -> String {
    std::env::var(RPC_PIPE_ENV)
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(rpc_pipe_name)
}

/// Sends one `RpcRequest` over the local Named Pipe and waits for `RpcResponse`.
pub fn call_rpc(req: &RpcRequest) -> Result<RpcResponse, String> {
    call_rpc_on(&active_rpc_pipe(), req)
}

pub fn call_rpc_on(pipe: &str, req: &RpcRequest) -> Result<RpcResponse, String> {
    let mut line = serde_json::to_vec(req).map_err(|e| e.to_string())?;
    line.push(b'\n');

    let deadline = Instant::now() + Duration::from_millis(1500);
    let mut file = loop {
        match std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(pipe)
        {
            Ok(f) => break f,
            // ERROR_PIPE_BUSY (231): retry briefly while another client connects.
            Err(e) if e.raw_os_error() == Some(231) && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(e) => {
                return Err(format!("conductor_not_running ({pipe}): {e}"));
            }
        }
    };

    file.write_all(&line).map_err(|e| e.to_string())?;
    file.flush().map_err(|e| e.to_string())?;

    let mut reader = BufReader::new(file);
    let mut resp_line = String::new();
    reader.read_line(&mut resp_line).map_err(|e| e.to_string())?;
    if resp_line.trim().is_empty() {
        return Err("empty_rpc_response".into());
    }
    serde_json::from_str(resp_line.trim()).map_err(|e| format!("invalid_rpc_response: {e}"))
}

/// Starts the duplex Named Pipe RPC server on a background thread.
#[cfg(windows)]
pub fn start_rpc_server(on_request: impl Fn(RpcRequest) -> RpcResponse + Send + Sync + 'static) {
    start_rpc_server_on(rpc_pipe_name(), on_request);
}

#[cfg(windows)]
pub fn start_rpc_server_on(
    pipe: String,
    on_request: impl Fn(RpcRequest) -> RpcResponse + Send + Sync + 'static,
) {
    use std::sync::Arc;
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_PIPE_CONNECTED, GetLastError, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        FlushFileBuffers, PIPE_ACCESS_DUPLEX, ReadFile, WriteFile,
    };
    use windows_sys::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE,
        PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
    };

    let on_request = Arc::new(on_request);
    let wide: Vec<u16> = pipe.encode_utf16().chain(std::iter::once(0)).collect();

    std::thread::Builder::new()
        .name("rpc-pipe".into())
        .spawn(move || loop {
            let handle = unsafe {
                CreateNamedPipeW(
                    wide.as_ptr(),
                    PIPE_ACCESS_DUPLEX,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                    PIPE_UNLIMITED_INSTANCES,
                    64 * 1024,
                    64 * 1024,
                    0,
                    std::ptr::null(),
                )
            };
            if handle == INVALID_HANDLE_VALUE {
                std::thread::sleep(Duration::from_millis(500));
                continue;
            }
            let connected = unsafe {
                ConnectNamedPipe(handle, std::ptr::null_mut()) != 0
                    || GetLastError() == ERROR_PIPE_CONNECTED
            };
            if !connected {
                unsafe { CloseHandle(handle) };
                continue;
            }
            let h = handle as usize;
            let on_request = on_request.clone();
            std::thread::spawn(move || {
                let handle = h as windows_sys::Win32::Foundation::HANDLE;
                let mut data = Vec::new();
                let mut buf = [0u8; 8 * 1024];
                loop {
                    let mut read = 0u32;
                    let ok = unsafe {
                        ReadFile(
                            handle,
                            buf.as_mut_ptr(),
                            buf.len() as u32,
                            &mut read,
                            std::ptr::null_mut(),
                        )
                    };
                    if ok == 0 || read == 0 {
                        break;
                    }
                    let chunk = &buf[..read as usize];
                    if let Some(nl) = chunk.iter().position(|b| *b == b'\n') {
                        data.extend_from_slice(&chunk[..nl]);
                        break;
                    }
                    data.extend_from_slice(chunk);
                    if data.len() > 256 * 1024 {
                        break;
                    }
                }

                let resp = match serde_json::from_slice::<RpcRequest>(&data) {
                    Ok(req) => on_request(req),
                    Err(e) => RpcResponse::err(format!("invalid_request: {e}")),
                };
                if let Ok(mut out) = serde_json::to_vec(&resp) {
                    out.push(b'\n');
                    let mut written_total = 0usize;
                    while written_total < out.len() {
                        let mut written = 0u32;
                        let rest = &out[written_total..];
                        let ok = unsafe {
                            WriteFile(
                                handle,
                                rest.as_ptr(),
                                rest.len() as u32,
                                &mut written,
                                std::ptr::null_mut(),
                            )
                        };
                        if ok == 0 || written == 0 {
                            break;
                        }
                        written_total += written as usize;
                    }
                    unsafe {
                        let _ = FlushFileBuffers(handle);
                    }
                }
                unsafe {
                    DisconnectNamedPipe(handle);
                    CloseHandle(handle);
                }
            });
        })
        .expect("spawn rpc pipe thread");
}

#[cfg(not(windows))]
pub fn start_rpc_server(_on_request: impl Fn(RpcRequest) -> RpcResponse + Send + Sync + 'static) {}

// ---- Built-in stdio MCP Server (`terminal-conductor mcp`) ----

pub fn mcp_tools_schema() -> Value {
    json!([
        {
            "name": "list_sessions",
            "description": "List sessions (projects) in Terminal Conductor on this machine, including their name, active AI CLI (claude/codex/agy), status (idle/working/done/needs_permission/offline), queued/unread message counts, and which session is yours (isSelf).",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        },
        {
            "name": "send_message",
            "description": "Send a queued message to another session by session/project name. Returns deliveryState ('delivering', 'queued_busy', or 'queued_no_session') and notice. Queued messages persist for 7 days (up to 50 queued per project) and auto-deliver when the recipient session starts or becomes idle/done.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "to": {
                        "type": "string",
                        "description": "Recipient session/project name (e.g. 'claire203-art') or paneId."
                    },
                    "text": {
                        "type": "string",
                        "description": "Message body to deliver to the recipient session."
                    },
                    "from": {
                        "type": "string",
                        "description": "Sender project/session name. Recommended when running from an agent whose MCP server is shared across workspaces (when list_sessions shows isSelf: false for all entries)."
                    }
                },
                "required": ["to", "text"],
                "additionalProperties": false
            }
        },
        {
            "name": "check_messages",
            "description": "Fetch messages for your session (default: unread) or check delivery/read/expired status of messages you sent (with sent_by_me: true).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": {
                        "type": "string",
                        "description": "Optional session name to inspect. Defaults to your own session."
                    },
                    "status": {
                        "type": "string",
                        "enum": ["unread", "queued", "delivered", "acked", "expired", "all"],
                        "description": "Filter by delivery/read status (defaults to 'unread', or 'all' when sent_by_me is true). Queued messages older than 7 days become 'expired' (not auto-injected, body still readable)."
                    },
                    "sent_by_me": {
                        "type": "boolean",
                        "description": "Set true to list messages sent by your session and check whether they are queued, delivered, acked, or expired."
                    }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "ack_message",
            "description": "Acknowledge (mark as read / 'acked') a received message by its id (e.g. 'msg_...'), or acknowledge all delivered messages for your session.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": {
                        "type": "string",
                        "description": "Message id shown in the '[Conductor Message | from: ... | id: msg_...]' header."
                    },
                    "all": {
                        "type": "boolean",
                        "description": "Set true to acknowledge all delivered messages for your session."
                    },
                    "target": {
                        "type": "string",
                        "description": "Optional session name when running outside a Conductor pane."
                    }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "get_message",
            "description": "Get the current delivery/read status (queued, delivered, or acked) and timestamps of a specific message id.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": {
                        "type": "string",
                        "description": "Message id (e.g. 'msg_...')."
                    }
                },
                "required": ["id"],
                "additionalProperties": false
            }
        }
    ])
}

pub fn handle_mcp_jsonrpc(
    msg: &Value,
    caller_pane: Option<&str>,
    rpc: &dyn Fn(RpcRequest) -> Result<RpcResponse, String>,
) -> Option<Value> {
    if let Some(arr) = msg.as_array() {
        let resps: Vec<Value> = arr
            .iter()
            .filter_map(|item| handle_mcp_jsonrpc(item, caller_pane, rpc))
            .collect();
        return (!resps.is_empty()).then_some(Value::Array(resps));
    }

    // Notifications carry no `id` and must not receive a response.
    let id = msg.get("id")?.clone();
    let method = msg.get("method").and_then(|v| v.as_str()).unwrap_or("");
    let params = msg.get("params").unwrap_or(&Value::Null);

    let ok_resp = |result: Value| {
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": result
        })
    };
    let err_resp = |code: i64, message: &str| {
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {
                "code": code,
                "message": message
            }
        })
    };

    match method {
        "initialize" => {
            let requested = params
                .get("protocolVersion")
                .and_then(|v| v.as_str())
                .unwrap_or("2024-11-05");
            let version = match requested {
                "2024-11-05" | "2025-03-26" | "2025-06-18" | "2025-11-25" => requested,
                _ => "2024-11-05",
            };
            Some(ok_resp(json!({
                "protocolVersion": version,
                "capabilities": {
                    "tools": {}
                },
                "serverInfo": {
                    "name": "terminal-conductor",
                    "version": env!("CARGO_PKG_VERSION")
                },
                "instructions": "Inter-session messaging across Terminal Conductor panes. Address peers by session/project name using list_sessions, send_message, check_messages, ack_message, and get_message."
            })))
        }
        "ping" => Some(ok_resp(json!({}))),
        "resources/list" => Some(ok_resp(json!({ "resources": [] }))),
        "prompts/list" => Some(ok_resp(json!({ "prompts": [] }))),
        "tools/list" => Some(ok_resp(json!({ "tools": mcp_tools_schema() }))),
        "tools/call" => {
            let name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let args = params.get("arguments").unwrap_or(&Value::Null);
            let cp = caller_pane.map(str::to_string);
            let cwd = std::env::current_dir()
                .ok()
                .map(|p| p.to_string_lossy().to_string());
            let tool_result = |text: String, is_error: bool| {
                ok_resp(json!({
                    "content": [{ "type": "text", "text": text }],
                    "isError": is_error
                }))
            };

            let req = match name {
                "list_sessions" => RpcRequest::ListSessions {
                    caller_pane: cp,
                    caller_cwd: cwd,
                },
                "send_message" => {
                    let Some(to) = args.get("to").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()) else {
                        return Some(tool_result("Missing required argument: 'to'".into(), true));
                    };
                    let text = args
                        .get("text")
                        .or_else(|| args.get("message"))
                        .and_then(|v| v.as_str());
                    let Some(text) = text.filter(|s| !s.trim().is_empty()) else {
                        return Some(tool_result("Missing required argument: 'text'".into(), true));
                    };
                    let from = args.get("from").and_then(|v| v.as_str()).map(str::to_string);
                    RpcRequest::SendMessage {
                        caller_pane: cp,
                        caller_cwd: cwd,
                        to: to.to_string(),
                        text: text.to_string(),
                        from,
                    }
                }
                "check_messages" => {
                    let sent_by_me = args
                        .get("sent_by_me")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    let default_status = if sent_by_me { "all" } else { "unread" };
                    let status = args
                        .get("status")
                        .and_then(|v| v.as_str())
                        .or(Some(default_status))
                        .map(str::to_string);
                    let target = args
                        .get("target")
                        .and_then(|v| v.as_str())
                        .map(str::to_string);
                    RpcRequest::ListMessages {
                        caller_pane: cp,
                        caller_cwd: cwd,
                        target,
                        status,
                        sent_by_me,
                    }
                }
                "ack_message" => {
                    let msg_id = args.get("id").and_then(|v| v.as_str()).map(str::to_string);
                    let all = args.get("all").and_then(|v| v.as_bool()).unwrap_or(false);
                    if msg_id.is_none() && !all {
                        return Some(tool_result(
                            "Provide either 'id' (message id) or 'all: true'.".into(),
                            true,
                        ));
                    }
                    let target = args
                        .get("target")
                        .and_then(|v| v.as_str())
                        .map(str::to_string);
                    RpcRequest::AckMessage {
                        caller_pane: cp,
                        caller_cwd: cwd,
                        target,
                        id: msg_id,
                        all,
                    }
                }
                "get_message" => {
                    let Some(msg_id) = args.get("id").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()) else {
                        return Some(tool_result("Missing required argument: 'id'".into(), true));
                    };
                    RpcRequest::GetMessage {
                        caller_pane: cp,
                        id: msg_id.to_string(),
                    }
                }
                _ => return Some(err_resp(-32602, &format!("Unknown tool: {name}"))),
            };

            match rpc(req) {
                Ok(RpcResponse {
                    ok: true,
                    data: Some(d),
                    ..
                }) => {
                    let pretty = serde_json::to_string_pretty(&d).unwrap_or_else(|_| d.to_string());
                    Some(tool_result(pretty, false))
                }
                Ok(RpcResponse { ok: true, .. }) => Some(tool_result("{\"ok\":true}".into(), false)),
                Ok(RpcResponse { error, .. }) => {
                    let code = error.unwrap_or_else(|| "request_failed".into());
                    Some(tool_result(json!({ "error": code }).to_string(), true))
                }
                Err(e) => Some(tool_result(json!({ "error": e }).to_string(), true)),
            }
        }
        _ => Some(err_resp(-32601, &format!("Method not found: {method}"))),
    }
}

/// Entry point for `terminal-conductor mcp` (stdio MCP server).
pub fn run_mcp_client() -> i32 {
    let caller_pane = std::env::var(PANE_ENV).ok().filter(|s| !s.trim().is_empty());
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut reader = BufReader::new(stdin.lock());
    let mut writer = stdout.lock();

    loop {
        let mut first = String::new();
        match reader.read_line(&mut first) {
            Ok(0) => break,
            Ok(_) => {}
            Err(_) => break,
        }
        let trimmed = first.trim_start_matches('\u{feff}').trim();
        if trimmed.is_empty() {
            continue;
        }

        // Auto-detect Content-Length header framing vs standard MCP newline JSON.
        let (use_headers, payload_str) =
            if let Some(rest) = trimmed.strip_prefix("Content-Length:").or_else(|| trimmed.strip_prefix("content-length:")) {
                let Ok(len) = rest.trim().parse::<usize>() else {
                    continue;
                };
                if len > 4 * 1024 * 1024 {
                    break;
                }
                loop {
                    let mut hdr = String::new();
                    match reader.read_line(&mut hdr) {
                        Ok(0) | Err(_) => return 0,
                        Ok(_) if hdr.trim().is_empty() => break,
                        Ok(_) => {}
                    }
                }
                let mut body = vec![0u8; len];
                if reader.read_exact(&mut body).is_err() {
                    break;
                }
                match String::from_utf8(body) {
                    Ok(s) => (true, s),
                    Err(_) => continue,
                }
            } else {
                (false, trimmed.to_string())
            };

        let msg: Value = match serde_json::from_str(&payload_str) {
            Ok(v) => v,
            Err(_) => {
                let parse_err = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": "Parse error" }
                });
                let _ = write_mcp_frame(&mut writer, &parse_err, use_headers);
                continue;
            }
        };

        if let Some(resp) = handle_mcp_jsonrpc(&msg, caller_pane.as_deref(), &|req| call_rpc(&req))
        {
            if write_mcp_frame(&mut writer, &resp, use_headers).is_err() {
                break;
            }
        }
    }
    0
}

fn write_mcp_frame(writer: &mut impl Write, resp: &Value, use_headers: bool) -> std::io::Result<()> {
    if use_headers {
        let bytes = serde_json::to_vec(resp)?;
        write!(writer, "Content-Length: {}\r\n\r\n", bytes.len())?;
        writer.write_all(&bytes)?;
    } else {
        let line = serde_json::to_string(resp)?;
        writeln!(writer, "{line}")?;
    }
    writer.flush()
}

// ---- Built-in CLI Subcommand (`terminal-conductor msg ...`) ----

/// Attaches to the parent console on Windows if stdout was not redirected
/// (because the release binary uses `windows_subsystem = "windows"`).
#[cfg(windows)]
fn attach_parent_console_if_needed() {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Console::{
        ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_OUTPUT_HANDLE,
    };
    unsafe {
        let out = GetStdHandle(STD_OUTPUT_HANDLE);
        if out.is_null() || out == INVALID_HANDLE_VALUE {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

#[cfg(not(windows))]
fn attach_parent_console_if_needed() {}

fn msg_usage() -> &'static str {
    "Usage:
  terminal-conductor msg sessions
  terminal-conductor msg send <to> <text...> [--from <name>]
  terminal-conductor msg send <to> --stdin [--from <name>]
  terminal-conductor msg inbox [--target <name>] [--status unread|queued|delivered|acked|expired|all]
  terminal-conductor msg sent [--from <name>] [--status all|queued|delivered|acked|expired]
  terminal-conductor msg get <msg_id>
  terminal-conductor msg ack <msg_id> [--target <name>]
  terminal-conductor msg ack --all [--target <name>]"
}

/// Parses CLI arguments after `msg` into an `RpcRequest`.
pub fn parse_msg_cli(
    args: &[String],
    caller_pane: Option<String>,
    stdin_reader: &mut dyn Read,
) -> Result<RpcRequest, String> {
    let Some(sub) = args.first().map(|s| s.as_str()) else {
        return Err(msg_usage().to_string());
    };
    let caller_cwd = std::env::current_dir()
        .ok()
        .map(|p| p.to_string_lossy().to_string());
    let rest = &args[1..];
    match sub {
        "sessions" | "list-sessions" => Ok(RpcRequest::ListSessions {
            caller_pane,
            caller_cwd,
        }),
        "send" => {
            let mut from = None;
            let mut use_stdin = false;
            let mut positional = Vec::new();
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--from" | "-f" => {
                        i += 1;
                        from = rest.get(i).cloned();
                    }
                    "--stdin" => use_stdin = true,
                    other => positional.push(other.to_string()),
                }
                i += 1;
            }
            let Some(to) = positional.first().cloned() else {
                return Err("Missing <to> session name.\n".to_string() + msg_usage());
            };
            let text = if use_stdin {
                let mut buf = String::new();
                stdin_reader
                    .take((MAX_TEXT_BYTES + 1) as u64)
                    .read_to_string(&mut buf)
                    .map_err(|e| e.to_string())?;
                buf
            } else {
                positional[1..].join(" ")
            };
            if text.trim().is_empty() {
                return Err("Message text is empty.\n".to_string() + msg_usage());
            }
            Ok(RpcRequest::SendMessage {
                caller_pane,
                caller_cwd,
                to,
                text,
                from,
            })
        }
        "inbox" | "list" | "unread" => {
            let mut target = None;
            let mut status = Some("unread".to_string());
            let mut sent_by_me = false;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--target" | "-t" => {
                        i += 1;
                        target = rest.get(i).cloned();
                    }
                    "--status" | "-s" => {
                        i += 1;
                        status = rest.get(i).cloned();
                    }
                    "--all" | "-a" => status = Some("all".into()),
                    "--sent" => sent_by_me = true,
                    _ => {}
                }
                i += 1;
            }
            Ok(RpcRequest::ListMessages {
                caller_pane,
                caller_cwd,
                target,
                status,
                sent_by_me,
            })
        }
        "sent" => {
            let mut from = None;
            let mut status = Some("all".to_string());
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--from" | "-f" => {
                        i += 1;
                        from = rest.get(i).cloned();
                    }
                    "--status" | "-s" => {
                        i += 1;
                        status = rest.get(i).cloned();
                    }
                    _ => {}
                }
                i += 1;
            }
            Ok(RpcRequest::ListMessages {
                caller_pane,
                caller_cwd,
                target: from,
                status,
                sent_by_me: true,
            })
        }
        "get" | "status" => {
            let Some(id) = rest.first().cloned() else {
                return Err("Missing <msg_id>.\n".to_string() + msg_usage());
            };
            Ok(RpcRequest::GetMessage { caller_pane, id })
        }
        "ack" => {
            let mut target = None;
            let mut all = false;
            let mut id = None;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--all" | "-a" => all = true,
                    "--target" | "-t" => {
                        i += 1;
                        target = rest.get(i).cloned();
                    }
                    other if !other.starts_with('-') && id.is_none() => {
                        id = Some(other.to_string());
                    }
                    _ => {}
                }
                i += 1;
            }
            if id.is_none() && !all {
                return Err("Specify <msg_id> or --all.\n".to_string() + msg_usage());
            }
            Ok(RpcRequest::AckMessage {
                caller_pane,
                caller_cwd,
                target,
                id,
                all,
            })
        }
        _ => Err(msg_usage().to_string()),
    }
}

/// Entry point for `terminal-conductor msg ...`.
pub fn run_msg_client(args: &[String]) -> i32 {
    attach_parent_console_if_needed();
    if matches!(
        args.first().map(|s| s.as_str()),
        None | Some("help" | "--help" | "-h")
    ) {
        println!("{}", msg_usage());
        return 0;
    }
    let caller_pane = std::env::var(PANE_ENV).ok().filter(|s| !s.trim().is_empty());
    let mut stdin = std::io::stdin();
    let req = match parse_msg_cli(args, caller_pane, &mut stdin) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    match call_rpc(&req) {
        Ok(RpcResponse {
            ok: true,
            data: Some(d),
            ..
        }) => {
            println!(
                "{}",
                serde_json::to_string_pretty(&d).unwrap_or_else(|_| d.to_string())
            );
            0
        }
        Ok(RpcResponse { ok: true, .. }) => {
            println!("{{\"ok\": true}}");
            0
        }
        Ok(RpcResponse { error, .. }) => {
            let err = json!({ "ok": false, "error": error.unwrap_or_else(|| "request_failed".into()) });
            eprintln!("{err}");
            1
        }
        Err(e) => {
            let err = json!({ "ok": false, "error": e });
            eprintln!("{err}");
            1
        }
    }
}

// ---- GUI Setup: One-click Shared Skill & MCP Server Registration ----

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SetupState {
    Missing,
    Outdated,
    Installed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupTargetStatus {
    pub id: String,
    pub label: String,
    pub path: String,
    pub state: SetupState,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessagingSetupView {
    pub exe_path: String,
    pub skills: Vec<SetupTargetStatus>,
    pub mcp: Vec<SetupTargetStatus>,
}

const SKILL_TARGETS: &[(&str, &str, &[&str])] = &[
    (
        "skill-claude",
        "Claude Code",
        &[".claude", "skills", "conductor-messaging", "SKILL.md"],
    ),
    (
        "skill-agents",
        "Codex CLI (.agents)",
        &[".agents", "skills", "conductor-messaging", "SKILL.md"],
    ),
    (
        "skill-agy",
        "Antigravity CLI",
        &[".gemini", "config", "skills", "conductor-messaging", "SKILL.md"],
    ),
];

const MCP_TARGETS: &[(&str, &str, &[&str])] = &[
    ("mcp-claude", "Claude Code", &[".claude.json"]),
    ("mcp-codex", "Codex CLI", &[".codex", "config.toml"]),
    (
        "mcp-agy",
        "Antigravity CLI",
        &[".gemini", "config", "mcp_config.json"],
    ),
];

fn normalize_lf(s: &str) -> String {
    s.trim_start_matches('\u{feff}')
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .trim()
        .to_string()
}

fn normalize_exe_path(p: &str) -> String {
    p.trim()
        .trim_matches('"')
        .replace('\\', "/")
}

fn join_rel(home: &std::path::Path, parts: &[&str]) -> PathBuf {
    let mut out = home.to_path_buf();
    for p in parts {
        out.push(p);
    }
    out
}

fn inspect_skill_file(path: &std::path::Path) -> SetupState {
    let Ok(existing) = std::fs::read_to_string(path) else {
        return SetupState::Missing;
    };
    if normalize_lf(&existing) == normalize_lf(EMBEDDED_MESSAGING_SKILL) {
        SetupState::Installed
    } else {
        SetupState::Outdated
    }
}

fn write_text_atomic(path: &std::path::Path, content: &str) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let tmp_name = format!(
        "{}.tc-tmp",
        path.file_name()
            .map(|n| n.to_string_lossy())
            .unwrap_or_else(|| "file".into())
    );
    let tmp = path.with_file_name(tmp_name);
    std::fs::write(&tmp, content.as_bytes()).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
}

fn inspect_json_mcp(path: &std::path::Path, exe_norm: &str) -> SetupState {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return SetupState::Missing;
    };
    let Ok(doc) = serde_json::from_str::<Value>(raw.trim_start_matches('\u{feff}')) else {
        return SetupState::Outdated;
    };
    let Some(entry) = doc
        .get("mcpServers")
        .and_then(|m| m.get("terminal-conductor"))
    else {
        return SetupState::Missing;
    };
    let cmd_ok = entry
        .get("command")
        .and_then(|v| v.as_str())
        .is_some_and(|c| normalize_exe_path(c).eq_ignore_ascii_case(exe_norm));
    let args_ok = entry
        .get("args")
        .and_then(|v| v.as_array())
        .is_some_and(|a| a.len() == 1 && a[0].as_str() == Some("mcp"));
    if cmd_ok && args_ok {
        SetupState::Installed
    } else {
        SetupState::Outdated
    }
}

fn upsert_json_mcp(path: &std::path::Path, exe_norm: &str, include_stdio_type: bool) -> Result<(), String> {
    let mut root: serde_json::Map<String, Value> = if path.exists() {
        let raw = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let trimmed = raw.trim_start_matches('\u{feff}').trim();
        if trimmed.is_empty() {
            serde_json::Map::new()
        } else {
            match serde_json::from_str::<Value>(trimmed) {
                Ok(Value::Object(map)) => map,
                Ok(_) => {
                    return Err(format!(
                        "{} does not contain a top-level JSON object",
                        path.display()
                    ));
                }
                Err(e) => return Err(format!("{}: invalid JSON ({e})", path.display())),
            }
        }
    } else {
        serde_json::Map::new()
    };

    let servers_val = root
        .entry("mcpServers".to_string())
        .or_insert_with(|| Value::Object(serde_json::Map::new()));
    let Some(servers) = servers_val.as_object_mut() else {
        return Err(format!(
            "{}: 'mcpServers' is not a JSON object",
            path.display()
        ));
    };

    let entry = if include_stdio_type {
        json!({
            "type": "stdio",
            "command": exe_norm,
            "args": ["mcp"]
        })
    } else {
        json!({
            "command": exe_norm,
            "args": ["mcp"]
        })
    };
    servers.insert("terminal-conductor".to_string(), entry);
    save_json(path, &Value::Object(root))
}

fn strip_toml_line_comment(line: &str) -> &str {
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if in_double {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
        } else if in_single {
            if ch == '\'' {
                in_single = false;
            }
        } else {
            match ch {
                '"' => in_double = true,
                '\'' => in_single = true,
                '#' => return line[..idx].trim(),
                _ => {}
            }
        }
    }
    line.trim()
}

fn is_toml_table_header(line: &str) -> Option<&str> {
    let clean = strip_toml_line_comment(line);
    if !clean.starts_with('[') || !clean.ends_with(']') {
        return None;
    }
    let inner = clean
        .strip_prefix("[[")
        .and_then(|s| s.strip_suffix("]]"))
        .or_else(|| clean.strip_prefix('[').and_then(|s| s.strip_suffix(']')))?
        .trim();
    if inner.is_empty() || inner.contains(',') || inner.contains('=') {
        return None;
    }
    Some(inner)
}

fn is_tc_codex_header(header_inner: &str) -> bool {
    let compact: String = header_inner.chars().filter(|c| !c.is_whitespace()).collect();
    matches!(
        compact.as_str(),
        "mcp_servers.terminal-conductor"
            | "mcp_servers.\"terminal-conductor\""
            | "mcp_servers.'terminal-conductor'"
    )
}

fn parse_toml_string_rhs(rhs: &str) -> Option<String> {
    let rhs = rhs.trim();
    if let Some(inner) = rhs.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
        return Some(inner.to_string());
    }
    if rhs.starts_with('"') && rhs.ends_with('"') {
        return serde_json::from_str::<String>(rhs).ok();
    }
    None
}

pub fn inspect_codex_mcp_str(content: &str, exe_norm: &str) -> SetupState {
    let lines: Vec<&str> = content.lines().collect();
    let mut in_section = false;
    let mut found_section = false;
    let mut cmd_ok = false;
    let mut args_ok = false;

    for line in lines {
        if let Some(hdr) = is_toml_table_header(line) {
            if is_tc_codex_header(hdr) {
                in_section = true;
                found_section = true;
                continue;
            }
            if in_section {
                break;
            }
            continue;
        }
        if !in_section {
            continue;
        }
        let clean = strip_toml_line_comment(line);
        let Some((k, v)) = clean.split_once('=') else {
            continue;
        };
        match k.trim() {
            "command" => {
                if let Some(val) = parse_toml_string_rhs(v) {
                    cmd_ok = normalize_exe_path(&val).eq_ignore_ascii_case(exe_norm);
                }
            }
            "args" => {
                let compact: String = v.chars().filter(|c| !c.is_whitespace()).collect();
                args_ok = matches!(compact.as_str(), "[\"mcp\"]" | "['mcp']");
            }
            _ => {}
        }
    }

    if !found_section {
        SetupState::Missing
    } else if cmd_ok && args_ok {
        SetupState::Installed
    } else {
        SetupState::Outdated
    }
}

pub fn upsert_codex_mcp_str(existing: &str, exe_norm: &str) -> String {
    let block = format!(
        "[mcp_servers.terminal-conductor]\ncommand = \"{exe_norm}\"\nargs = [\"mcp\"]"
    );
    let normalized = existing
        .trim_start_matches('\u{feff}')
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let lines: Vec<&str> = normalized.lines().collect();

    let mut start_idx = None;
    let mut end_idx = lines.len();
    for (i, line) in lines.iter().enumerate() {
        if let Some(hdr) = is_toml_table_header(line) {
            if start_idx.is_none() && is_tc_codex_header(hdr) {
                start_idx = Some(i);
            } else if start_idx.is_some() {
                end_idx = i;
                break;
            }
        }
    }

    if let Some(start) = start_idx {
        // Trim trailing blank lines inside the old section so spacing before the
        // following table stays clean and stable across repeated updates.
        let mut out_lines: Vec<String> = lines[..start].iter().map(|s| (*s).to_string()).collect();
        for b in block.lines() {
            out_lines.push(b.to_string());
        }
        if end_idx < lines.len() {
            out_lines.push(String::new());
            for tail in &lines[end_idx..] {
                out_lines.push((*tail).to_string());
            }
        }
        let mut joined = out_lines.join("\n");
        joined.push('\n');
        joined
    } else if normalized.trim().is_empty() {
        format!("{block}\n")
    } else {
        let trimmed_end = normalized.trim_end_matches('\n');
        format!("{trimmed_end}\n\n{block}\n")
    }
}

fn inspect_codex_mcp(path: &std::path::Path, exe_norm: &str) -> SetupState {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return SetupState::Missing;
    };
    inspect_codex_mcp_str(&raw, exe_norm)
}

fn upsert_codex_mcp(path: &std::path::Path, exe_norm: &str) -> Result<(), String> {
    let existing = if path.exists() {
        std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?
    } else {
        String::new()
    };
    let updated = upsert_codex_mcp_str(&existing, exe_norm);
    write_text_atomic(path, &updated)
}

/// Inspects current shared-skill and MCP registration status under `home`.
pub fn messaging_setup_status_in(
    home: &std::path::Path,
    app_exe: &std::path::Path,
) -> MessagingSetupView {
    let exe_norm = normalize_exe_path(&app_exe.to_string_lossy());
    let skills = SKILL_TARGETS
        .iter()
        .map(|(id, label, rel)| {
            let path = join_rel(home, rel);
            SetupTargetStatus {
                id: (*id).to_string(),
                label: (*label).to_string(),
                path: path.to_string_lossy().to_string(),
                state: inspect_skill_file(&path),
            }
        })
        .collect();

    let mcp = MCP_TARGETS
        .iter()
        .map(|(id, label, rel)| {
            let path = join_rel(home, rel);
            let state = match *id {
                "mcp-claude" | "mcp-agy" => inspect_json_mcp(&path, &exe_norm),
                "mcp-codex" => inspect_codex_mcp(&path, &exe_norm),
                _ => SetupState::Missing,
            };
            SetupTargetStatus {
                id: (*id).to_string(),
                label: (*label).to_string(),
                path: path.to_string_lossy().to_string(),
                state,
            }
        })
        .collect();

    MessagingSetupView {
        exe_path: exe_norm,
        skills,
        mcp,
    }
}

/// Installs or updates the requested target IDs (e.g. `["skill-claude", ...]`
/// or `["all"]`, `["skills"]`, `["mcp"]`) under `home`.
pub fn apply_messaging_setup_in(
    home: &std::path::Path,
    app_exe: &std::path::Path,
    targets: &[String],
) -> Result<MessagingSetupView, String> {
    let exe_norm = normalize_exe_path(&app_exe.to_string_lossy());
    let all = targets.iter().any(|t| t == "all");
    let all_skills = all || targets.iter().any(|t| t == "skills");
    let all_mcp = all || targets.iter().any(|t| t == "mcp");

    for (id, _, rel) in SKILL_TARGETS {
        if all_skills || targets.iter().any(|t| t == id) {
            let path = join_rel(home, rel);
            write_text_atomic(&path, EMBEDDED_MESSAGING_SKILL)?;
        }
    }

    for (id, _, rel) in MCP_TARGETS {
        if all_mcp || targets.iter().any(|t| t == id) {
            let path = join_rel(home, rel);
            match *id {
                "mcp-claude" => upsert_json_mcp(&path, &exe_norm, true)?,
                "mcp-agy" => upsert_json_mcp(&path, &exe_norm, false)?,
                "mcp-codex" => upsert_codex_mcp(&path, &exe_norm)?,
                _ => {}
            }
        }
    }

    Ok(messaging_setup_status_in(home, app_exe))
}

fn user_home_dir() -> Result<PathBuf, String> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .ok_or_else(|| "USERPROFILE is not set".into())
}

pub fn messaging_setup_status(app_exe: &std::path::Path) -> Result<MessagingSetupView, String> {
    let home = user_home_dir()?;
    Ok(messaging_setup_status_in(&home, app_exe))
}

pub fn apply_messaging_setup(
    app_exe: &std::path::Path,
    targets: &[String],
) -> Result<MessagingSetupView, String> {
    let home = user_home_dir()?;
    apply_messaging_setup_in(&home, app_exe, targets)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_projects() -> Vec<ProjectEntry> {
        vec![
            ProjectEntry {
                id: "uuid-claire".into(),
                name: "claire203-art".into(),
                path: r"G:\workspace\claire203-art".into(),
            },
            ProjectEntry {
                id: "uuid-astra".into(),
                name: "kuraneon-astra".into(),
                path: r"G:\workspace\kuraneon-astra".into(),
            },
            ProjectEntry {
                id: "uuid-koto".into(),
                name: "kotodama".into(),
                path: r"G:\workspace\kotodama".into(),
            },
        ]
    }

    #[test]
    fn resolves_by_name_case_insensitive_and_pane_id() {
        let projects = sample_projects();
        let alive = vec!["uuid-claire:claude".to_string(), "uuid-astra:claude".to_string()];

        let r = resolve_target(&projects, &alive, "claire203-art").unwrap();
        assert_eq!(r.pane_id, "uuid-claire:claude");
        assert_eq!(r.project_name.as_deref(), Some("claire203-art"));

        let r = resolve_target(&projects, &alive, "KURANEON-ASTRA").unwrap();
        assert_eq!(r.pane_id, "uuid-astra:claude");

        let r = resolve_target(&projects, &alive, "kotodama:bottom").unwrap();
        assert_eq!(r.pane_id, "uuid-koto:shell");

        let r = resolve_target(&projects, &alive, "uuid-claire:claude").unwrap();
        assert_eq!(r.pane_id, "uuid-claire:claude");
        assert_eq!(r.project_name.as_deref(), Some("claire203-art"));

        assert_eq!(
            resolve_target(&projects, &alive, "missing"),
            Err(ResolveError::UnknownSession)
        );
    }

    #[test]
    fn duplicate_names_prefer_unique_alive_or_report_ambiguous() {
        let projects = vec![
            ProjectEntry {
                id: "old-id".into(),
                name: "demo".into(),
                path: String::new(),
            },
            ProjectEntry {
                id: "new-id".into(),
                name: "demo".into(),
                path: String::new(),
            },
        ];
        // Neither alive -> ambiguous.
        assert_eq!(
            resolve_target(&projects, &[], "demo"),
            Err(ResolveError::AmbiguousTarget)
        );
        // Only new-id alive -> resolves to new-id.
        let alive = vec!["new-id:claude".into()];
        assert_eq!(
            resolve_target(&projects, &alive, "demo").unwrap().pane_id,
            "new-id:claude"
        );
    }

    #[test]
    fn rebinds_queued_messages_when_project_is_recreated() {
        let mut store = MessageStore::in_memory();
        let m = store
            .enqueue(
                "claire203-art".into(),
                "old-uuid:claude".into(),
                "kuraneon-astra".into(),
                Some("uuid-astra:claude".into()),
                "hello".into(),
                false,
                1000,
            )
            .unwrap();
        let recreated = vec![ProjectEntry {
            id: "brand-new-uuid".into(),
            name: "claire203-art".into(),
            path: String::new(),
        }];
        store.rebind_recreated_projects(&recreated);
        assert_eq!(store.get(&m.id).unwrap().to_pane, "brand-new-uuid:claude");
    }

    #[test]
    fn store_persists_across_reopen_and_tracks_delivery_and_ack() {
        let dir = std::env::temp_dir().join(format!("tc_msg_test_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("messages.json");

        let (m1, m2) = {
            let mut s = MessageStore::open(file.clone());
            let m1 = s
                .enqueue(
                    "claire203-art".into(),
                    "uuid-claire:claude".into(),
                    "mio".into(),
                    None,
                    "# Heading\n/path/to/file is safe!".into(),
                    true,
                    100,
                )
                .unwrap();
            let m2 = s
                .enqueue(
                    "claire203-art".into(),
                    "uuid-claire:claude".into(),
                    "kuraneon-astra".into(),
                    Some("uuid-astra:claude".into()),
                    "second message".into(),
                    false,
                    200,
                )
                .unwrap();
            // Only the FIFO head is offered for delivery.
            let heads = s.queued_heads();
            assert_eq!(heads.len(), 1);
            assert_eq!(heads[0].id, m1.id);

            s.mark_delivered(&m1.id, "uuid-claire:claude", 500).unwrap();
            // Turn guard blocks immediate second paste before new status arrives.
            assert!(!s.can_deliver_to_pane("uuid-claire:claude", 400, 1000));
            // Once a fresh status update arrives after delivery, next message may go.
            assert!(s.can_deliver_to_pane("uuid-claire:claude", 900, 1000));
            (m1, m2)
        };

        // Reopen from disk: m1 is Delivered, m2 is Queued.
        let mut s2 = MessageStore::open(file);
        assert_eq!(s2.get(&m1.id).unwrap().status, MessageStatus::Delivered);
        assert_eq!(s2.get(&m2.id).unwrap().status, MessageStatus::Queued);
        assert_eq!(s2.unread_count("uuid-claire:claude"), 2);

        // Acking all delivered marks m1 Acked but keeps m2 Queued!
        assert_eq!(s2.ack_all_delivered("uuid-claire:claude", 1500), 1);
        assert_eq!(s2.get(&m1.id).unwrap().status, MessageStatus::Acked);
        assert_eq!(s2.get(&m2.id).unwrap().status, MessageStatus::Queued);
        assert_eq!(s2.unread_count("uuid-claire:claude"), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn text_validation_allows_markdown_but_blocks_escape_sequences() {
        assert!(check_message_text("# Title\n/api/sessions\n!note").is_ok());
        assert_eq!(check_message_text("   "), Err("empty_input"));
        assert_eq!(
            check_message_text("bad\x1b[201~escape"),
            Err("control_characters")
        );
        assert_eq!(check_message_text("ctrl-c\x03"), Err("control_characters"));
    }

    #[test]
    fn envelope_never_starts_with_cli_command_prefix() {
        let mut s = MessageStore::in_memory();
        let m = s
            .enqueue(
                "kotodama".into(),
                "u:claude".into(),
                "kuraneon-astra".into(),
                None,
                "/slash-looking line\nsecond line".into(),
                false,
                1,
            )
            .unwrap();
        let env = format_envelope(&m);
        assert!(env.starts_with("[Conductor Message | from: kuraneon-astra | id: msg_"));
        assert!(env.ends_with("\n/slash-looking line\nsecond line"));
    }

    #[test]
    fn percent_decoding_handles_colon_and_utf8() {
        assert_eq!(percent_decode("abc%3Aclaude"), "abc:claude");
        assert_eq!(percent_decode("%E6%BE%AA"), "澪");
    }

    #[test]
    fn mcp_jsonrpc_handshake_and_tool_dispatch() {
        let init = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": "2024-11-05" }
        });
        let r = handle_mcp_jsonrpc(&init, Some("uuid-astra:claude"), &|_| {
            unreachable!()
        })
        .unwrap();
        assert_eq!(r["result"]["protocolVersion"], "2024-11-05");

        // Notifications return None.
        let notif = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
        assert!(handle_mcp_jsonrpc(&notif, None, &|_| unreachable!()).is_none());

        // tools/call send_message forwards caller_pane and returns content.
        let call = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "send_message",
                "arguments": { "to": "claire203-art", "text": "お願いします" }
            }
        });
        let r = handle_mcp_jsonrpc(&call, Some("uuid-astra:claude"), &|req| match req {
            RpcRequest::SendMessage {
                caller_pane,
                to,
                text,
                ..
            } => {
                assert_eq!(caller_pane.as_deref(), Some("uuid-astra:claude"));
                assert_eq!(to, "claire203-art");
                assert_eq!(text, "お願いします");
                Ok(RpcResponse::ok(json!({ "queued": true })))
            }
            _ => panic!("unexpected req"),
        })
        .unwrap();
        assert_eq!(r["result"]["isError"], false);
    }

    #[test]
    #[cfg(windows)]
    fn named_pipe_rpc_round_trip() {
        let pipe = format!(r"\\.\pipe\tc-test-rpc-{}", uuid::Uuid::new_v4().simple());
        start_rpc_server_on(pipe.clone(), |req| match req {
            RpcRequest::GetMessage { id, .. } => RpcResponse::ok(json!({ "id": id })),
            _ => RpcResponse::err("unexpected"),
        });
        std::thread::sleep(Duration::from_millis(50));
        let resp = call_rpc_on(
            &pipe,
            &RpcRequest::GetMessage {
                caller_pane: None,
                id: "msg_123".into(),
            },
        )
        .unwrap();
        assert!(resp.ok);
        assert_eq!(resp.data.unwrap()["id"], "msg_123");
    }

    #[test]
    fn setup_installs_skills_and_merges_mcp_configs_without_clobbering() {
        let home = std::env::temp_dir().join(format!("tc_setup_test_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(home.join(".codex")).unwrap();
        std::fs::create_dir_all(home.join(".gemini").join("config")).unwrap();

        // Pre-populate existing user configs with unrelated settings and comments.
        std::fs::write(
            home.join(".claude.json"),
            r#"{"numStartups": 42, "mcpServers": {"other-tool": {"command": "node", "args": ["a.js"]}}}"#,
        )
        .unwrap();
        std::fs::write(
            home.join(".codex").join("config.toml"),
            "# Top comment\nalternate_screen = \"never\"\n\n[mcp_servers.existing]\ncommand = \"foo\"\nargs = [\"bar\"]\n",
        )
        .unwrap();
        std::fs::write(
            home.join(".gemini").join("config").join("mcp_config.json"),
            r#"{"mcpServers": {"keep-me": {"url": "https://example.com/mcp"}}}"#,
        )
        .unwrap();

        let exe_v1 = PathBuf::from(r"C:\Users\alice\AppData\Local\Programs\terminal-conductor\terminal-conductor.exe");
        let initial = messaging_setup_status_in(&home, &exe_v1);
        assert!(initial.skills.iter().all(|s| s.state == SetupState::Missing));
        assert!(initial.mcp.iter().all(|m| m.state == SetupState::Missing));

        // Apply full setup.
        let after = apply_messaging_setup_in(&home, &exe_v1, &["all".into()]).unwrap();
        assert!(after.skills.iter().all(|s| s.state == SetupState::Installed));
        assert!(after.mcp.iter().all(|m| m.state == SetupState::Installed));

        // Verify unrelated settings were preserved in all 3 files.
        let claude_doc: Value =
            serde_json::from_str(&std::fs::read_to_string(home.join(".claude.json")).unwrap())
                .unwrap();
        assert_eq!(claude_doc["numStartups"], 42);
        assert_eq!(claude_doc["mcpServers"]["other-tool"]["command"], "node");
        assert_eq!(
            claude_doc["mcpServers"]["terminal-conductor"]["command"],
            "C:/Users/alice/AppData/Local/Programs/terminal-conductor/terminal-conductor.exe"
        );

        let agy_doc: Value = serde_json::from_str(
            &std::fs::read_to_string(home.join(".gemini").join("config").join("mcp_config.json"))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            agy_doc["mcpServers"]["keep-me"]["url"],
            "https://example.com/mcp"
        );
        assert_eq!(agy_doc["mcpServers"]["terminal-conductor"]["args"][0], "mcp");

        let codex_toml = std::fs::read_to_string(home.join(".codex").join("config.toml")).unwrap();
        assert!(codex_toml.contains("# Top comment"));
        assert!(codex_toml.contains("alternate_screen = \"never\""));
        assert!(codex_toml.contains("[mcp_servers.existing]"));
        assert_eq!(
            codex_toml.matches("[mcp_servers.terminal-conductor]").count(),
            1
        );

        // Moving the app executable marks MCP entries Outdated, and re-running updates in place.
        let exe_v2 = PathBuf::from(r"D:\Tools\terminal-conductor\terminal-conductor.exe");
        let moved = messaging_setup_status_in(&home, &exe_v2);
        assert!(moved.mcp.iter().all(|m| m.state == SetupState::Outdated));
        let updated = apply_messaging_setup_in(&home, &exe_v2, &["mcp".into()]).unwrap();
        assert!(updated.mcp.iter().all(|m| m.state == SetupState::Installed));
        let codex_toml_v2 =
            std::fs::read_to_string(home.join(".codex").join("config.toml")).unwrap();
        assert_eq!(
            codex_toml_v2
                .matches("[mcp_servers.terminal-conductor]")
                .count(),
            1
        );
        assert!(codex_toml_v2.contains("D:/Tools/terminal-conductor/terminal-conductor.exe"));

        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn expires_queued_messages_past_7_day_ttl_and_enforces_50_per_project_cap() {
        let mut s = MessageStore::in_memory();
        let old = s
            .enqueue(
                "koromo".into(),
                "uuid-koromo:claude".into(),
                "runar2".into(),
                None,
                "stale inquiry".into(),
                false,
                1_000,
            )
            .unwrap();
        let fresh_time = 1_000 + QUEUED_TTL_MS + 1;
        let expired = s.expire_stale(fresh_time);
        assert_eq!(expired.len(), 1);
        assert_eq!(expired[0].id, old.id);

        // Expired message is NOT offered for auto-delivery, but its body remains readable!
        assert!(s.queued_heads().is_empty());
        assert_eq!(s.unread_count("uuid-koromo:claude"), 0);
        let stored = s.get(&old.id).unwrap();
        assert_eq!(stored.status, MessageStatus::Expired);
        assert_eq!(stored.text, "stale inquiry");
        assert_eq!(stored.expired_at, Some(fresh_time));
        let (_, exp_list) = s.list_for_target("uuid-koromo:claude", MessageFilter::Expired);
        assert_eq!(exp_list.len(), 1);

        // Per-project active queued cap (50 messages).
        for i in 0..MAX_QUEUED_PER_PROJECT {
            s.enqueue(
                "koromo".into(),
                "uuid-koromo:claude".into(),
                "runar2".into(),
                None,
                format!("msg {i}"),
                false,
                fresh_time + i as u64,
            )
            .unwrap();
        }
        assert_eq!(
            s.enqueue(
                "koromo".into(),
                "uuid-koromo:claude".into(),
                "runar2".into(),
                None,
                "overflow".into(),
                false,
                fresh_time + 100,
            ),
            Err("queue_full")
        );
        // Another project still accepts messages freely.
        assert!(
            s.enqueue(
                "joka".into(),
                "uuid-joka:claude".into(),
                "runar2".into(),
                None,
                "ok for joka".into(),
                false,
                fresh_time + 101,
            )
            .is_ok()
        );
    }

    #[test]
    fn classifies_delivery_states_and_resolves_sender_from_cwd() {
        let (st, notice) =
            classify_delivery_state("koromo", "msg_1", None, "offline", true, 0);
        assert_eq!(st, "queued_no_session");
        assert!(notice.contains("セッション未起動"));

        let (st, _) =
            classify_delivery_state("koromo", "msg_2", Some("codex"), "working", true, 0);
        assert_eq!(st, "queued_busy");

        let (st, _) =
            classify_delivery_state("koromo", "msg_3", Some("claude"), "idle", false, 0);
        assert_eq!(st, "queued_busy");

        let (st, _) =
            classify_delivery_state("koromo", "msg_4", Some("agy"), "idle", true, 0);
        assert_eq!(st, "delivering");

        let projects = sample_projects();
        let (sender, pane) = resolve_sender_with_cwd(
            &projects,
            None,
            Some(r"g:\workspace\kuraneon-astra\src"),
            None,
            "local",
        );
        assert_eq!(sender, "kuraneon-astra");
        assert_eq!(pane.as_deref(), Some("uuid-astra:claude"));
    }
}
