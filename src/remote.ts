// Remote control (see src-tauri/src/remote.rs): types, commands and the
// rule for which terminal output is an automatic reply.

import { invoke } from "@tauri-apps/api/core";
import type { Translate } from "./i18n";
import { useStore } from "./store";

export type LockState = "free" | "user" | "remote";

export type LockInfo = {
  paneId: string;
  state: LockState;
  expiresAt: number | null;
  /** The user took the pane back and hasn't handed it over. */
  reclaimed: boolean;
  /** Handed to the client; the user's input waits until they take over. */
  handed: boolean;
};

export type LastAction = { at: number; paneId: string; action: string; detail: string };

export type RemoteView = {
  enabled: boolean;
  port: number;
  hasToken: boolean;
  allowedPeers: string[];
  allowedPanes: string[];
  allowPermissionAnswers: boolean;
  clientName: string;
  /** Address the listener is bound to, while it runs. */
  listening: string | null;
  /** Why it isn't running although enabled (tailscale_missing, ...). */
  listenError: string | null;
  locks: LockInfo[];
  lastAction: LastAction | null;
  logPath: string;
};

export type RemoteConfig = {
  enabled: boolean;
  port: number;
  allowedPeers: string[];
  allowPermissionAnswers: boolean;
  clientName: string;
};

export const remoteApi = {
  state: () => invoke<RemoteView>("remote_state"),
  setConfig: (c: RemoteConfig) => invoke<void>("remote_set_config", c),
  newToken: () => invoke<string>("remote_new_token"),
  setPaneAllowed: (paneId: string, allowed: boolean) =>
    invoke<void>("remote_set_pane_allowed", { paneId, allowed }),
  reclaim: (paneId: string) => invoke<void>("remote_reclaim", { paneId }),
  handOver: (paneId: string) => invoke<void>("remote_hand_over", { paneId }),
  stopAll: () => invoke<void>("remote_stop_all"),
  screenReply: (id: number, text: string | null) =>
    invoke<void>("remote_screen_reply", { id, text }),
  reply: (paneId: string, data: string) => invoke<void>("pane_reply", { paneId, data }),
};

export async function refreshRemote() {
  try {
    useStore.getState().set({ remote: await remoteApi.state() });
  } catch {
    /* not ready yet */
  }
}

export function lockOf(view: RemoteView | null, paneId: string): LockInfo | undefined {
  return view?.locks.find((l) => l.paneId === paneId);
}

/**
 * True while the user's input is held back: the remote client holds the
 * pane, or the user handed it over.
 */
export function remoteHolds(paneId: string): boolean {
  const l = lockOf(useStore.getState().remote, paneId);
  return !!l?.handed || (l?.state === "remote" && (l.expiresAt ?? 0) > Date.now());
}

/** The name shown for the remote client. */
export function clientLabel(view: RemoteView | null, fallback: string): string {
  return view?.clientName.trim() || fallback;
}

/**
 * Data the terminal sends by itself in answer to the program's queries
 * (cursor position, device attributes, mode reports, OSC/DCS replies, window
 * size) or to report focus. Kept in step with
 * tc_core::remote::is_terminal_reply, which checks it again.
 */
export function isTerminalReply(s: string): boolean {
  if (!s.startsWith("\x1b")) return false;
  const rest = s.slice(1);
  if (rest.startsWith("]") || rest.startsWith("P")) {
    return rest.endsWith("\x07") || rest.endsWith("\x1b\\");
  }
  if (!rest.startsWith("[")) return false;
  const csi = rest.slice(1);
  if (csi === "I" || csi === "O") return true;
  const last = csi.slice(-1);
  const body = csi.slice(0, -1);
  switch (last) {
    case "R": {
      // F3 with modifiers is ESC [ 1 ; 2..8 R; a cursor report on row 1
      // at those columns can't be told apart and counts as a key.
      const m = /^(\d+);(\d+)$/.exec(body);
      if (!m) return false;
      const col = Number(m[2]);
      return m[1] !== "1" || col === 1 || col > 8;
    }
    case "c":
      return /^[?>=][\d;]*$/.test(body);
    case "y":
      return /^\?.*\$$/.test(body);
    case "t":
      return /^[\d;]+$/.test(body) && body.includes(";");
    case "n":
      return body === "0";
    default:
      return false;
  }
}

/**
 * "move" for mouse movement without a button or the wheel, "click" for other
 * mouse reports, null if the data isn't only mouse reports. Kept in step with
 * tc_core::remote::mouse_report.
 */
export function mouseKind(s: string): "move" | "click" | null {
  const re = /\x1b\[<(\d+);\d+;\d+[Mm]|\x1b\[M([\s\S])[\s\S]{2}/y;
  let kind: "move" | "click" | null = null;
  let i = 0;
  while (i < s.length) {
    re.lastIndex = i;
    const m = re.exec(s);
    if (!m) return null;
    const b = m[1] !== undefined ? Number(m[1]) : m[2].charCodeAt(0) - 32;
    const move = (b & 64) !== 0 || ((b & 32) !== 0 && (b & 3) === 3);
    if (kind !== "click") kind = move ? "move" : "click";
    i = re.lastIndex;
  }
  return kind;
}

const LISTEN_ERRORS = ["tailscale_missing", "tailscale_down", "bind_failed"] as const;

/** One line on whether the listener runs, and if not, why. */
export function listenText(view: RemoteView, t: Translate): string {
  if (view.listening) return t("remote.listening", { addr: view.listening });
  if (!view.enabled) return t("remote.off");
  if (!view.listenError) return t("remote.starting");
  const code = view.listenError.split(":")[0];
  const known = LISTEN_ERRORS.find((c) => c === code);
  return known ? t(`remote.error.${known}`, { detail: view.listenError }) : view.listenError;
}

const ACTIONS = [
  "acquired",
  "released",
  "input",
  "refused",
  "reclaimed",
  "handed_over",
  "revoked",
  "expired",
  "token_regenerated",
  "listener_started",
  "listener_stopped",
] as const;

export function actionText(action: string, t: Translate): string {
  const known = ACTIONS.find((a) => a === action);
  return known ? t(`remote.action.${known}`) : action;
}
