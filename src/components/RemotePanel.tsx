import { revealItemInDir } from "@tauri-apps/plugin-opener";
import { useEffect } from "react";
import { useT } from "../i18n";
import { actionText, clientLabel, listenText, lockOf, refreshRemote, remoteApi } from "../remote";
import { useStore } from "../store";
import { type PaneRole, paneId } from "../types";
import { confirmDialog } from "../confirm";
import { StatusBadge } from "./StatusBadge";

const ROLES: PaneRole[] = ["claude", "shell"];

/**
 * The remote control tab of the side panel: which panes the remote client
 * may operate, who holds each one, what the client did last, and a switch
 * that stops everything.
 */
export function RemotePanel() {
  const t = useT();
  const remote = useStore((s) => s.remote);
  const projects = useStore((s) => s.projects);
  const alive = useStore((s) => s.alive);
  const status = useStore((s) => s.status);
  const set = useStore((s) => s.set);

  useEffect(() => {
    void refreshRemote();
  }, []);

  if (!remote) return null;
  const name = clientLabel(remote, t("remote.defaultName"));

  const listen = {
    cls: remote.listening ? "remote__dot--on" : remote.enabled ? "remote__dot--warn" : "",
    text: listenText(remote, t),
  };

  const panes = projects.flatMap((p) =>
    ROLES.map((role) => ({ project: p, role, id: paneId(p.id, role) })).filter((x) => alive[x.id]),
  );
  const projectName = (pid: string) =>
    projects.find((p) => pid.startsWith(`${p.id}:`))?.name ?? pid;
  const last = remote.lastAction;

  return (
    <div className="remote">
      <div className="remote__status">
        <span className={`remote__dot ${listen.cls}`} aria-hidden />
        <span>{listen.text}</span>
      </div>
      {!remote.enabled && (
        <p className="muted" style={{ margin: 0 }}>
          {t("remote.offHint")}{" "}
          <button className="btn btn--small" onClick={() => set({ dialog: { kind: "settings" } })}>
            {t("remote.openSettings")}
          </button>
        </p>
      )}

      <section className="remote__section">
        <h3>{t("remote.panes")}</h3>
        {panes.length === 0 ? (
          <p className="muted" style={{ margin: 0 }}>
            {t("remote.noPanes")}
          </p>
        ) : (
          <ul className="remote__panes">
            {panes.map(({ project, role, id }) => {
              const allowed = remote.allowedPanes.includes(id);
              const lock = lockOf(remote, id);
              const holding = lock?.state === "remote";
              const handed = !!lock?.handed;
              return (
                <li key={id} className={`remote__pane ${holding ? "remote__pane--remote" : ""}`}>
                  <input
                    type="checkbox"
                    checked={allowed}
                    aria-label={t("remote.allowPane", { name })}
                    title={t("remote.allowPane", { name })}
                    onChange={(e) => void remoteApi.setPaneAllowed(id, e.target.checked)}
                  />
                  <span className="remote__name">
                    {project.name} · {t(role === "claude" ? "remote.top" : "remote.bottom")}
                  </span>
                  <span className={`remote__chip ${holding ? "remote__chip--remote" : ""}`}>
                    {holding
                      ? t("remote.lockRemote", { name })
                      : handed
                        ? t("remote.lockHanded", { name })
                        : lock?.state === "user"
                        ? t("remote.lockUser")
                        : t("remote.lockFree")}
                  </span>
                  <span className="remote__meta">
                    <StatusBadge status={status[id]} />{" "}
                    {(holding || handed) && (
                      <button className="btn btn--small" onClick={() => void remoteApi.reclaim(id)}>
                        {t("remote.reclaim")}
                      </button>
                    )}
                    {!holding && !handed && (lock?.reclaimed || lock?.state === "user") && allowed && (
                      <button className="btn btn--small" onClick={() => void remoteApi.handOver(id)}>
                        {t("remote.handOver", { name })}
                      </button>
                    )}
                  </span>
                </li>
              );
            })}
          </ul>
        )}
        <p className="field__hint" style={{ margin: "6px 0 0" }}>
          {t("remote.panesHint", { name })}
        </p>
      </section>

      <section className="remote__section">
        <h3>{t("remote.lastAction")}</h3>
        {last ? (
          <p className="remote__last">
            {new Date(last.at).toLocaleTimeString()} · {projectName(last.paneId)} ·{" "}
            {actionText(last.action, t)}
            {last.detail && `: ${last.detail}`}
          </p>
        ) : (
          <p className="remote__last muted">{t("remote.noAction")}</p>
        )}
      </section>

      <div className="remote__actions">
        <button className="btn btn--small" onClick={() => void revealItemInDir(remote.logPath).catch(() => {})}>
          {t("remote.openLog")}
        </button>
        <button
          className="btn btn--small btn--danger"
          disabled={!remote.enabled}
          onClick={async () => {
            if (!(await confirmDialog(t("remote.stopConfirm", { name })))) return;
            await remoteApi.stopAll();
          }}
        >
          {t("remote.stopAll")}
        </button>
      </div>
    </div>
  );
}
