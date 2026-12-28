import { useEffect, useRef, useState } from "react";
import { api } from "../api";
import { paneCwd, useStore } from "../store";
import { blurTerminal, getTerminal } from "../terminal/cache";
import { useT } from "../i18n";
import { ChevronDown, Hand, Loader2, MessageSquarePlus, Play, RotateCcw, Send, X } from "lucide-react";
import { clientLabel, lockOf, remoteApi } from "../remote";
import { openContextMenu } from "./ContextMenu";
import { IconButton } from "./IconButton";
import {
  type Agent,
  type Endpoint,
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
  const [offerDismissed, setOfferDismissed] = useState(false);
  const setOffer = (o: ResumeInfo | null) => {
    offers.set(id, o);
    setOfferState(o);
    if (o !== null) setOfferDismissed(false);
  };
  const endpoints = useStore((s) => s.endpoints);
  const endpointSelectedModel = useStore((s) => s.endpointSelectedModel);
  const setEndpointSelectedModel = useStore((s) => s.setEndpointSelectedModel);
  const endpointProgress = useStore((s) => s.endpointProgress[id] ?? null);
  const clearEndpointProgress = useStore((s) => s.clearEndpointProgress);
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
      if ((e as CustomEvent<string>).detail === id) {
        setOffer(null);
        setOfferDismissed(true);
      }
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
    setOfferDismissed(true);
    void api.claudeLaunch(id, project.path, mode).catch((e) => setError(String(e)));
    getTerminal(id, useStore.getState().settings).term.focus();
  };
  const launchEndpoint = (ep: Endpoint, model?: string, resumeId?: string) => {
    const chosen = model ?? endpointSelectedModel[ep.id] ?? ep.defaultModel;
    setOffer(null);
    setOfferDismissed(true);
    void api
      .endpointLaunch(id, ep.id, chosen, resumeId)
      .catch((e) => setError(String(e)));
    getTerminal(id, useStore.getState().settings).term.focus();
  };
  const resumeOption = (opt: ResumeOption) => {
    if (opt.agent === "claude") {
      startClaude(opt.id ? "resume" : "continue");
      return;
    }
    if (!opt.id) return;
    if (opt.agent === "codex" && opt.provider) {
      const ep = endpoints.find((e) => e.id === opt.provider);
      if (ep) {
        launchEndpoint(ep, opt.model ?? ep.defaultModel, opt.id);
        return;
      }
    }
    setOffer(null);
    setOfferDismissed(true);
    void api.conversationResume(id, opt.agent, opt.id, true).catch((e) => setError(String(e)));
    getTerminal(id, useStore.getState().settings).term.focus();
  };
  const openModelMenu = (e: React.MouseEvent, ep: Endpoint) => {
    e.stopPropagation();
    const cur = endpointSelectedModel[ep.id] ?? ep.defaultModel;
    openContextMenu(
      e,
      ep.models.map((m) => ({
        label: `${m.model === cur ? "✓ " : ""}${m.label || m.model}`,
        onSelect: () => setEndpointSelectedModel(ep.id, m.model),
      })),
    );
  };
  const resumeOptions = offer?.options ?? [];
  const hasEndpoints = role === "claude" && endpoints.length > 0;
  const preparing =
    endpointProgress !== null &&
    (endpointProgress.stage === "starting" || endpointProgress.stage === "loading");
  const showOffer =
    !preparing &&
    !offerDismissed &&
    (resumeOptions.length > 0 || hasEndpoints) &&
    !claudeRunning &&
    alive !== false;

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
      {preparing && endpointProgress && (
        <div className="pane__bar pane__bar--offer" role="status">
          <Loader2 size={14} className="spin" />
          <span>
            {t(
              endpointProgress.stage === "starting"
                ? "pane.endpointStarting"
                : "pane.endpointLoading",
              { label: endpointProgress.label, secs: endpointProgress.elapsedSecs },
            )}
          </span>
        </div>
      )}
      {endpointProgress?.stage === "error" && (
        <div className="pane__bar">
          <span className="error">{endpointProgress.error}</span>
          <IconButton
            icon={X}
            label={t("pane.dismiss")}
            onClick={() => clearEndpointProgress(id)}
          />
        </div>
      )}
      {showOffer && (
        <div className="pane__bar pane__bar--offer">
          {resumeOptions.length > 0 && (
            <>
              <span>{t("pane.previousFound")}</span>
              {resumeOptions.map((opt, i) => {
                const label = opt.label ?? AGENT_LABEL[opt.agent];
                return (
                  <button
                    key={`${opt.agent}:${opt.provider ?? ""}`}
                    type="button"
                    className={`btn btn--small ${i === 0 ? "btn--primary" : ""}`}
                    data-tip={t("pane.resumeAgentTip", { agent: label })}
                    onClick={() => resumeOption(opt)}
                  >
                    <Play size={13} /> {label}
                  </button>
                );
              })}
            </>
          )}
          {hasEndpoints && (
            <>
              <span>{t("pane.startLocal")}</span>
              {endpoints.map((ep) => {
                const chosenId = endpointSelectedModel[ep.id] ?? ep.defaultModel;
                const chosenModel =
                  ep.models.find((m) => m.model === chosenId) ?? ep.models[0];
                const modelLabel = chosenModel?.label || chosenId;
                return (
                  <span key={ep.id} className="ep-btn">
                    <button
                      type="button"
                      className="btn btn--small"
                      data-tip={t("pane.startEndpointTip", {
                        label: ep.label,
                        model: modelLabel,
                      })}
                      onClick={() => launchEndpoint(ep, chosenId)}
                    >
                      <Play size={13} /> {ep.label} · {modelLabel}
                    </button>
                    {ep.models.length > 1 && (
                      <button
                        type="button"
                        className="btn btn--small ep-btn__menu"
                        aria-label={t("pane.chooseModel")}
                        data-tip={t("pane.chooseModel")}
                        onClick={(e) => openModelMenu(e, ep)}
                      >
                        <ChevronDown size={13} />
                      </button>
                    )}
                  </span>
                );
              })}
            </>
          )}
          <IconButton icon={MessageSquarePlus} label={t("pane.newClaudeTip")} onClick={() => startClaude("new")} />
          <IconButton
            icon={X}
            label={t("pane.dismiss")}
            onClick={() => {
              setOffer(null);
              setOfferDismissed(true);
            }}
          />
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
