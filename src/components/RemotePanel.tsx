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

  const activeProjects = projects
    .map((p) => {
      const ids = ROLES.map((role) => paneId(p.id, role));
      const aliveIds = ids.filter((id) => alive[id]);
      return { project: p, ids, aliveIds };
    })
    .filter((x) => x.aliveIds.length > 0);
  const projectName = (pid: string) =>
    projects.find((p) => pid.startsWith(`${p.id}:`))?.name ?? pid;
  const last = remote.lastAction;

  const setProjectAllowed = async (ids: string[], allowed: boolean) => {
    for (const id of ids) {
      await remoteApi.setPaneAllowed(id, allowed);
    }
  };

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
        {activeProjects.length === 0 ? (
          <p className="muted" style={{ margin: 0 }}>
            {t("remote.noPanes")}
          </p>
        ) : (
          <ul className="remote__panes">
            {activeProjects.map(({ project, ids, aliveIds }) => {
              const allowed = ids.some((id) => remote.allowedPanes.includes(id));
              const locks = aliveIds.map((id) => ({ id, lock: lockOf(remote, id) }));
              const remoteHeld = locks.filter((x) => x.lock?.state === "remote");
              const userHeld = locks.filter(
                (x) => x.lock?.reclaimed || x.lock?.state === "user",
              );
              const holding = remoteHeld.length > 0;
              const topId = paneId(project.id, "claude");
              const badgeStatus =
                status[remoteHeld[0]?.id ?? topId] ?? status[aliveIds[0]];
              return (
                <li
                  key={project.id}
                  className={`remote__pane ${holding ? "remote__pane--remote" : ""}`}
                >
                  <input
                    type="checkbox"
                    checked={allowed}
                    aria-label={t("remote.allowPane", { name })}
                    title={t("remote.allowPane", { name })}
                    onChange={(e) => void setProjectAllowed(ids, e.target.checked)}
                  />
                  <span className="remote__name">{project.name}</span>
                  <span className={`remote__chip ${holding ? "remote__chip--remote" : ""}`}>
                    {holding
                      ? t("remote.lockRemote", { name })
                      : userHeld.length > 0
                        ? t("remote.lockUser")
                        : t("remote.lockFree")}
                  </span>
                  <span className="remote__meta">
                    <StatusBadge status={badgeStatus} />{" "}
                    {holding && (
                      <button
                        className="btn btn--small"
                        onClick={() =>
                          void Promise.all(remoteHeld.map((x) => remoteApi.reclaim(x.id)))
                        }
                      >
                        {t("remote.reclaim")}
                      </button>
                    )}
                    {!holding && userHeld.length > 0 && allowed && (
                      <button
                        className="btn btn--small"
                        onClick={() =>
                          void Promise.all(userHeld.map((x) => remoteApi.userRelease(x.id)))
                        }
                      >
                        {t("remote.userRelease")}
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
