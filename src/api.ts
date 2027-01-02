import { Channel, invoke } from "@tauri-apps/api/core";
import type {
  Agent,
  Endpoint,
  GitInfo,
  HistoryHit,
  HistoryProgress,
  ImageItem,
  LaunchMode,
  MessagingSetupView,
  ProjectUsage,
  ResumeInfo,
  SessionInfo,
  ShellName,
} from "./types";

export type InitData = {
  dataDir: string;
  claudePath: string | null;
  projects: unknown;
  workspace: unknown;
  settings: unknown;
  notes: unknown;
  sessions: Record<string, SessionInfo>;
  usage: Record<string, ProjectUsage>;
  endpoints: Endpoint[];
};

export type AttachResult = { attachId: number; replayed: number; alive: boolean };

export const api = {
  init: () => invoke<InitData>("app_init"),
  saveDoc: (name: "projects" | "workspace" | "settings" | "notes", value: unknown) =>
    invoke<void>("save_doc", { name, value }),
  usageTouch: (projectId: string) =>
    invoke<void>("usage_touch", { projectId }),
  usageForget: (projectId: string) =>
    invoke<void>("usage_forget", { projectId }),
  ensure: (args: {
    paneId: string;
    cwd: string;
    shell: ShellName;
    cols: number;
    rows: number;
    /** Start Claude Code right after the shell; omit to start only the shell. */
    launch?: LaunchMode;
  }) => invoke<boolean>("pane_ensure", { args }),
  claudeLaunch: (paneId: string, cwd: string, mode: LaunchMode) =>
    invoke<void>("claude_launch", { paneId, cwd, mode }),
  claudeResumeInfo: (paneId: string, cwd: string) =>
    invoke<ResumeInfo>("claude_resume_info", { paneId, cwd }),
  endpointsSave: (endpoints: Endpoint[]) =>
    invoke<Endpoint[]>("endpoints_save", { endpoints }),
  endpointLaunch: (
    paneId: string,
    endpointId: string,
    model?: string,
    resumeId?: string,
  ) => invoke<void>("endpoint_launch", { paneId, endpointId, model, resumeId }),
  attach: (paneId: string, channel: Channel<ArrayBuffer>) =>
    invoke<AttachResult>("pane_attach", { paneId, channel }),
  detach: (paneId: string, attachId: number) =>
    invoke<void>("pane_detach", { paneId, attachId }),
  write: (paneId: string, data: string) =>
    invoke<void>("pane_write", { paneId, data }),
  resize: (paneId: string, cols: number, rows: number) =>
    invoke<void>("pane_resize", { paneId, cols, rows }),
  kill: (paneId: string) => invoke<void>("pane_kill", { paneId }),
  forget: (paneId: string) => invoke<void>("pane_forget", { paneId }),
  alive: () => invoke<string[]>("panes_alive"),
  gitStatus: (path: string) => invoke<GitInfo | null>("git_status", { path }),
  scanProjects: (root: string) => invoke<string[]>("scan_projects", { root }),
  generateSummary: (path: string, lang: string) =>
    invoke<string>("generate_summary", { path, lang }),
  historyRefresh: () => invoke<HistoryProgress>("history_refresh"),
  historySearch: (query: string, limit: number) =>
    invoke<HistoryHit[]>("history_search", { query, limit }),
  historyDelete: () => invoke<void>("history_delete"),
  conversationResume: (paneId: string, agent: Agent, id: string, typeLine = true) =>
    invoke<void>("conversation_resume", { paneId, agent, id, typeLine }),
  pathExists: (path: string) => invoke<boolean>("path_exists", { path }),
  clipboardFiles: () => invoke<string[]>("clipboard_files"),
  messagingSetupState: () => invoke<MessagingSetupView>("messaging_setup_state"),
  messagingSetupApply: (targets: string[]) =>
    invoke<MessagingSetupView>("messaging_setup_apply", { targets }),
  hideToTray: (tooltip: string, showLabel: string, quitLabel: string) =>
    invoke<void>("app_hide_to_tray", { tooltip, showLabel, quitLabel }),
  quit: () => invoke<void>("app_quit"),
  imagesList: (paneId: string) => invoke<ImageItem[]>("images_list", { paneId }),
  imagesRemove: (paneId: string, id: string) =>
    invoke<ImageItem[]>("images_remove", { paneId, id }),
  imagesClear: (paneId: string) => invoke<void>("images_clear", { paneId }),
  imageCopy: (id: string) => invoke<void>("image_copy", { id }),
};

/** Where the app's image protocol (tcimg) serves a listed image. */
export function imageUrl(item: ImageItem, kind: "thumb" | "full") {
  return `http://tcimg.localhost/${item.id}/${kind}?v=${item.modified}`;
}
