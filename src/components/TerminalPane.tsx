import { useEffect, useRef, useState } from "react";
import { api } from "../api";
import { paneCwd, useStore } from "../store";
import { blurTerminal, getTerminal } from "../terminal/cache";
import { useT } from "../i18n";
import { Hand, MessageSquarePlus, Play, RotateCcw, Send, X } from "lucide-react";
import { clientLabel, lockOf, remoteApi } from "../remote";
import { IconButton } from "./IconButton";
import {
  type Agent,
  type LaunchMode,
  type PaneRole,
  type Project,
  type ResumeInfo,
  type ResumeOption,
  type Settings,
  paneId,
} from "../types";

const AGENT_LABEL: Record<Agent, string> = {
  claude: "Claude",
  codex: "Codex",
  agy: "Antigravity",
};

/** Ask a mounted pane to kill its process and start again. */
export function requestRestart(id: string, fresh: boolean) {
  window.dispatchEvent(new CustomEvent("tc-restart", { detail: { id, fresh } }));
}

/**
 * Whether and how to start Claude Code when a pane starts. Claude only starts
 * by itself when the user turned that on; otherwise the pane is a plain shell
 * and offers a Resume button. `fresh` is an explicit "new conversation".
 */
export function launchModeFor(
  project: Project,
  role: PaneRole,
  settings: Settings,
  fresh = false,
): LaunchMode | undefined {
  if (role !== "claude") return undefined;
  if (fresh) return "new";
  if (!settings.autoStartClaude) return undefined;
  return project.continueOnFirstOpen ? "resumeOrContinue" : "resume";
}

/** Resume offers by pane, so they survive switching projects. */
const offers = new Map<string, ResumeInfo | null>();

async function waitForExit(id: string) {
  for (let i = 0; i < 40; i++) {
    if (!(await api.alive()).includes(id)) return;
    await new Promise((r) => setTimeout(r, 100));
  }
}

type Props = {
  project: Project;
  role: PaneRole;
  focused: boolean;
  onFocus: () => void;
};

