mod remote;
mod updater;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tauri::ipc::{Channel, InvokeResponseBody};
use tauri::{AppHandle, Emitter, Manager, State};
use tc_core::launch::{
    Launcher, ShellKind, claude_continue_line, claude_start_line, folder_has_transcripts,
    transcript_exists,
};
use tc_core::endpoints::{
    Endpoint, ServerManager, codex_resume_line, codex_start_line, sync_codex_profiles,
    validate_endpoints,
};
use tc_core::history::{Agent, HistoryIndex, Hit, Progress, Sources, is_safe_id};
use tc_core::images::{ImageItem, ImageRegistry};
use tc_core::pty::{PaneEvents, PtyManager};
use tc_core::status::{HookMessage, StatusUpdate, interpret};
use tc_core::store::{SessionInfo, SessionStore, load_json, now_ms, save_json};
use tc_core::usage::{ProjectUsage, UsageStore, pane_project_id};

pub use tc_core::hook::run_hook_client;
pub use tc_core::messaging::{
    MessagingSetupView, apply_messaging_setup, messaging_setup_status, run_mcp_client,
    run_msg_client,
};

struct AppState {
    pty: PtyManager,
    sessions: Arc<Mutex<SessionStore>>,
    usage: Arc<Mutex<UsageStore>>,
    launcher: Launcher,
    data_dir: PathBuf,
    /// The conversation search index. Lives in the local (non-roaming)
    /// app data folder and is opened only once the user turns search on.
    history_path: PathBuf,
    history: Mutex<Option<Arc<HistoryIndex>>>,
    /// Media the AI mentioned, per top pane (see tc_core::images).
    images: Arc<Mutex<ImageRegistry>>,
    image_scans: ImageScans,
    /// Working folder each pane was started in, for looking up Antigravity
    /// transcripts on OSC 7501 status updates.
    pane_cwds: Arc<Mutex<std::collections::HashMap<String, String>>>,
    /// Configured local LLM endpoints (Codex profiles).
    endpoints: Arc<Mutex<Vec<Endpoint>>>,
    /// Local LLM servers started by Terminal Conductor (stopped on exit).
    servers: Arc<ServerManager>,
    remote: Arc<remote::Remote>,
}

/// Work for the image panel, done on one worker thread.
#[derive(PartialEq)]
enum ImageJob {
    /// Read new lines of a top pane's Claude Code transcript.
    Transcript { pane_id: String, session_id: String },
    /// Read new lines of the latest Antigravity CLI transcript for `cwd`.
    AgyTranscript { pane_id: String, cwd: String },
    /// Read new lines of the latest Codex CLI transcript for `cwd`.
    CodexTranscript { pane_id: String, cwd: String },
    /// A `file://` link from some pane's output, for the project's panel.
    Link { pane_id: String, uri: String },
}

/// Queues the image panel's work onto one worker thread.
#[derive(Clone)]
struct ImageScans(std::sync::mpsc::Sender<ImageJob>);

impl ImageScans {
    fn start(app: AppHandle, images: Arc<Mutex<ImageRegistry>>) -> Self {
        let (tx, rx) = std::sync::mpsc::channel::<ImageJob>();
        let _ = std::thread::Builder::new()
            .name("image-scan".into())
            .spawn(move || {
                while let Ok(first) = rx.recv() {
                    // Hooks come in bursts; scan each pane once per burst.
                    let mut batch = vec![first];
                    while let Ok(more) = rx.try_recv() {
                        if !batch.contains(&more) {
                            batch.push(more);
                        }
                    }
                    for job in batch {
                        let changed = match job {
                            ImageJob::Transcript { pane_id, session_id } => {
                                let Some(mut job) = images.lock().begin_scan(&pane_id, &session_id) else {
                                    continue;
                                };
                                let found = job.run();
                                images.lock().finish_scan(job, found).map(|items| (pane_id, items))
                            }
                            ImageJob::AgyTranscript { pane_id, cwd } => {
                                let Some((conv_id, path)) =
                                    tc_core::history::latest_agy_conversation(&cwd)
                                else {
                                    continue;
                                };
                                let Some(mut job) = images
                                    .lock()
                                    .begin_agy_scan(&pane_id, &conv_id, path, &cwd)
                                else {
                                    continue;
                                };
                                let found = job.run();
                                images.lock().finish_scan(job, found).map(|items| (pane_id, items))
                            }
                            ImageJob::CodexTranscript { pane_id, cwd } => {
                                let Some((conv_id, path)) =
                                    tc_core::history::latest_codex_conversation(&cwd)
                                else {
                                    continue;
                                };
                                let Some(mut job) = images
                                    .lock()
                                    .begin_codex_scan(&pane_id, &conv_id, path, &cwd)
                                else {
                                    continue;
                                };
                                let found = job.run();
                                images.lock().finish_scan(job, found).map(|items| (pane_id, items))
                            }
                            ImageJob::Link { pane_id, uri } => {
                                // Linked files are absolute; no folder needed.
                                let Some(r) = tc_core::images::extract_candidates(&uri)
                                    .first()
                                    .and_then(|c| tc_core::images::resolve(c, ""))
                                else {
                                    continue;
                                };
                                images.lock().add_linked(&pane_id, r).map(|items| (pane_id, items))
                            }
                        };
                        if let Some((pane_id, items)) = changed {
                            let _ = app.emit("images-changed", ImagesChanged { pane_id, items });
                        }
                    }
                }
            });
        Self(tx)
    }

    /// Only the top pane is watched: the panel shows what the AI there wrote.
    fn request(&self, pane_id: &str, session_id: &str) {
        if pane_id.ends_with(":claude") {
            let _ = self.0.send(ImageJob::Transcript {
                pane_id: pane_id.to_string(),
                session_id: session_id.to_string(),
            });
        }
    }

    /// A file link from any pane of a project goes to the project's panel
    /// (which belongs to the top pane). Repeats are dropped here, before any
    /// file system access.
    fn link(&self, images: &Mutex<ImageRegistry>, pane_id: &str, uri: &str) {
        let Some((project, _)) = pane_id.rsplit_once(':') else { return };
        let target = format!("{project}:claude");
        let lower = uri.to_ascii_lowercase();
        if !tc_core::images::EXTENSIONS.iter().any(|e| lower.ends_with(&format!(".{e}"))) {
            return;
        }
        if images.lock().first_link(&target, uri) {
            let _ = self.0.send(ImageJob::Link { pane_id: target, uri: uri.to_string() });
        }
    }

