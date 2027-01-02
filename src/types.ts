export type ShellName = "cmd" | "pwsh" | "powershell";
export type PaneRole = "claude" | "shell";

export type Project = {
  id: string;
  name: string;
  path: string;
  description: string;
  summary?: { text: string; generatedAt: number };
  color: string;
  tags: string[];
  /** Start the panes as soon as the app starts instead of on first view. */
  autoStart: boolean;
  /** Overrides the default shell when set. */
  shell?: ShellName;
  /**
   * Where the bottom pane's shell starts, when not the project folder.
   * Absolute, or relative to the project folder.
   */
  shellDir?: string;
  /**
   * On the first open, continue the folder's latest Claude conversation
   * (e.g. one started in another terminal) instead of starting a new one.
   * Cleared after that first attempt.
   */
  continueOnFirstOpen?: boolean;
  /** Height of the Claude pane as a fraction of the project view. */
  splitRatio: number;
  /** The side panel on the right is open. */
  imagesOpen?: boolean;
  /** The tab the side panel shows. */
  sideTab?: SideTab;
  createdAt: number;
};

export type Workspace = {
  openProjectIds: string[];
  activeProjectId?: string;
  /** Group sidebar projects by their first tag/label. */
  groupByTag?: boolean;
  /** Group names collapsed in the sidebar when `groupByTag` is on. */
  collapsedGroups?: string[];
};

export type Settings = {
  /** "auto" follows the Windows display language. */
  language: "auto" | "en" | "ja";
  fontFamily: string;
  fontSize: number;
  defaultShell: ShellName;
  notifications: boolean;
  /** Start Claude Code in the top pane automatically (off: offer a Resume button). */
  autoStartClaude: boolean;
  /** Conversation search across AI CLIs; off until the user agrees to indexing. */
  historySearch: boolean;
  /** Install a downloaded update when the app is closed normally. */
  installUpdateOnExit: boolean;
  scrollback: number;
  /** Width of the image panel in px. */
  imagePanelWidth: number;
  /** Open the image panel when Claude mentions a new image. */
  autoOpenImages: boolean;
  /** What the window's close button does. */
  closeAction: CloseAction;
};

export type CloseAction = "ask" | "tray" | "quit";

export type ClaudeStatus =
  | "idle"
  | "working"
  | "needs_permission"
  | "done"
  | "error"
  | "exited";

export type StatusUpdate = {
  paneId: string;
  event: string;
  status: ClaudeStatus | null;
  sessionId: string | null;
  sessionTitle: string | null;
  lastAssistantMessage: string | null;
  notificationType: string | null;
  message: string | null;
};

export type SessionInfo = {
  sessionId?: string;
  sessionTitle?: string;
  lastAssistantMessage?: string;
  lastActivityAt?: number;
};

export type ProjectUsage = {
  lastUsedAt: number;
  activeDays: string[];
};

export type RecentSortMode = "frequent" | "recent";

export type GitInfo = {
  branch: string | null;
  ahead: number;
  behind: number;
  changed: number;
};

/** How Claude Code is started in a pane (see LaunchMode in lib.rs). */
export type LaunchMode = "resume" | "resumeOrContinue" | "continue" | "new";

export type Agent = "claude" | "codex" | "agy";

export type EndpointModel = {
  model: string;
  label: string;
  alias: string;
  contextWindow?: number;
};

export function profileForModel(ep: Endpoint, model: string): string {
  const m = ep.models.find((x) => x.model === model);
  const cw = m?.contextWindow ?? ep.contextWindow;
  if (cw === ep.contextWindow) return ep.id;
  const slug = model.replace(/[^A-Za-z0-9_-]/g, "_");
  return `${ep.id}--${slug}`;
}

export type ServerConfig =
  | { kind: "none" }
  | { kind: "llama-router"; start: string };

export type Endpoint = {
  id: string;
  label: string;
  baseUrl: string;
  contextWindow: number;
  reasoningEffort?: string;
  models: EndpointModel[];
  defaultModel: string;
  server: ServerConfig;
};

export type EndpointProgress = {
  paneId: string;
  endpointId: string;
  label: string;
  model: string;
  stage: "starting" | "loading" | "ready" | "error";
  elapsedSecs: number;
  error?: string;
};

export type ResumeOption = {
  agent: Agent;
  id: string | null;
  updated: number;
  provider?: string;
  model?: string;
  label?: string;
};

export type ResumeInfo = {
  sessionId: string | null;
  canContinue: boolean;
  options: ResumeOption[];
};

export type HistoryHit = {
  agent: Agent;
  id: string;
  cwd: string;
  title: string;
  updated: number;
  snippet: string | null;
  provider?: string;
  model?: string;
};

export type HistoryProgress = {
  indexing: boolean;
  done: number;
  total: number;
  conversations: number;
};

/** An image or video file Claude mentioned (see tc_core::images::ImageItem). */
export type ImageItem = {
  kind: "image" | "video" | "audio" | "html";
  id: string;
  path: string;
  name: string;
  size: number;
  modified: number;
  foundAt: number;
};

export const paneId = (projectId: string, role: PaneRole) =>
  `${projectId}:${role}`;

export type SideTab = "media" | "notes" | "remote";

export type SetupState = "missing" | "outdated" | "installed";

export type SetupTargetStatus = {
  id: string;
  label: string;
  path: string;
  state: SetupState;
};

export type MessagingSetupView = {
  exePath: string;
  skills: SetupTargetStatus[];
  mcp: SetupTargetStatus[];
};
