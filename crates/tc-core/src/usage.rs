//! Per-project usage tracking (`usage.json`) across all AI CLIs.
//!
//! Records lightweight 30-day usage stamps per project:
//! - `last_used_at`: Unix millis of the latest interaction
//! - `active_days`: sorted `YYYY-MM-DD` (UTC) strings within the past 30 days
//!
//! On the first launch after upgrading, `backfill_from_sources` populates the
//! past 30 days from existing Claude Code, Codex CLI, Antigravity CLI
//! transcripts, `sessions.json`, and `messages.json` so the quick project
//! selector is populated immediately on day one.

use crate::history::{
    codex_session_meta, file_uris, mtime_ms, normalize_folder, parse_time_ms, Sources,
};
use crate::launch::claude_project_dir_name;
use crate::messaging::{ProjectEntry, SessionMessage};
use crate::store::{load_json, now_ms, save_json, SessionInfo};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

pub const USAGE_WINDOW_DAYS: i64 = 30;
pub const DAY_MS: i64 = 24 * 60 * 60 * 1000;
pub const USAGE_WINDOW_MS: i64 = USAGE_WINDOW_DAYS * DAY_MS;
const SAVE_THROTTLE_MS: i64 = 30_000;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProjectUsage {
    pub last_used_at: i64,
    #[serde(default)]
    pub active_days: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UsageDoc {
    version: u32,
    #[serde(default)]
    backfilled: bool,
    #[serde(default)]
    projects: BTreeMap<String, ProjectUsage>,
}

impl Default for UsageDoc {
    fn default() -> Self {
        Self {
            version: 1,
            backfilled: false,
            projects: BTreeMap::new(),
        }
    }
}

/// Extracts the project id prefix from `<projectId>:<role>`.
pub fn pane_project_id(pane_id: &str) -> Option<&str> {
    pane_id
        .rsplit_once(':')
        .map(|(id, _)| id)
        .filter(|id| !id.is_empty())
}

/// Formats `ts_ms` (Unix millis) as `YYYY-MM-DD` in UTC (matching JavaScript's
/// `new Date(ts).toISOString().slice(0, 10)`).
pub fn day_string_utc(ts_ms: i64) -> String {
    let days = ts_ms.div_euclid(DAY_MS);
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}")
}

/// Howard Hinnant's `civil_from_days` algorithm (inverse of `days_from_civil`).
fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u32;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d)
}

pub struct UsageStore {
    path: Option<PathBuf>,
    doc: UsageDoc,
    last_saved_ms: i64,
    dirty: bool,
}

impl UsageStore {
    pub fn open(path: PathBuf) -> Self {
        let mut doc: UsageDoc = load_json(&path).unwrap_or_default();
        if doc.version == 0 {
            doc.version = 1;
        }
        let mut store = Self {
            path: Some(path),
            doc,
            last_saved_ms: 0,
            dirty: false,
        };
        let now = now_ms() as i64;
        if store.prune(now) {
            store.save(now);
        }
        store
    }

    pub fn in_memory() -> Self {
        Self {
            path: None,
            doc: UsageDoc::default(),
            last_saved_ms: 0,
            dirty: false,
        }
    }

    pub fn is_backfilled(&self) -> bool {
        self.doc.backfilled
    }

    /// Prunes entries and active-day stamps older than the 30-day window.
    pub fn prune(&mut self, now_ms: i64) -> bool {
        let cutoff_ms = now_ms.saturating_sub(USAGE_WINDOW_MS);
        let cutoff_day = day_string_utc(cutoff_ms);
        let mut changed = false;
        let mut empty_ids = Vec::new();
        for (id, u) in &mut self.doc.projects {
            let before = u.active_days.len();
            u.active_days.retain(|d| d.as_str() >= cutoff_day.as_str());
            if u.active_days.len() != before {
                changed = true;
            }
            if u.last_used_at < cutoff_ms && u.active_days.is_empty() {
                empty_ids.push(id.clone());
            }
        }
        for id in empty_ids {
            self.doc.projects.remove(&id);
            changed = true;
        }
        changed
    }

    pub fn snapshot(&mut self, now_ms: i64) -> BTreeMap<String, ProjectUsage> {
        if self.prune(now_ms) {
            self.dirty = true;
        }
        self.doc.projects.clone()
    }