    /// Scans now and again shortly after: the Stop hook can arrive before
    /// Claude Code has appended its final reply to the transcript.
    fn request_settled(&self, pane_id: &str, session_id: &str) {
        self.request(pane_id, session_id);
        if !pane_id.ends_with(":claude") {
            return;
        }
        let (tx, pane, session) = (self.0.clone(), pane_id.to_string(), session_id.to_string());
        let _ = std::thread::Builder::new().name("image-rescan".into()).spawn(move || {
            for delay in [800, 3000] {
                std::thread::sleep(std::time::Duration::from_millis(delay));
                let job = ImageJob::Transcript { pane_id: pane.clone(), session_id: session.clone() };
                if tx.send(job).is_err() {
                    return;
                }
            }
        });
    }

    fn request_agy(&self, pane_id: &str, cwd: &str) {
        let Some((project, _)) = pane_id.rsplit_once(':') else { return };
        let target = format!("{project}:claude");
        let _ = self.0.send(ImageJob::AgyTranscript {
            pane_id: target,
            cwd: cwd.to_string(),
        });
    }

    /// Scans now and again shortly after `done`, in case Antigravity is still
    /// flushing its final reply to `transcript.jsonl`.
    fn request_agy_settled(&self, pane_id: &str, cwd: &str) {
        let Some((project, _)) = pane_id.rsplit_once(':') else { return };
        let target = format!("{project}:claude");
        let _ = self.0.send(ImageJob::AgyTranscript {
            pane_id: target.clone(),
            cwd: cwd.to_string(),
        });
        let (tx, cwd) = (self.0.clone(), cwd.to_string());
        let _ = std::thread::Builder::new().name("image-rescan-agy".into()).spawn(move || {
            for delay in [800, 3000] {
                std::thread::sleep(std::time::Duration::from_millis(delay));
                let job = ImageJob::AgyTranscript { pane_id: target.clone(), cwd: cwd.clone() };
                if tx.send(job).is_err() {
                    return;
                }
            }
        });
    }

    fn request_codex(&self, pane_id: &str, cwd: &str) {
        let Some((project, _)) = pane_id.rsplit_once(':') else { return };
        let target = format!("{project}:claude");
        let _ = self.0.send(ImageJob::CodexTranscript {
            pane_id: target,
            cwd: cwd.to_string(),
        });
    }