export function TerminalPane({ project, role, focused, onFocus }: Props) {
  const t = useT();
  const hostRef = useRef<HTMLDivElement>(null);
  const id = paneId(project.id, role);
  const alive = useStore((s) => s.alive[id]);
  const settings = useStore((s) => s.settings);
  const setAlive = useStore((s) => s.setAlive);
  const [error, setError] = useState<string | null>(null);
  const [offer, setOfferState] = useState<ResumeInfo | null>(() => offers.get(id) ?? null);
  const setOffer = (o: ResumeInfo | null) => {
    offers.set(id, o);
    setOfferState(o);
  };
  // Hide the Resume offer once Claude reports in (e.g. typed by hand).
  const claudeRunning = useStore((s) => s.status[id] !== undefined && s.status[id] !== "exited");
  const shell = project.shell ?? settings.defaultShell;
  const remote = useStore((s) => s.remote);
  const lock = lockOf(remote, id);
  const remoteName = clientLabel(remote, t("remote.defaultName"));
  const remoteHolding = lock?.state === "remote";
  // The user's input is held back: shown as an overlay over the pane.
  const blocked = remoteHolding;
  const handBack =
    !blocked && !!lock?.reclaimed && !!remote?.enabled && remote.allowedPanes.includes(id);
  useEffect(() => {
    if (blocked) blurTerminal(id);
  }, [blocked, id]);

  const start = async (fresh = false) => {
    const entry = getTerminal(id, useStore.getState().settings);
    setError(null);
    try {
      await entry.attach();
      const { cols, rows } = entry.size;
      const launch = launchModeFor(project, role, useStore.getState().settings, fresh);
      const cwd = await paneCwd(project, role);
      const spawned = await api.ensure({ paneId: id, cwd, shell, cols, rows, launch });
      // Continuing is a one-time migration step; don't try it again.
      if (spawned && launch === "resumeOrContinue") {
        useStore.getState().updateProject(project.id, { continueOnFirstOpen: false });
      }
      if (spawned || !useStore.getState().alive[id]) setAlive(id, true);
      if (spawned) await api.resize(id, entry.size.cols, entry.size.rows);
      if (spawned) {
        setOffer(
          role === "claude" && !launch
            ? await api.claudeResumeInfo(id, project.path).catch(() => null)
            : null,
        );
      }
    } catch (e) {
      setError(String(e));
    }
  };

  useEffect(() => {
    const host = hostRef.current;
    if (!host) return;
    const entry = getTerminal(id, useStore.getState().settings);
    entry.mount(host);
    void start();

    let timer = 0;
    const ro = new ResizeObserver(() => {
      window.clearTimeout(timer);
      // Debounce PTY resizes during window/splitter drags so inline TUIs
      // (such as Codex CLI) don't flood scrollback with redraws per frame.
      timer = window.setTimeout(() => entry.fitNow(), 180);
    });
    ro.observe(host);
    const onFocusIn = () => onFocus();
    entry.term.textarea?.addEventListener("focus", onFocusIn);
    return () => {
      ro.disconnect();
      window.clearTimeout(timer);
      entry.term.textarea?.removeEventListener("focus", onFocusIn);
      entry.unmount();
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [id, project.path, shell]);

  useEffect(() => {
    const onRestart = (e: Event) => {
      const d = (e as CustomEvent<{ id: string; fresh: boolean }>).detail;
      if (d.id !== id) return;
      void (async () => {
        await api.kill(id);
        await waitForExit(id);
        getTerminal(id, useStore.getState().settings).term.reset();
        await start(d.fresh);
      })();
    };
    window.addEventListener("tc-restart", onRestart);
    return () => window.removeEventListener("tc-restart", onRestart);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [id, project.path, shell]);

  useEffect(() => {
    const onDismiss = (e: Event) => {
      if ((e as CustomEvent<string>).detail === id) setOffer(null);
    };
    window.addEventListener("tc-offer-dismiss", onDismiss);
    return () => window.removeEventListener("tc-offer-dismiss", onDismiss);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [id]);

  useEffect(() => {
    if (focused) getTerminal(id, useStore.getState().settings).term.focus();
  }, [focused, id]);

  // Refit right away when the side panel opens/closes (single click, not a drag)
  // so the scrollbar snaps to the new width without waiting for the drag debounce.
  useEffect(() => {
    const frame = requestAnimationFrame(() =>
      getTerminal(id, useStore.getState().settings).fitNow(),
    );
    return () => cancelAnimationFrame(frame);
  }, [id, project.imagesOpen]);

  const startClaude = (mode: LaunchMode) => {
    setOffer(null);
    void api.claudeLaunch(id, project.path, mode).catch((e) => setError(String(e)));
    getTerminal(id, useStore.getState().settings).term.focus();
  };
  const resumeOption = (opt: ResumeOption) => {
    if (opt.agent === "claude") {
      startClaude(opt.id ? "resume" : "continue");
      return;
    }
    if (!opt.id) return;
    setOffer(null);
    void api.conversationResume(id, opt.agent, opt.id, true).catch((e) => setError(String(e)));
    getTerminal(id, useStore.getState().settings).term.focus();
  };
  const resumeOptions = offer?.options ?? [];
  const showOffer =
    !!offer && resumeOptions.length > 0 && !claudeRunning && alive !== false;

  return (
    <div
      className={`pane ${focused ? "pane--focused" : ""} ${blocked ? "pane--remote" : ""}`}
      data-pane-id={id}
    >
      {blocked && (
        <div
          className="pane__overlay"
          role="status"
          onMouseDown={(e) => e.preventDefault()}
          onWheel={(e) => e.stopPropagation()}
          onContextMenu={(e) => e.preventDefault()}
        >
          <div className="pane__overlay-card">
            <span>{t("remote.holding", { name: remoteName })}</span>
            <button className="btn btn--small btn--primary" onClick={() => void remoteApi.reclaim(id)}>
              <Hand size={14} /> {t("remote.reclaim")}
            </button>
          </div>
        </div>
      )}
      {handBack && (
        <div className="pane__bar">
          <span>{t("remote.reclaimed", { name: remoteName })}</span>
          <button className="btn btn--small" onClick={() => void remoteApi.userRelease(id)}>
            <Send size={14} /> {t("remote.userRelease")}
          </button>
        </div>
      )}
      <div className="pane__host" ref={hostRef} />
      {showOffer && (
        <div className="pane__bar pane__bar--offer">
          <span>{t("pane.previousFound")}</span>
          {resumeOptions.map((opt, i) => (
            <button
              key={opt.agent}
              type="button"
              className={`btn btn--small ${i === 0 ? "btn--primary" : ""}`}
              data-tip={t("pane.resumeAgentTip", { agent: AGENT_LABEL[opt.agent] })}
              onClick={() => resumeOption(opt)}
            >
              <Play size={13} /> {AGENT_LABEL[opt.agent]}
            </button>
          ))}
          <IconButton icon={MessageSquarePlus} label={t("pane.newClaudeTip")} onClick={() => startClaude("new")} />
          <IconButton icon={X} label={t("pane.dismiss")} onClick={() => setOffer(null)} />
        </div>
      )}
      {(alive === false || error) && (
        <div className="pane__bar">
          <span>{error ?? t("pane.exited")}</span>
          <IconButton icon={RotateCcw} variant="primary" label={t("pane.restart")} onClick={() => void start()} />
          {role === "claude" && (
            <IconButton
              icon={MessageSquarePlus}
              label={t("pane.restartFresh")}
              onClick={() => requestRestart(id, true)}
            />
          )}
        </div>
      )}
    </div>
  );
}