    /// Records an activity timestamp `ts_ms` for `project_id` if it falls
    /// within `[now_ms - 30d, now_ms]`. Returns `(changed, added_new_day)`.
    pub fn record_at(&mut self, project_id: &str, ts_ms: i64, now_ms: i64) -> (bool, bool) {
        let id = project_id.trim();
        let cutoff_ms = now_ms.saturating_sub(USAGE_WINDOW_MS);
        if id.is_empty() || ts_ms <= 0 || ts_ms < cutoff_ms {
            return (false, false);
        }
        let clamped = ts_ms.min(now_ms);
        let day = day_string_utc(clamped);
        let cutoff_day = day_string_utc(cutoff_ms);
        if day < cutoff_day {
            return (false, false);
        }
        let entry = self.doc.projects.entry(id.to_string()).or_default();
        let mut changed = false;
        let mut new_day = false;
        if clamped > entry.last_used_at {
            entry.last_used_at = clamped;
            changed = true;
        }
        if let Err(pos) = entry.active_days.binary_search(&day) {
            entry.active_days.insert(pos, day);
            changed = true;
            new_day = true;
        }
        if changed {
            self.dirty = true;
        }
        (changed, new_day)
    }

    /// Marks `project_id` as used at `now_ms`, saving immediately when
    /// `force_save` is true or a new calendar day stamp was added.
    pub fn touch(&mut self, project_id: &str, now_ms: i64, force_save: bool) -> bool {
        let pruned = self.prune(now_ms);
        let (changed, new_day) = self.record_at(project_id, now_ms, now_ms);
        if pruned || changed {
            let important = force_save || new_day;
            if important || now_ms.saturating_sub(self.last_saved_ms) >= SAVE_THROTTLE_MS {
                self.save(now_ms);
            } else {
                self.dirty = true;
            }
        }
        changed
    }

    pub fn forget(&mut self, project_id: &str) {
        if self.doc.projects.remove(project_id).is_some() {
            self.save(now_ms() as i64);
        }
    }

    pub fn save(&mut self, now_ms: i64) {
        if let Some(ref p) = self.path {
            let _ = save_json(p, &self.doc);
        }
        self.last_saved_ms = now_ms;
        self.dirty = false;
    }

    pub fn save_if_dirty(&mut self) {
        if self.dirty {
            self.save(now_ms() as i64);
        }
    }

    /// One-time 30-day backfill across `sessions.json`, `messages.json`,
    /// Claude Code, Codex CLI, and Antigravity CLI conversation transcripts.
    pub fn backfill_from_sources(
        &mut self,
        projects: &[ProjectEntry],
        sessions: &HashMap<String, SessionInfo>,
        messages: &[SessionMessage],
        sources: &Sources,
        now_ms: i64,
    ) {
        let cutoff_ms = now_ms.saturating_sub(USAGE_WINDOW_MS);
        let known_ids: HashSet<&str> = projects.iter().map(|p| p.id.as_str()).collect();
        let mut by_folder: HashMap<String, Vec<String>> = HashMap::new();
        for p in projects {
            let norm = normalize_folder(&p.path);
            if !norm.is_empty() {
                by_folder.entry(norm).or_default().push(p.id.clone());
            }
        }

        // 1. Existing Claude hook timestamps in sessions.json.
        for (pane_id, info) in sessions {
            if let Some(pid) = pane_project_id(pane_id).filter(|id| known_ids.contains(id)) {
                if let Some(ts) = info.last_activity_at {
                    self.record_at(pid, ts as i64, now_ms);
                }
            }
        }

        // 2. Recent inter-session messages in messages.json.
        for m in messages {
            if let Some(pid) = pane_project_id(&m.to_pane).filter(|id| known_ids.contains(id)) {
                self.record_at(pid, m.created_at as i64, now_ms);
                if let Some(d) = m.delivered_at {
                    self.record_at(pid, d as i64, now_ms);
                }
            }
            if let Some(pid) = m
                .from_pane
                .as_deref()
                .and_then(pane_project_id)
                .filter(|id| known_ids.contains(id))
            {
                self.record_at(pid, m.created_at as i64, now_ms);
            }
        }

        // 3. Claude Code transcripts per registered project folder.
        if let Some(ref claude_root) = sources.claude_projects {
            for p in projects {
                if p.path.trim().is_empty() {
                    continue;
                }
                let dir = claude_root.join(claude_project_dir_name(&p.path));
                let Ok(entries) = std::fs::read_dir(&dir) else {
                    continue;
                };
                for e in entries.flatten() {
                    let path = e.path();
                    if path.extension().is_some_and(|x| x == "jsonl") {
                        if let Ok(meta) = e.metadata() {
                            let ts = mtime_ms(&meta);
                            if ts >= cutoff_ms {
                                self.record_at(&p.id, ts, now_ms);
                            }
                        }
                    }
                }
            }
        }

        // 4. Codex CLI session files modified within the last 30 days.
        if let Some(ref codex_root) = sources.codex_sessions {
            if !by_folder.is_empty() && codex_root.is_dir() {
                let mut recent_files = Vec::new();
                collect_recent_codex_files(codex_root, cutoff_ms, &mut recent_files);
                for (ts, path) in recent_files {
                    if let Some(cwd) = codex_cwd_for_file(&path) {
                        let norm = normalize_folder(&cwd);
                        if let Some(ids) = by_folder.get(&norm) {
                            for id in ids {
                                self.record_at(id, ts, now_ms);
                            }
                        }
                    }
                }
            }
        }

        // 5. Antigravity CLI conversation_summaries.db rows within the last 30 days.
        if let Some(ref agy_db) = sources.agy_summaries {
            if !by_folder.is_empty() && agy_db.is_file() {
                backfill_agy(self, agy_db, &by_folder, cutoff_ms, now_ms);
            }
        }

        self.prune(now_ms);
        self.doc.backfilled = true;
        self.save(now_ms);
    }
}