    /// Scans now and again shortly after `done`/`idle`, in case Codex is still
    /// flushing its final reply to its session `.jsonl`.
    fn request_codex_settled(&self, pane_id: &str, cwd: &str) {
        let Some((project, _)) = pane_id.rsplit_once(':') else { return };
        let target = format!("{project}:claude");
        let _ = self.0.send(ImageJob::CodexTranscript {
            pane_id: target.clone(),
            cwd: cwd.to_string(),
        });
        let (tx, cwd) = (self.0.clone(), cwd.to_string());
        let _ = std::thread::Builder::new().name("image-rescan-codex".into()).spawn(move || {
            for delay in [800, 3000] {
                std::thread::sleep(std::time::Duration::from_millis(delay));
                let job = ImageJob::CodexTranscript { pane_id: target.clone(), cwd: cwd.clone() };
                if tx.send(job).is_err() {
                    return;
                }
            }
        });
    }
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ImagesChanged {
    pane_id: String,
    items: Vec<ImageItem>,
}

struct EventBridge {
    app: AppHandle,
    images: Arc<Mutex<ImageRegistry>>,
    scans: ImageScans,
    pane_cwds: Arc<Mutex<std::collections::HashMap<String, String>>>,
    endpoints: Arc<Mutex<Vec<Endpoint>>>,
    usage: Arc<Mutex<UsageStore>>,
    remote: Arc<remote::Remote>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct PaneExit {
    pane_id: String,
    exit_code: Option<u32>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ProgramStatusEvent {
    pane_id: String,
    payload: String,
    endpoint_label: Option<String>,
}

impl PaneEvents for EventBridge {
    fn on_program_status(&self, pane_id: &str, payload: &str) {
        self.remote.on_program_status(pane_id, payload);
        if let Some(project_id) = pane_project_id(pane_id) {
            self.usage.lock().touch(project_id, now_ms() as i64, false);
        }
        let fields = tc_core::remote::program_fields(payload);
        let app_kind = fields.get("app").copied();
        let mut endpoint_label = None;
        if let Some(cwd) = self.pane_cwds.lock().get(pane_id).cloned() {
            match (app_kind, fields.get("state").copied()) {
                (Some("antigravity"), Some("working" | "blocked")) => {
                    self.scans.request_agy(pane_id, &cwd);
                }
                (Some("antigravity"), Some("done")) => {
                    self.scans.request_agy_settled(pane_id, &cwd);
                }
                (Some("codex"), Some("working" | "blocked")) => {
                    self.scans.request_codex(pane_id, &cwd);
                }
                (Some("codex"), Some("done" | "idle")) => {
                    self.scans.request_codex_settled(pane_id, &cwd);
                }
                _ => {}
            }
            if app_kind == Some("codex")
                && let Some((Some(prov), model)) =
                    tc_core::history::latest_codex_provider_and_model(&cwd)
            {
                endpoint_label = self
                    .endpoints
                    .lock()
                    .iter()
                    .find(|e| e.id == prov)
                    .map(|ep| ep.display_for(model.as_deref()));
            }
        }
        let _ = self.app.emit(
            "program-status",
            ProgramStatusEvent {
                pane_id: pane_id.to_string(),
                payload: payload.to_string(),
                endpoint_label,
            },
        );
    }

    fn on_file_link(&self, pane_id: &str, uri: &str) {
        self.scans.link(&self.images, pane_id, uri);
    }

    fn on_exit(&self, pane_id: &str, exit_code: Option<u32>) {
        self.remote.pane_exited(&self.app, pane_id);
        let _ = self.app.emit(
            "pane-exit",
            PaneExit {
                pane_id: pane_id.to_string(),
                exit_code,
            },
        );
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct InitData {
    data_dir: String,
    claude_path: Option<String>,
    projects: Value,
    workspace: Value,
    settings: Value,
    notes: Value,
    sessions: std::collections::HashMap<String, SessionInfo>,
    usage: std::collections::BTreeMap<String, ProjectUsage>,
    endpoints: Vec<Endpoint>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct EndpointProgress {
    pane_id: String,
    endpoint_id: String,
    label: String,
    model: String,
    /// "starting" | "loading" | "ready" | "error"
    stage: String,
    elapsed_secs: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

fn file(state: &AppState, name: &str) -> PathBuf {
    state.data_dir.join(name)
}

#[tauri::command]
fn app_init(state: State<'_, AppState>) -> InitData {
    let projects = load_json(&file(&state, "projects.json")).unwrap_or(Value::Null);
    let sessions = state.sessions.lock().map.clone();
    let now = now_ms() as i64;
    let usage = {
        let needs_backfill = !state.usage.lock().is_backfilled();
        if needs_backfill {
            let entries = tc_core::messaging::projects_from_value(&projects);
            let messages = state.remote.all_messages();
            let sources = Sources::detect();
            state
                .usage
                .lock()
                .backfill_from_sources(&entries, &sessions, &messages, &sources, now);
        }
        state.usage.lock().snapshot(now)
    };
    InitData {
        data_dir: state.data_dir.to_string_lossy().to_string(),
        claude_path: state
            .launcher
            .claude_exe
            .as_ref()
            .map(|p| p.to_string_lossy().to_string()),
        projects,
        workspace: load_json(&file(&state, "workspace.json")).unwrap_or(Value::Null),
        settings: load_json(&file(&state, "settings.json")).unwrap_or(Value::Null),
        notes: load_json(&file(&state, "notes.json")).unwrap_or(Value::Null),
        sessions,
        usage,
        endpoints: state.endpoints.lock().clone(),
    }
}

#[tauri::command]
fn usage_touch(state: State<'_, AppState>, project_id: String) {
    state.usage.lock().touch(&project_id, now_ms() as i64, true);
}

#[tauri::command]
fn usage_forget(state: State<'_, AppState>, project_id: String) {
    state.usage.lock().forget(&project_id);
}

#[tauri::command]
fn save_doc(state: State<'_, AppState>, name: String, value: Value) -> Result<(), String> {
    if !matches!(name.as_str(), "projects" | "workspace" | "settings" | "notes") {
        return Err(format!("unknown document {name}"));
    }
    save_json(&file(&state, &format!("{name}.json")), &value)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EnsureArgs {
    pane_id: String,
    cwd: String,
    shell: String,
    cols: u16,
    rows: u16,
    /// Start Claude Code in the pane right after the shell, and how.
    #[serde(default)]
    launch: Option<LaunchMode>,
}

/// How to start Claude Code in a pane.
#[derive(Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
enum LaunchMode {
    /// Resume the pane's saved conversation, or start a new one.
    Resume,
    /// Like `Resume`, but on the pane's first launch continue the folder's
    /// latest conversation (e.g. one started in another terminal).
    ResumeOrContinue,
    /// Continue the folder's latest conversation.
    Continue,
    /// Always start a new conversation.
    New,
}

/// Starts the pane's process if it isn't running. Returns true if spawned.
#[tauri::command]
fn pane_ensure(state: State<'_, AppState>, args: EnsureArgs) -> Result<bool, String> {
    if state.pty.is_alive(&args.pane_id) {
        return Ok(false);
    }
    if !std::path::Path::new(&args.cwd).is_dir() {
        return Err(format!("Folder not found: {}", args.cwd));
    }
    let spec = state.launcher.shell_spec(
        &args.pane_id,
        &args.cwd,
        ShellKind::parse(&args.shell),
        args.cols,
        args.rows,
    );
    state.pty.spawn(spec)?;
    state.remote.pane_started(&args.pane_id);
    state.pane_cwds.lock().insert(args.pane_id.clone(), args.cwd.clone());
    if let Some(mode) = args.launch {
        launch_claude(&state, &args.pane_id, &args.cwd, mode)?;
    }
    Ok(true)
}

/// Types the Claude Code command into the pane's shell.
fn launch_claude(state: &AppState, pane_id: &str, cwd: &str, mode: LaunchMode) -> Result<(), String> {
    state.remote.check_user_write(pane_id)?;
    let mut store = state.sessions.lock();
    let entry = store.map.entry(pane_id.to_string()).or_default();
    let resumable = if mode == LaunchMode::New {
        None
    } else {
        entry.session_id.clone().filter(|id| transcript_exists(id))
    };
    let first_time = entry.session_id.is_none();
    let line = match (mode, resumable) {
        (LaunchMode::Continue, _) => claude_continue_line(),
        (_, Some(id)) => claude_start_line(&id, true),
        // The session id arrives with the SessionStart hook.
        (LaunchMode::ResumeOrContinue, None) if first_time && folder_has_transcripts(cwd) => {
            claude_continue_line()
        }
        _ => {
            let id = uuid::Uuid::new_v4().to_string();
            entry.session_id = Some(id.clone());
            entry.last_assistant_message = None;
            entry.session_title = None;
            claude_start_line(&id, false)
        }
    };
    store.save();
    drop(store);
    state.pty.write(pane_id, line.as_bytes())
}

/// Starts Claude Code in an already running pane (the "Resume" button).
#[tauri::command]
fn claude_launch(
    state: State<'_, AppState>,
    pane_id: String,
    cwd: String,
    mode: LaunchMode,
) -> Result<(), String> {
    launch_claude(&state, &pane_id, &cwd, mode)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ResumeOption {
    /// "claude", "codex" or "agy".
    agent: &'static str,
    /// Conversation id to resume; None means Claude `--continue`.
    id: Option<String>,
    /// Unix millis of the conversation's last activity (used for ordering).
    updated: i64,
    /// Local endpoint id when this is a local-LLM Codex conversation.
    #[serde(skip_serializing_if = "Option::is_none")]
    provider: Option<String>,
    /// Model name recorded in the conversation (for local Codex).
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    /// Human-readable label for local endpoints (e.g. "glimmer Q4 (local)").
    #[serde(skip_serializing_if = "Option::is_none")]
    label: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ResumeInfo {
    /// The pane's saved Claude conversation, if it can be resumed.
    session_id: Option<String>,
    /// Claude Code has conversations for this folder (so --continue works).
    can_continue: bool,
    /// Resumable conversations across Claude, Codex and Antigravity, newest first.
    options: Vec<ResumeOption>,
}

/// What a pane could resume, for offering a button instead of auto-starting.
#[tauri::command]
fn claude_resume_info(state: State<'_, AppState>, pane_id: String, cwd: String) -> ResumeInfo {
    let session_id = state
        .sessions
        .lock()
        .map
        .get(&pane_id)
        .and_then(|e| e.session_id.clone())
        .filter(|id| transcript_exists(id));
    let can_continue = folder_has_transcripts(&cwd);

    let mut options = Vec::new();
    if session_id.is_some() || can_continue {
        let updated = tc_core::launch::latest_claude_mtime(session_id.as_deref(), &cwd).unwrap_or(0);
        options.push(ResumeOption {
            agent: "claude",
            id: session_id.clone(),
            updated,
            provider: None,
            model: None,
            label: None,
        });
    }
    if let Some((id, updated)) = tc_core::history::latest_agy_conversation_info(&cwd) {
        options.push(ResumeOption {
            agent: "agy",
            id: Some(id),
            updated,
            provider: None,
            model: None,
            label: None,
        });
    }
    let endpoints = state.endpoints.lock().clone();
    let ep_ids: Vec<String> = endpoints.iter().map(|e| e.id.clone()).collect();
    for c in tc_core::history::latest_codex_conversations_info(&cwd, &ep_ids) {
        let label = c.provider.as_deref().and_then(|prov| {
            endpoints
                .iter()
                .find(|e| e.id == prov)
                .map(|ep| ep.display_for(c.model.as_deref()))
        });
        options.push(ResumeOption {
            agent: "codex",
            id: Some(c.id),
            updated: c.updated,
            provider: c.provider,
            model: c.model,
            label,
        });
    }
    options.sort_unstable_by_key(|o| std::cmp::Reverse(o.updated));

    ResumeInfo {
        session_id,
        can_continue,
        options,
    }
}

/// Validates and saves local LLM endpoints, writes `~/.codex/<id>.config.toml`
/// for each, and updates shell alias init files.
#[tauri::command]
fn endpoints_save(state: State<'_, AppState>, endpoints: Vec<Endpoint>) -> Result<Vec<Endpoint>, String> {
    validate_endpoints(&endpoints)?;
    let prev = state.endpoints.lock().clone();
    sync_codex_profiles(&prev, &endpoints)?;
    save_json(&file(&state, "endpoints.json"), &endpoints)?;
    state.launcher.write_support_files_with_endpoints(&endpoints)?;
    *state.endpoints.lock() = endpoints.clone();
    Ok(endpoints)
}

/// Prepares a local LLM server (starting and loading the model if needed) on a
/// background thread, reporting progress via `endpoint-progress` events, then
/// types the Codex launch or resume command into `pane_id`.
fn start_endpoint_in_pane(
    app: AppHandle,
    servers: Arc<ServerManager>,
    pane_id: String,
    ep: Endpoint,
    model: String,
    cmd_line: String,
) {
    let label = ep.display_for(Some(&model));
    let _ = std::thread::Builder::new()
        .name("endpoint-prepare".into())
        .spawn(move || {
            let emit = |stage: &str, elapsed_secs: u64, error: Option<String>| {
                let _ = app.emit(
                    "endpoint-progress",
                    EndpointProgress {
                        pane_id: pane_id.clone(),
                        endpoint_id: ep.id.clone(),
                        label: label.clone(),
                        model: model.clone(),
                        stage: stage.to_string(),
                        elapsed_secs,
                        error,
                    },
                );
            };
            match servers.prepare(&ep, &model, |stage, elapsed| emit(stage, elapsed, None)) {
                Ok(()) => {
                    if let Some(state) = app.try_state::<AppState>()
                        && let Err(e) = state.pty.write(&pane_id, cmd_line.as_bytes())
                    {
                        emit("error", 0, Some(e));
                        return;
                    }
                    emit("ready", 0, None);
                }
                Err(e) => emit("error", 0, Some(e)),
            }
        });
}

#[tauri::command]
fn endpoint_launch(
    app: AppHandle,
    state: State<'_, AppState>,
    pane_id: String,
    endpoint_id: String,
    model: Option<String>,
    resume_id: Option<String>,
) -> Result<(), String> {
    state.remote.check_user_write(&pane_id)?;
    let endpoints = state.endpoints.lock().clone();
    let ep = endpoints
        .iter()
        .find(|e| e.id == endpoint_id)
        .cloned()
        .ok_or_else(|| format!("Unknown endpoint: {endpoint_id}"))?;
    let chosen_model = model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&ep.default_model)
        .to_string();
    let cmd_line = match resume_id.as_deref() {
        Some(cid) => codex_resume_line(cid, Some(&ep.id), Some(&chosen_model), &endpoints)?,
        None => codex_start_line(&ep, &chosen_model)?,
    };
    start_endpoint_in_pane(
        app,
        state.servers.clone(),
        pane_id,
        ep,
        chosen_model,
        cmd_line,
    );
    Ok(())
}

#[tauri::command]
fn pane_attach(
    state: State<'_, AppState>,
    pane_id: String,
    channel: Channel<InvokeResponseBody>,
) -> AttachResult {
    let (attach_id, replayed) = state.pty.attach(
        &pane_id,
        Box::new(move |bytes| {
            let _ = channel.send(InvokeResponseBody::Raw(bytes.to_vec()));
        }),
    );
    AttachResult {
        attach_id,
        replayed,
        alive: state.pty.is_alive(&pane_id),
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AttachResult {
    attach_id: u64,
    replayed: usize,
    alive: bool,
}

#[tauri::command]
fn pane_detach(state: State<'_, AppState>, pane_id: String, attach_id: u64) {
    state.pty.detach(&pane_id, attach_id);
}

/// The user's typing, pasting and mouse input. Refused while a remote client
/// holds the pane's input lock.
#[tauri::command]
fn pane_write(app: AppHandle, state: State<'_, AppState>, pane_id: String, data: String) -> Result<(), String> {
    // Logs keystrokes, so it is only available in debug builds.
    if cfg!(debug_assertions) && std::env::var_os("TC_DEBUG_INPUT").is_some() {
        eprintln!("[tc input] {pane_id} {data:?}");
    }
    state.remote.user_input(&app, &pane_id, &data)?;
    state.pty.write(&pane_id, data.as_bytes())
}

/// What the terminal sends by itself in answer to the program's queries.
/// Never held back, or programs waiting for an answer would stall.
#[tauri::command]
fn pane_reply(state: State<'_, AppState>, pane_id: String, data: String) -> Result<(), String> {
    if !tc_core::remote::is_terminal_reply(&data) {
        return Err("not a terminal reply".into());
    }
    state.pty.write(&pane_id, data.as_bytes())
}

#[tauri::command]
fn remote_state(state: State<'_, AppState>) -> remote::RemoteView {
    state.remote.view()
}

#[tauri::command]
fn remote_set_config(
    app: AppHandle,
    state: State<'_, AppState>,
    enabled: bool,
    port: u16,
    allowed_peers: Vec<String>,
    allow_permission_answers: bool,
    client_name: String,
) {
    state
        .remote
        .set_config(&app, enabled, port, allowed_peers, allow_permission_answers, client_name);
}

/// Makes a new bearer token. It is returned once and only its hash is kept.
#[tauri::command]
fn remote_new_token(app: AppHandle, state: State<'_, AppState>) -> String {
    state.remote.new_token(&app)
}

#[tauri::command]
fn remote_set_pane_allowed(app: AppHandle, state: State<'_, AppState>, pane_id: String, allowed: bool) {
    state.remote.set_pane_allowed(&app, &pane_id, allowed);
}

#[tauri::command]
fn remote_reclaim(app: AppHandle, state: State<'_, AppState>, pane_id: String) {
    state.remote.reclaim(&app, &pane_id);
}

#[tauri::command]
fn remote_user_release(app: AppHandle, state: State<'_, AppState>, pane_id: String) {
    state.remote.user_release(&app, &pane_id);
}

#[tauri::command]
fn remote_stop_all(app: AppHandle, state: State<'_, AppState>) {
    state.remote.stop_all(&app);
}

#[tauri::command]
fn remote_screen_reply(state: State<'_, AppState>, id: u64, text: Option<String>) {
    state.remote.screen_reply(id, text);
}

#[tauri::command]
fn pane_resize(
    state: State<'_, AppState>,
    pane_id: String,
    cols: u16,
    rows: u16,
) -> Result<(), String> {
    state.pty.resize(&pane_id, cols, rows)
}

/// Saves the pane's buffered output (raw bytes, as the console host sent
/// them) and the terminal sizes it was written for, to troubleshoot display
/// problems. Returns the path of the saved output.
#[tauri::command]
fn pane_capture(state: State<'_, AppState>, pane_id: String, name: String) -> Result<String, String> {
    let capture = state
        .pty
        .capture(&pane_id)
        .ok_or_else(|| format!("unknown pane {pane_id}"))?;
    let name: String = name
        .chars()
        .map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect();
    if name.is_empty() {
        return Err("empty name".into());
    }
    let dir = state
        .history_path
        .parent()
        .map(|p| p.join("captures"))
        .ok_or("no data folder")?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let out = dir.join(format!("{name}.bin"));
    std::fs::write(&out, &capture.data).map_err(|e| e.to_string())?;
    let meta = serde_json::json!({
        "paneId": pane_id,
        "bytes": capture.data.len(),
        "start": capture.start,
        "sizes": capture.sizes,
    });
    save_json(&dir.join(format!("{name}.json")), &meta)?;
    Ok(out.to_string_lossy().to_string())
}

/// Stops the pane's processes, letting Claude Code exit cleanly first.
#[tauri::command]
async fn pane_kill(app: AppHandle, pane_id: String) {
    let _ = tauri::async_runtime::spawn_blocking(move || {
        if let Some(state) = app.try_state::<AppState>() {
            stop_panes(&state, &[pane_id]);
        }
    })
    .await;
}

/// Kills the pane and drops its scrollback and saved session.
#[tauri::command]
fn pane_forget(state: State<'_, AppState>, pane_id: String) {
    state.pty.forget(&pane_id);
    state.images.lock().clear(&pane_id);
    let mut s = state.sessions.lock();
    if s.map.remove(&pane_id).is_some() {
        s.save();
    }
}

#[tauri::command]
fn panes_alive(state: State<'_, AppState>) -> Vec<String> {
    state.pty.alive_panes()
}

#[tauri::command]
async fn git_status(path: String) -> Option<tc_core::project::GitInfo> {
    tauri::async_runtime::spawn_blocking(move || tc_core::project::git_status(&path))
        .await
        .ok()
        .flatten()
}

#[tauri::command]
async fn scan_projects(root: String) -> Vec<String> {
    tauri::async_runtime::spawn_blocking(move || tc_core::project::scan_projects(&root))
        .await
        .unwrap_or_default()
}

#[tauri::command]
async fn generate_summary(
    state: State<'_, AppState>,
    path: String,
    lang: String,
) -> Result<String, String> {
    let claude = state
        .launcher
        .claude_exe
        .clone()
        .ok_or("The claude command was not found on PATH")?;
    tauri::async_runtime::spawn_blocking(move || tc_core::project::generate_summary(&claude, &path, &lang))
        .await
        .map_err(|e| e.to_string())?
}

fn history_index(state: &AppState) -> Result<Arc<HistoryIndex>, String> {
    let mut slot = state.history.lock();
    if let Some(index) = slot.as_ref() {
        return Ok(index.clone());
    }
    if let Some(dir) = state.history_path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let index = Arc::new(HistoryIndex::open(&state.history_path, Sources::detect())?);
    *slot = Some(index.clone());
    Ok(index)
}

/// Starts bringing the search index up to date in the background. Progress
/// arrives as `history-progress` events.
#[tauri::command]
fn history_refresh(app: AppHandle, state: State<'_, AppState>) -> Result<Progress, String> {
    let index = history_index(&state)?;
    let progress = index.progress();
    std::thread::Builder::new()
        .name("history-index".into())
        .spawn(move || {
            index.refresh(&|p| {
                let _ = app.emit("history-progress", p);
            });
        })
        .map_err(|e| e.to_string())?;
    Ok(progress)
}

#[tauri::command]
async fn history_search(
    state: State<'_, AppState>,
    query: String,
    limit: usize,
) -> Result<Vec<Hit>, String> {
    let index = history_index(&state)?;
    tauri::async_runtime::spawn_blocking(move || index.search(&query, limit))
        .await
        .map_err(|e| e.to_string())?
}

/// Deletes the search index file entirely.
#[tauri::command]
fn history_delete(state: State<'_, AppState>) -> Result<(), String> {
    if let Some(index) = state.history.lock().take() {
        // Empty it first in case another handle keeps the file open.
        index.clear()?;
    }
    for suffix in ["", "-wal", "-shm"] {
        let mut p = state.history_path.clone().into_os_string();
        p.push(suffix);
        let p = PathBuf::from(p);
        if p.exists() {
            std::fs::remove_file(&p).map_err(|e| format!("{}: {e}", p.display()))?;
        }
    }
    Ok(())
}

/// Types the command that resumes a past conversation into a pane. With
/// `type_line` false it only records a Claude conversation as the pane's
/// session, so the pane's automatic start resumes it.
#[tauri::command]
fn conversation_resume(
    app: AppHandle,
    state: State<'_, AppState>,
    pane_id: String,
    agent: String,
    id: String,
    type_line: bool,
) -> Result<(), String> {
    let agent = Agent::parse(&agent).ok_or("Unknown agent")?;
    // The id goes onto a shell command line.
    if !is_safe_id(&id) {
        return Err("Invalid conversation id".into());
    }
    if agent == Agent::Claude {
        // Remember it, so the pane offers to resume it after a restart.
        let mut store = state.sessions.lock();
        store.map.entry(pane_id.clone()).or_default().session_id = Some(id.clone());
        store.save();
    }
    if !type_line {
        return Ok(());
    }
    state.remote.check_user_write(&pane_id)?;
    if agent == Agent::Codex {
        let endpoints = state.endpoints.lock().clone();
        if let Some((Some(provider), model)) = tc_core::history::codex_conversation_meta(&id)
            && let Some(ep) = endpoints.iter().find(|e| e.id == provider).cloned()
        {
            let chosen = model
                .filter(|m| tc_core::endpoints::is_safe_model_name(m))
                .unwrap_or_else(|| ep.default_model.clone());
            let cmd_line = codex_resume_line(&id, Some(&ep.id), Some(&chosen), &endpoints)?;
            start_endpoint_in_pane(
                app,
                state.servers.clone(),
                pane_id,
                ep,
                chosen,
                cmd_line,
            );
            return Ok(());
        }
    }
    state.pty.write(&pane_id, agent.resume_line(&id).as_bytes())
}

/// The images found for a pane. After a restart, the first call reads the
/// pane's saved session in the background (results arrive as an event).
#[tauri::command]
fn images_list(state: State<'_, AppState>, pane_id: String) -> Vec<ImageItem> {
    let images = state.images.lock();
    if !images.has_session(&pane_id)
        && let Some(id) = state.sessions.lock().map.get(&pane_id).and_then(|e| e.session_id.clone())
    {
        state.image_scans.request(&pane_id, &id);
    }
    images.items(&pane_id)
}

#[tauri::command]
fn images_remove(state: State<'_, AppState>, pane_id: String, id: String) -> Vec<ImageItem> {
    state.images.lock().remove(&pane_id, &id)
}

#[tauri::command]
fn images_clear(state: State<'_, AppState>, pane_id: String) {
    state.images.lock().clear(&pane_id);
}

/// Copies a listed image to the clipboard as pixels.
#[tauri::command]
async fn image_copy(app: AppHandle, id: String) -> Result<(), String> {
    use tauri_plugin_clipboard_manager::ClipboardExt;
    let path = app
        .state::<AppState>()
        .images
        .lock()
        .file(&id)
        .ok_or("Unknown image")?;
    let (rgba, w, h) = tauri::async_runtime::spawn_blocking(move || tc_core::images::decode_rgba(&path))
        .await
        .map_err(|e| e.to_string())?
        .ok_or("The image could not be read")?;
    app.clipboard()
        .write_image(&tauri::image::Image::new_owned(rgba, w, h))
        .map_err(|e| e.to_string())
}

/// Serves `tcimg://localhost/<id>/thumb|full` (http://tcimg.localhost/ in
/// the webview). Only ids handed out by the registry resolve to a file.
/// Videos are served in ranges so the player can seek without the app
/// reading the whole file.
fn serve_image(app: &AppHandle, uri_path: &str, range: Option<&str>) -> tauri::http::Response<Vec<u8>> {
    use tauri::http::{Response, StatusCode, header};
    let not_found = || {
        Response::builder()
            .status(StatusCode::NOT_FOUND)
            .body(Vec::new())
            .unwrap_or_default()
    };
    let mut parts = uri_path.trim_start_matches('/').split('/');
    let (Some(id), Some(kind)) = (parts.next(), parts.next()) else {
        return not_found();
    };
    let Some(state) = app.try_state::<AppState>() else {
        return not_found();
    };
    let Some(path) = state.images.lock().file(id) else {
        return not_found();
    };
    if kind == "full"
        && let Some(v) = tc_core::images::read_media_range(&path, range)
    {
        let end = v.start + v.data.len() as u64 - 1;
        let mut res = Response::builder()
            .header(header::CONTENT_TYPE, v.mime)
            .header(header::ACCEPT_RANGES, "bytes")
            .header("X-Content-Type-Options", "nosniff")
            .header(header::CACHE_CONTROL, "no-cache");
        if v.partial {
            res = res
                .status(StatusCode::PARTIAL_CONTENT)
                .header(header::CONTENT_RANGE, format!("bytes {}-{end}/{}", v.start, v.total));
        }
        return res.body(v.data).unwrap_or_default();
    }
    let thumb = match kind {
        "full" => false,
        "thumb" => true,
        _ => return not_found(),
    };
    let Some((body, mime)) = image_bytes(&state, id, &path, thumb) else {
        return not_found();
    };
    Response::builder()
        .header(header::CONTENT_TYPE, mime)
        .header("X-Content-Type-Options", "nosniff")
        .header(header::CACHE_CONTROL, "no-cache")
        .body(body)
        .unwrap_or_default()
}

/// A listed image, whole or as a (cached) thumbnail. None for other media.
fn image_bytes(state: &AppState, id: &str, path: &Path, thumb: bool) -> Option<(Vec<u8>, &'static str)> {
    let (data, mime, modified) = tc_core::images::read_image(path)?;
    if !thumb {
        return Some((data, mime));
    }
    let cached = state.images.lock().cached_thumb(id, modified);
    Some(cached.unwrap_or_else(|| {
        let (t, m) = tc_core::images::thumbnail(data, mime);
        state.images.lock().store_thumb(id, modified, t.clone(), m);
        (t, m)
    }))
}

#[tauri::command]
fn path_exists(path: String) -> bool {
    std::path::Path::new(&path).is_dir()
}

#[tauri::command]
fn clipboard_files() -> Vec<String> {
    tc_core::clipboard_files()
}

#[tauri::command]
fn messaging_setup_state(state: State<'_, AppState>) -> Result<MessagingSetupView, String> {
    messaging_setup_status(&state.launcher.app_exe)
}

#[tauri::command]
fn messaging_setup_apply(
    state: State<'_, AppState>,
    targets: Vec<String>,
) -> Result<MessagingSetupView, String> {
    apply_messaging_setup(&state.launcher.app_exe, &targets)
}

fn on_hook(
    app: &AppHandle,
    sessions: &Arc<Mutex<SessionStore>>,
    scans: &ImageScans,
    msg: HookMessage,
) {
    let update: StatusUpdate = interpret(&msg);
    if let Some(state) = app.try_state::<AppState>() {
        let status = update
            .status
            .and_then(|s| serde_json::to_value(s).ok())
            .and_then(|v| v.as_str().map(str::to_string));
        // The full reply (the status update keeps a short preview).
        let reply = (update.event == "Stop" && update.last_assistant_message.is_some())
            .then(|| msg.payload.get("last_assistant_message").and_then(|v| v.as_str()))
            .flatten();
        state.remote.on_hook(&update.pane_id, status.as_deref(), reply);
        if let Some(project_id) = pane_project_id(&update.pane_id) {
            state.usage.lock().touch(project_id, now_ms() as i64, false);
        }
    }
    // Subagent hooks carry no session id (see interpret).
    if let Some(id) = &update.session_id {
        match update.event.as_str() {
            "SessionStart" | "PostToolUse" => scans.request(&update.pane_id, id),
            "Stop" => scans.request_settled(&update.pane_id, id),
            _ => {}
        }
    }
    {
        let mut store = sessions.lock();
        let entry = store.map.entry(update.pane_id.clone()).or_default();
        let mut important = false;
        if let Some(id) = &update.session_id
            && entry.session_id.as_ref() != Some(id)
        {
            entry.session_id = Some(id.clone());
            important = true;
        }
        if let Some(t) = &update.session_title
            && entry.session_title.as_ref() != Some(t)
        {
            entry.session_title = Some(t.clone());
            important = true;
        }
        if let Some(m) = &update.last_assistant_message {
            entry.last_assistant_message = Some(m.clone());
            important = true;
        }
        entry.last_activity_at = Some(now_ms());
        store.save_throttled(important);
    }
    let _ = app.emit("claude-status", update);
}

static CLOSING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The "install downloaded updates when the app closes" setting (default on).
fn install_update_on_exit(app: &AppHandle) -> bool {
    let Some(state) = app.try_state::<AppState>() else {
        return false;
    };
    load_json::<Value>(&file(&state, "settings.json"))
        .and_then(|s| s.get("installUpdateOnExit").and_then(|v| v.as_bool()))
        .unwrap_or(true)
}

/// What the window's close button does: "ask" (default), "tray" or "quit".
fn close_action(app: &AppHandle) -> String {
    app.try_state::<AppState>()
        .and_then(|state| load_json::<Value>(&file(&state, "settings.json")))
        .and_then(|s| s.get("closeAction").and_then(|v| v.as_str()).map(str::to_string))
        .unwrap_or_else(|| "ask".into())
}

/// Stops the panes, applies a downloaded update if allowed, and exits.
fn quit_app(app: &AppHandle) {
    if CLOSING.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    std::thread::spawn(move || {
        shutdown_app(&app);
        // A downloaded update is applied now unless the user turned that
        // off; the app does not start again.
        if install_update_on_exit(&app) {
            updater::install_on_exit(&app);
        }
        app.exit(0);
    });
}

const TRAY_ID: &str = "main";

/// Brings the window back from the tray (or from being minimized).
fn show_main_window(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
    let _ = app.remove_tray_by_id(TRAY_ID);
}

/// Hides the window and shows an icon in the notification area; the panes
/// keep running. The labels come from the UI so they follow its language.
#[tauri::command]
fn app_hide_to_tray(
    app: AppHandle,
    tooltip: String,
    show_label: String,
    quit_label: String,
) -> Result<(), String> {
    use tauri::menu::{Menu, MenuItem};
    use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
    if app.tray_by_id(TRAY_ID).is_none() {
        let show = MenuItem::with_id(&app, "show", &show_label, true, None::<&str>).map_err(|e| e.to_string())?;
        let quit = MenuItem::with_id(&app, "quit", &quit_label, true, None::<&str>).map_err(|e| e.to_string())?;
        let menu = Menu::with_items(&app, &[&show, &quit]).map_err(|e| e.to_string())?;
        let mut tray = TrayIconBuilder::with_id(TRAY_ID)
            .tooltip(&tooltip)
            .menu(&menu)
            .show_menu_on_left_click(false)
            .on_menu_event(|app, event| match event.id().as_ref() {
                "show" => show_main_window(app),
                "quit" => quit_app(app),
                _ => {}
            })
            .on_tray_icon_event(|tray, event| {
                if let TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                } = event
                {
                    show_main_window(tray.app_handle());
                }
            });
        if let Some(icon) = app.default_window_icon() {
            tray = tray.icon(icon.clone());
        }
        tray.build(&app).map_err(|e| e.to_string())?;
    }
    if let Some(w) = app.get_webview_window("main") {
        w.hide().map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[tauri::command]
fn app_quit(app: AppHandle) {
    if let Some(state) = app.try_state::<AppState>() {
        state.remote.shutdown();
    }
    quit_app(&app);
}

/// Stops every pane cleanly and saves state. Used on exit and before an update.
pub(crate) fn shutdown_app(app: &AppHandle) {
    if let Some(state) = app.try_state::<AppState>() {
        shutdown_gracefully(&state);
    }
}

fn shutdown_gracefully(state: &AppState) {
    let panes = state.pty.alive_panes();
    stop_panes(state, &panes);
    state.sessions.lock().save();
    state.usage.lock().save_if_dirty();
    state.pty.kill_all();
    state.servers.kill_all();
}

/// Sends Ctrl+C twice (Claude Code exits on a double Ctrl+C), waits briefly,
/// then kills whatever is still running in the panes. A hard kill alone
/// makes Claude think its last start failed and fall back to the classic
/// renderer on the next resume.
fn stop_panes(state: &AppState, panes: &[String]) {
    let alive: Vec<&String> = panes.iter().filter(|p| state.pty.is_alive(p)).collect();
    if alive.is_empty() {
        return;
    }
    for p in &alive {
        let _ = state.pty.write(p, &[3]); // Ctrl+C
    }
    std::thread::sleep(std::time::Duration::from_millis(150));
    for p in &alive {
        let _ = state.pty.write(p, &[3]);
    }
    std::thread::sleep(std::time::Duration::from_millis(1200));
    for p in &alive {
        state.pty.kill(p);
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        // Must be the first plugin so a second launch exits before doing work.
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            show_main_window(app);
        }))
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(updater::PendingUpdate(std::sync::Mutex::new(None)))
        .manage(updater::DownloadedUpdate(std::sync::Mutex::new(None)))
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .register_asynchronous_uri_scheme_protocol("tcimg", |ctx, request, responder| {
            let app = ctx.app_handle().clone();
            let path = request.uri().path().to_string();
            let range = request
                .headers()
                .get(tauri::http::header::RANGE)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            // Reading and thumbnailing must stay off the main thread.
            std::thread::spawn(move || responder.respond(serve_image(&app, &path, range.as_deref())));
        })
        .setup(|app| {
            let data_dir = app.path().app_data_dir()?;
            std::fs::create_dir_all(&data_dir)?;
            let exe = std::env::current_exe()?;
            let launcher = Launcher::new(data_dir.clone(), exe);
            let loaded_endpoints: Vec<Endpoint> =
                load_json(&data_dir.join("endpoints.json")).unwrap_or_default();
            if let Err(e) = launcher.write_support_files_with_endpoints(&loaded_endpoints) {
                eprintln!("failed to write support files: {e}");
            }
            if !loaded_endpoints.is_empty()
                && let Err(e) = sync_codex_profiles(&[], &loaded_endpoints)
            {
                eprintln!("failed to sync codex profiles: {e}");
            }
            let sessions = Arc::new(Mutex::new(SessionStore::open(
                data_dir.join("sessions.json"),
            )));
            let usage = Arc::new(Mutex::new(UsageStore::open(
                data_dir.join("usage.json"),
            )));
            let handle = app.handle().clone();
            let images = Arc::new(Mutex::new(ImageRegistry::default()));
            let pane_cwds = Arc::new(Mutex::new(std::collections::HashMap::new()));
            let endpoints = Arc::new(Mutex::new(loaded_endpoints));
            let servers = Arc::new(ServerManager::default());
            let remote = remote::Remote::new(data_dir.clone(), usage.clone());
            let image_scans = ImageScans::start(handle.clone(), images.clone());
            {
                let sessions = sessions.clone();
                let handle = handle.clone();
                let scans = image_scans.clone();
                tc_core::hook::start_server(move |msg| on_hook(&handle, &sessions, &scans, msg));
            }
            let history_path = app.path().app_local_data_dir()?.join("history.db");
            app.manage(AppState {
                pty: PtyManager::new(Arc::new(EventBridge {
                    app: handle.clone(),
                    images: images.clone(),
                    scans: image_scans.clone(),
                    pane_cwds: pane_cwds.clone(),
                    endpoints: endpoints.clone(),
                    usage: usage.clone(),
                    remote: remote.clone(),
                })),
                sessions,
                usage,
                launcher,
                data_dir,
                history_path,
                history: Mutex::new(None),
                images,
                image_scans,
                pane_cwds,
                endpoints,
                servers,
                remote: remote.clone(),
            });
            remote.start_ticker(handle);
            Ok(())
        })
        .on_window_event(|window, event| match event {
            tauri::WindowEvent::CloseRequested { api, .. } => {
                if CLOSING.load(std::sync::atomic::Ordering::SeqCst) {
                    return;
                }
                api.prevent_close();
                let app = window.app_handle();
                // Asking and hiding need the UI (its language, its dialog);
                // quitting does not, so it still works if the UI is stuck.
                if close_action(app) == "quit" {
                    quit_app(app);
                } else {
                    let _ = app.emit("close-requested", ());
                }
            }
            tauri::WindowEvent::Destroyed => {
                if let Some(state) = window.app_handle().try_state::<AppState>() {
                    state.sessions.lock().save();
                    state.usage.lock().save_if_dirty();
                    state.pty.kill_all();
                    state.servers.kill_all();
                }
            }
            _ => {}
        })
        .invoke_handler(tauri::generate_handler![
            updater::updater_check,
            updater::updater_download,
            updater::updater_install,
            app_init,
            save_doc,
            usage_touch,
            usage_forget,
            pane_ensure,
            claude_launch,
            claude_resume_info,
            endpoints_save,
            endpoint_launch,
            history_refresh,
            history_search,
            history_delete,
            conversation_resume,
            pane_attach,
            pane_detach,
            pane_write,
            pane_reply,
            remote_state,
            remote_set_config,
            remote_new_token,
            remote_set_pane_allowed,
            remote_reclaim,
            remote_user_release,
            remote_stop_all,
            remote_screen_reply,
            pane_resize,
            pane_capture,
            pane_kill,
            pane_forget,
            panes_alive,
            git_status,
            scan_projects,
            generate_summary,
            path_exists,
            clipboard_files,
            messaging_setup_state,
            messaging_setup_apply,
            images_list,
            images_remove,
            images_clear,
            image_copy,
            app_hide_to_tray,
            app_quit,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