fn collect_recent_codex_files(dir: &Path, cutoff_ms: i64, out: &mut Vec<(i64, PathBuf)>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let path = e.path();
        let Ok(ft) = e.file_type() else {
            continue;
        };
        if ft.is_dir() {
            collect_recent_codex_files(&path, cutoff_ms, out);
        } else if ft.is_file() {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if !name.ends_with(".jsonl") && !name.ends_with(".jsonl.zst") {
                continue;
            }
            let Ok(meta) = e.metadata() else {
                continue;
            };
            let ts = mtime_ms(&meta);
            if ts >= cutoff_ms {
                out.push((ts, path));
            }
        }
    }
}

fn codex_cwd_for_file(path: &Path) -> Option<String> {
    if path.extension().is_some_and(|e| e == "zst") {
        let f = std::fs::File::open(path).ok()?;
        let dec = zstd::Decoder::new(f).ok()?;
        let mut r = BufReader::new(dec);
        let mut line = String::new();
        for _ in 0..8 {
            line.clear();
            if r.read_line(&mut line).ok()? == 0 {
                break;
            }
            if !line.contains("\"session_meta\"") {
                continue;
            }
            let v: Value = serde_json::from_str(&line).ok()?;
            let p = &v["payload"];
            if p.get("source").and_then(|s| s.get("subagent")).is_some() {
                return None;
            }
            let cwd = p.get("cwd").and_then(|x| x.as_str())?;
            let stripped = cwd
                .strip_prefix(r"\\?\UNC\")
                .map(|s| format!(r"\\{s}"))
                .or_else(|| cwd.strip_prefix(r"\\?\").map(str::to_string))
                .unwrap_or_else(|| cwd.to_string());
            if !stripped.is_empty() {
                return Some(stripped);
            }
        }
        return None;
    }
    codex_session_meta(path).map(|(_, cwd)| cwd)
}

fn backfill_agy(
    store: &mut UsageStore,
    db_path: &Path,
    by_folder: &HashMap<String, Vec<String>>,
    cutoff_ms: i64,
    now_ms: i64,
) {
    let Ok(src) = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY) else {
        return;
    };
    let Ok(mut stmt) = src.prepare(
        "SELECT workspace_uris, last_modified_time
         FROM conversation_summaries WHERE coalesce(nesting_depth, 0) = 0",
    ) else {
        return;
    };
    let Ok(rows) = stmt.query_map([], |r| {
        Ok((
            r.get::<_, Option<String>>(0)?.unwrap_or_default(),
            r.get::<_, Option<String>>(1)?.unwrap_or_default(),
        ))
    }) else {
        return;
    };
    for row in rows.flatten() {
        let (uris, modified) = row;
        let Some(ts) = parse_time_ms(&modified) else {
            continue;
        };
        if ts < cutoff_ms {
            continue;
        }
        for uri_path in file_uris(&uris) {
            let norm = normalize_folder(&uri_path);
            if let Some(ids) = by_folder.get(&norm) {
                for id in ids {
                    store.record_at(id, ts, now_ms);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::params;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("tc-usage-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn formats_utc_days_identically_to_iso_dates() {
        assert_eq!(day_string_utc(0), "1970-01-01");
        assert_eq!(
            day_string_utc(parse_time_ms("2024-02-29 23:59:59+00:00").unwrap()),
            "2024-02-29"
        );
        assert_eq!(
            day_string_utc(parse_time_ms("2027-01-02 12:34:56+00:00").unwrap()),
            "2027-01-02"
        );
    }

    #[test]
    fn deduplicates_same_day_stamps_and_prunes_past_30_days() {
        let mut store = UsageStore::in_memory();
        let day0 = parse_time_ms("2026-12-01 10:00:00+00:00").unwrap();
        let day15 = day0 + 15 * DAY_MS;
        let day31 = day0 + 31 * DAY_MS;

        // Multiple touches on the same calendar day count as a single activeDay stamp.
        store.record_at("p1", day15, day15);
        store.record_at("p1", day15 + 3_600_000, day15 + 3_600_000);
        let snap = store.snapshot(day15 + 3_600_000);
        assert_eq!(snap["p1"].active_days, vec!["2026-12-16".to_string()]);
        assert_eq!(snap["p1"].last_used_at, day15 + 3_600_000);

        // Record an older project at day0, then advance past 30 days to day31.
        let mut store2 = UsageStore::in_memory();
        store2.record_at("stale", day0, day0);
        store2.record_at("active", day0, day0);
        store2.record_at("active", day15, day15);
        let snap2 = store2.snapshot(day31);
        assert!(!snap2.contains_key("stale"));
        assert_eq!(snap2["active"].active_days, vec!["2026-12-16".to_string()]);
    }

    #[test]
    fn backfills_claude_codex_and_agy_within_30_days() {
        let root = tmp("backfill");
        let now = parse_time_ms("2027-01-02 12:00:00+00:00").unwrap();

        let projects = vec![
            ProjectEntry {
                id: "proj-claude".into(),
                name: "alpha".into(),
                path: r"G:\workspace\alpha".into(),
            },
            ProjectEntry {
                id: "proj-codex".into(),
                name: "beta".into(),
                path: r"G:\workspace\beta".into(),
            },
            ProjectEntry {
                id: "proj-agy".into(),
                name: "koromo".into(),
                path: r"G:\workspace\koromo".into(),
            },
            ProjectEntry {
                id: "proj-old".into(),
                name: "ancient".into(),
                path: r"G:\workspace\ancient".into(),
            },
        ];

        // Claude transcript (recent file mtime = actual now on disk, so test with real now_ms if needed,
        // or check Agy timestamps + real-mtime Claude & Codex files).
        let real_now = crate::store::now_ms() as i64;

        let claude_dir = root
            .join("claude")
            .join(claude_project_dir_name(r"G:\workspace\alpha"));
        std::fs::create_dir_all(&claude_dir).unwrap();
        std::fs::write(claude_dir.join("s1.jsonl"), "{}\n").unwrap();

        let codex_dir = root.join("codex").join("2027").join("01").join("02");
        std::fs::create_dir_all(&codex_dir).unwrap();
        std::fs::write(
            codex_dir.join("rollout-1.jsonl"),
            "{\"type\":\"session_meta\",\"payload\":{\"id\":\"c1\",\"cwd\":\"G:/workspace/beta/\"}}\n",
        )
        .unwrap();

        let agy_db = root.join("conversation_summaries.db");
        let conn = Connection::open(&agy_db).unwrap();
        conn.execute_batch(
            "CREATE TABLE conversation_summaries (
                conversation_id TEXT,
                workspace_uris TEXT,
                last_modified_time TEXT,
                nesting_depth INTEGER
            );",
        )
        .unwrap();
        let recent_day_1 = day_string_utc(real_now - 2 * DAY_MS);
        let recent_day_2 = day_string_utc(real_now - 5 * DAY_MS);
        let ancient_day = day_string_utc(real_now - 45 * DAY_MS);
        conn.execute(
            "INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, 0)",
            params![
                "a1",
                r#"["file:///G:/workspace/koromo"]"#,
                format!("{recent_day_1} 09:00:00+00:00")
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, 0)",
            params![
                "a2",
                r#"["file:///g:/workspace/koromo/"]"#,
                format!("{recent_day_2} 09:00:00+00:00")
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, 0)",
            params![
                "a-old",
                r#"["file:///G:/workspace/ancient"]"#,
                format!("{ancient_day} 09:00:00+00:00")
            ],
        )
        .unwrap();
        drop(conn);

        let sources = Sources {
            claude_projects: Some(root.join("claude")),
            codex_sessions: Some(root.join("codex")),
            codex_index: None,
            agy_summaries: Some(agy_db),
        };

        let mut store = UsageStore::open(root.join("usage.json"));
        assert!(!store.is_backfilled());
        store.backfill_from_sources(&projects, &HashMap::new(), &[], &sources, real_now);
        assert!(store.is_backfilled());

        let snap = store.snapshot(real_now);
        assert!(snap.contains_key("proj-claude"));
        assert!(snap.contains_key("proj-codex"));
        assert_eq!(snap["proj-agy"].active_days.len(), 2);
        assert!(!snap.contains_key("proj-old"));
        let _ = now;
        let _ = std::fs::remove_dir_all(&root);
    }
}
