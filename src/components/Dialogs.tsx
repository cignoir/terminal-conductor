import { open } from "@tauri-apps/plugin-dialog";
import { writeText } from "@tauri-apps/plugin-clipboard-manager";
import { useEffect, useState, type ReactNode } from "react";
import { api } from "../api";
import { PROJECT_COLORS, flushDocuments, folderName, shellDirOf, useStore } from "../store";
import type {
  CloseAction,
  Endpoint,
  EndpointModel,
  MessagingSetupView,
  Project,
  ServerConfig,
  SetupTargetStatus,
  ShellName,
} from "../types";
import { applySettingsToAll } from "../terminal/cache";
import { confirmDialog } from "../confirm";
import { UpdatePanel } from "./UpdatePanel";
import { updateNeedsAttention, useUpdater } from "../updater";
import { type RemoteConfig, listenText, remoteApi } from "../remote";
import { LANGUAGES, useT, type LanguageSetting, type MessageKey } from "../i18n";
import { Cpu, Download, RadioTower, Send, SlidersHorizontal, TextSearch } from "lucide-react";

function Modal({
  title,
  children,
  onClose,
  footer,
  className,
}: {
  title: string;
  children: ReactNode;
  onClose: () => void;
  footer: ReactNode;
  className?: string;
}) {
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);
  return (
    <div className="overlay" onMouseDown={onClose}>
      <div className={`modal ${className ?? ""}`} onMouseDown={(e) => e.stopPropagation()}>
        <h2 className="modal__title">{title}</h2>
        <div className="modal__body">{children}</div>
        <div className="modal__footer">{footer}</div>
      </div>
    </div>
  );
}

function Field({ label, hint, children }: { label: string; hint?: string; children: ReactNode }) {
  return (
    <label className="field">
      <span className="field__label">{label}</span>
      {children}
      {hint && <span className="field__hint">{hint}</span>}
    </label>
  );
}

const SHELLS: { value: ShellName | ""; label: MessageKey }[] = [
  { value: "", label: "shell.default" },
  { value: "cmd", label: "shell.cmd" },
  { value: "pwsh", label: "shell.pwsh" },
  { value: "powershell", label: "shell.powershell" },
];

export function ProjectDialog({ projectId }: { projectId?: string }) {
  const t = useT();
  const projects = useStore((s) => s.projects);
  const existing = projects.find((p) => p.id === projectId);
  const set = useStore((s) => s.set);
  const addProjects = useStore((s) => s.addProjects);
  const updateProject = useStore((s) => s.updateProject);
  const removeProject = useStore((s) => s.removeProject);
  const openProject = useStore((s) => s.openProject);
  const autoStartClaude = useStore((s) => s.settings.autoStartClaude);
  const [draft, setDraft] = useState<Partial<Project>>(
    existing ?? {
      name: "",
      path: "",
      description: "",
      tags: [],
      autoStart: false,
      continueOnFirstOpen: true,
    },
  );
  const [tags, setTags] = useState((existing?.tags ?? []).join(", "));
  const [error, setError] = useState<string | null>(null);
  const close = () => set({ dialog: null });
  const patch = (p: Partial<Project>) => setDraft((d) => ({ ...d, ...p }));

  const pickFolder = async () => {
    const dir = await open({ directory: true, defaultPath: draft.path || undefined });
    if (typeof dir === "string") {
      patch({ path: dir, name: draft.name || folderName(dir) });
    }
  };

  const pickShellDir = async () => {
    const base = (draft.path ?? "").trim();
    const current = draft.shellDir?.trim() && base ? shellDirOf({ path: base, shellDir: draft.shellDir }) : base;
    const dir = await open({ directory: true, defaultPath: current || undefined });
    if (typeof dir === "string") patch({ shellDir: dir });
  };

  const save = async () => {
    // Pasted paths often carry spaces (incl. full-width) or the quotes that
    // Explorer's "Copy as path" adds.
    const path = (draft.path ?? "").trim().replace(/^"(.*)"$/, "$1").trim();
    if (!path || !(await api.pathExists(path))) {
      setError(t("dialog.folderNotFound"));
      return;
    }
    const shellDir = (draft.shellDir ?? "").trim().replace(/^"(.*)"$/, "$1").trim() || undefined;
    if (shellDir && !(await api.pathExists(shellDirOf({ path, shellDir })))) {
      setError(t("dialog.shellDirNotFound"));
      return;
    }
    const value: Partial<Project> = {
      ...draft,
      path,
      shellDir,
      name: (draft.name || folderName(path)).trim(),
      tags: tags.split(/[,、]/).map((t) => t.trim()).filter(Boolean),
    };
    if (existing) {
      updateProject(existing.id, value);
    } else {
      const ids = addProjects([value]);
      if (!ids.length) {
        setError(t("dialog.alreadyAdded"));
        return;
      }
      openProject(ids[0]);
    }
    close();
  };

  return (
    <Modal
      title={existing ? t("dialog.editTitle") : t("dialog.addTitle")}
      onClose={close}
      footer={
        <>
          {existing && (
            <button
              className="btn btn--danger btn--small"
              onClick={async () => {
                if (await confirmDialog(t("dialog.confirmRemove", { name: existing.name }))) {
                  removeProject(existing.id);
                  close();
                }
              }}
            >
              {t("dialog.remove")}
            </button>
          )}
          <span className="spacer" />
          <button className="btn btn--ghost" onClick={close}>
            {t("dialog.cancel")}
          </button>
          <button className="btn btn--primary" onClick={() => void save()}>
            {existing ? t("dialog.save") : t("dialog.addAndOpen")}
          </button>
        </>
      }
    >
      <Field label={t("dialog.folder")}>
        <div className="field__row">
          <input
            value={draft.path ?? ""}
            onChange={(e) => patch({ path: e.target.value })}
            placeholder="C:\path\to\project"
            spellCheck={false}
          />
          <button className="btn btn--small" onClick={() => void pickFolder()}>
            {t("dialog.browse")}
          </button>
        </div>
      </Field>
      <Field label={t("dialog.name")}>
        <input value={draft.name ?? ""} onChange={(e) => patch({ name: e.target.value })} />
      </Field>
      <Field label={t("dialog.description")} hint={t("dialog.descriptionHint")}>
        <input
          value={draft.description ?? ""}
          onChange={(e) => patch({ description: e.target.value })}
          placeholder={t("dialog.descriptionPlaceholder")}
        />
      </Field>
      <Field label={t("dialog.tags")} hint={t("dialog.tagsHint")}>
        <input value={tags} onChange={(e) => setTags(e.target.value)} placeholder={t("dialog.tagsPlaceholder")} />
        {(() => {
          const all = [...new Set(projects.flatMap((p) => p.tags))].sort((a, b) =>
            a.localeCompare(b, "ja"),
          );
          if (all.length === 0) return null;
          const cur = tags
            .split(/[,、]/)
            .map((x) => x.trim())
            .filter(Boolean);
          const toggle = (tag: string) => {
            const next = cur.includes(tag) ? cur.filter((x) => x !== tag) : [...cur, tag];
            setTags(next.join(", "));
          };
          return (
            <div className="tag-picks">
              {all.map((tag) => (
                <button
                  key={tag}
                  type="button"
                  className={`tag-chip ${cur.includes(tag) ? "tag-chip--on" : ""}`}
                  onClick={() => toggle(tag)}
                >
                  {tag}
                </button>
              ))}
            </div>
          );
        })()}
      </Field>
      <Field label={t("dialog.color")}>
        <div className="swatches">
          {PROJECT_COLORS.map((c) => (
            <button
              key={c}
              className={`swatch ${draft.color === c ? "swatch--on" : ""}`}
              style={{ background: c }}
              onClick={() => patch({ color: c })}
              aria-label={c}
            />
          ))}
        </div>
      </Field>
      <Field label={t("dialog.shell")}>
        <select
          value={draft.shell ?? ""}
          onChange={(e) => patch({ shell: (e.target.value || undefined) as ShellName | undefined })}
        >
          {SHELLS.map((s) => (
            <option key={s.value} value={s.value}>
              {t(s.label)}
            </option>
          ))}
        </select>
      </Field>
      <Field label={t("dialog.shellDir")} hint={t("dialog.shellDirHint")}>
        <div className="field__row">
          <input
            value={draft.shellDir ?? ""}
            onChange={(e) => patch({ shellDir: e.target.value })}
            placeholder={t("dialog.shellDirPlaceholder")}
            spellCheck={false}
          />
          <button className="btn btn--small" onClick={() => void pickShellDir()}>
            {t("dialog.browse")}
          </button>
        </div>
      </Field>
      <label className="check">
        <input
          type="checkbox"
          checked={!!draft.autoStart}
          onChange={(e) => patch({ autoStart: e.target.checked })}
        />
        {t("dialog.autoStart")}
      </label>
      {!existing && autoStartClaude && (
        <div className="check-block">
          <label className="check">
            <input
              type="checkbox"
              checked={!!draft.continueOnFirstOpen}
              onChange={(e) => patch({ continueOnFirstOpen: e.target.checked })}
            />
            {t("dialog.continue")}
          </label>
          <span className="field__hint">
            {t("dialog.continueHint")}
          </span>
        </div>
      )}
      {error && <p className="error">{error}</p>}
    </Modal>
  );
}

export function ImportDialog() {
  const t = useT();
  const set = useStore((s) => s.set);
  const projects = useStore((s) => s.projects);
  const addProjects = useStore((s) => s.addProjects);
  const [root, setRoot] = useState("");
  const [found, setFound] = useState<string[] | null>(null);
  const [picked, setPicked] = useState<Set<string>>(new Set());
  const [busy, setBusy] = useState(false);
  const known = new Set(projects.map((p) => p.path.toLowerCase()));
  const close = () => set({ dialog: null });

  const scan = async (dir: string) => {
    setRoot(dir);
    setBusy(true);
    try {
      const list = await api.scanProjects(dir);
      setFound(list);
      setPicked(new Set(list.filter((p) => !known.has(p.toLowerCase()))));
    } finally {
      setBusy(false);
    }
  };

  return (
    <Modal
      title={t("import.title")}
      onClose={close}
      footer={
        <>
          <span className="spacer" />
          <button className="btn btn--ghost" onClick={close}>
            {t("dialog.cancel")}
          </button>
          <button
            className="btn btn--primary"
            disabled={!picked.size}
            onClick={() => {
              addProjects([...picked].map((path) => ({ path })));
              close();
            }}
          >
            {t("import.add", { count: picked.size })}
          </button>
        </>
      }
    >
      <p className="muted">
        {t("import.help")}
      </p>
      <div className="field__row">
        <input value={root} readOnly placeholder={t("import.parent")} />
        <button
          className="btn btn--small"
          disabled={busy}
          onClick={async () => {
            const dir = await open({ directory: true });
            if (typeof dir === "string") await scan(dir);
          }}
        >
          {t("dialog.browse")}
        </button>
      </div>
      {busy && <p className="muted">{t("import.searching")}</p>}
      {found && (
        <ul className="import-list">
          {found.length === 0 && <li className="muted">{t("import.none")}</li>}
          {found.map((p) => {
            const already = known.has(p.toLowerCase());
            return (
              <li key={p}>
                <label className="check">
                  <input
                    type="checkbox"
                    disabled={already}
                    checked={picked.has(p)}
                    onChange={(e) => {
                      const next = new Set(picked);
                      if (e.target.checked) next.add(p);
                      else next.delete(p);
                      setPicked(next);
                    }}
                  />
                  <span className="import-list__name">{folderName(p)}</span>
                  <span className="muted import-list__path">{already ? t("import.already") : p}</span>
                </label>
              </li>
            );
          })}
        </ul>
      )}
    </Modal>
  );
}

function HistorySettings({
  enabled,
  onChange,
}: {
  enabled: boolean;
  onChange: (v: boolean) => void;
}) {
  const t = useT();
  const [note, setNote] = useState<string | null>(null);
  return (
    <div className="check-block">
      <label className="check">
        <input type="checkbox" checked={enabled} onChange={(e) => onChange(e.target.checked)} />
        {t("settings.historySearch")}
      </label>
      <span className="field__hint">{t("settings.historySearchHint")}</span>
      <div>
        <button
          className="btn btn--small btn--danger"
          onClick={async () => {
            if (!(await confirmDialog(t("settings.historyDeleteConfirm")))) return;
            try {
              await api.historyDelete();
              setNote(t("settings.historyDeleted"));
            } catch (e) {
              setNote(String(e));
            }
          }}
        >
          {t("settings.historyDelete")}
        </button>
        {note && <span className="field__hint"> {note}</span>}
      </div>
    </div>
  );
}

/**
 * Remote control settings. Kept by the backend (remote.json) and applied
 * right away, apart from the dialog's Save.
 */
function RemoteSettings() {
  const t = useT();
  const remote = useStore((s) => s.remote);
  const [port, setPort] = useState(String(remote?.port ?? 47821));
  const [peers, setPeers] = useState(remote?.allowedPeers.join(", ") ?? "");
  const [name, setName] = useState(remote?.clientName ?? "");
  const [token, setToken] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);
  if (!remote) return null;

  const apply = (patch: Partial<RemoteConfig> = {}) =>
    void remoteApi.setConfig({
      enabled: remote.enabled,
      port: Number(port) || 47821,
      allowedPeers: peers.split(/[\s,]+/).filter(Boolean),
      allowPermissionAnswers: remote.allowPermissionAnswers,
      clientName: name,
      ...patch,
    });

  const status = listenText(remote, t);

  return (
    <fieldset className="check-block">
      <legend className="field__label">{t("remote.settingsTitle")}</legend>
      <label className="check">
        <input
          type="checkbox"
          checked={remote.enabled}
          disabled={!remote.hasToken && !remote.enabled}
          onChange={(e) => apply({ enabled: e.target.checked })}
        />
        {t("remote.enable")}
      </label>
      <span className="field__hint">{remote.hasToken ? status : t("remote.needToken")}</span>
      <span className="field__hint">{t("remote.enableHint")}</span>
      <div className="field__grid">
        <Field label={t("remote.name")} hint={t("remote.nameHint")}>
          <input value={name} placeholder={t("remote.defaultName")} onChange={(e) => setName(e.target.value)} onBlur={() => apply()} />
        </Field>
        <Field label={t("remote.port")}>
          <input type="number" min={1024} max={65535} value={port} onChange={(e) => setPort(e.target.value)} onBlur={() => apply()} />
        </Field>
      </div>
      <Field label={t("remote.peers")} hint={t("remote.peersHint")}>
        <input value={peers} placeholder="100.x.y.z" spellCheck={false} onChange={(e) => setPeers(e.target.value)} onBlur={() => apply()} />
      </Field>
      <label className="check">
        <input
          type="checkbox"
          checked={remote.allowPermissionAnswers}
          onChange={(e) => apply({ allowPermissionAnswers: e.target.checked })}
        />
        {t("remote.allowPermission")}
      </label>
      <span className="field__hint">{t("remote.allowPermissionHint")}</span>
      <div>
        <button
          className="btn btn--small"
          onClick={async () => {
            if (remote.hasToken && !(await confirmDialog(t("remote.regenerateConfirm")))) return;
            setCopied(false);
            setToken(await remoteApi.newToken());
          }}
        >
          {remote.hasToken ? t("remote.regenerate") : t("remote.generate")}
        </button>
      </div>
      {token && (
        <>
          <div className="remote__token">
            <code>{token}</code>
            <button
              className="btn btn--small"
              onClick={() => void writeText(token).then(() => setCopied(true))}
            >
              {copied ? t("remote.copied") : t("remote.copy")}
            </button>
          </div>
          <span className="field__hint">{t("remote.tokenOnce")}</span>
        </>
      )}
    </fieldset>
  );
}

function parseModelsText(text: string): EndpointModel[] {
  return text
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter(Boolean)
    .map((line) => {
      const parts = line.split(",").map((s) => s.trim());
      const model = parts[0] ?? "";
      const label = parts[1] || model;
      const alias = parts[2] ?? "";
      const rawCw = parts[3] ? Number(parts[3]) : undefined;
      const contextWindow =
        rawCw !== undefined && Number.isFinite(rawCw) && rawCw >= 1024
          ? Math.round(rawCw)
          : undefined;
      return contextWindow ? { model, label, alias, contextWindow } : { model, label, alias };
    })
    .filter((m) => m.model.length > 0);
}

function formatModelsText(models: EndpointModel[]): string {
  return models
    .map((m) => {
      const cols = [m.model, m.label];
      if (m.alias || m.contextWindow) cols.push(m.alias);
      if (m.contextWindow) cols.push(String(m.contextWindow));
      return cols.join(", ");
    })
    .join("\n");
}

function EndpointSettings() {
  const t = useT();
  const endpoints = useStore((s) => s.endpoints);
  const setEndpoints = useStore((s) => s.setEndpoints);
  const set = useStore((s) => s.set);

  const [editingIndex, setEditingIndex] = useState<number | "new" | null>(null);
  const [id, setId] = useState("");
  const [label, setLabel] = useState("");
  const [baseUrl, setBaseUrl] = useState("http://127.0.0.1:8080/v1");
  const [contextWindow, setContextWindow] = useState(65536);
  const [reasoningEffort, setReasoningEffort] = useState("");
  const [serverKind, setServerKind] = useState<"none" | "llama-router">("none");
  const [serverStart, setServerStart] = useState("");
  const [modelsText, setModelsText] = useState("");
  const [defaultModel, setDefaultModel] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const startNew = (preset?: "llama" | "ollama") => {
    setEditingIndex("new");
    setError(null);
    if (preset === "llama") {
      setId("glimmer");
      setLabel("glimmer");
      setBaseUrl("http://127.0.0.1:8080/v1");
      setContextWindow(65536);
      setReasoningEffort("low");
      setServerKind("llama-router");
      setServerStart("G:\\workspace\\glimmer\\start-router.bat");
      setModelsText(
        "glimmer-q3, Q3（速い）, glimmer-q3\n" +
          "glimmer-q4, Q4（質を優先）, glimmer-q4\n" +
          "glimmer-q3-vision, Q3（画像入力）, glimmer-q3-vision, 16384",
      );
      setDefaultModel("glimmer-q3");
    } else if (preset === "ollama") {
      setId("gemma4");
      setLabel("gemma4");
      setBaseUrl("http://127.0.0.1:11434/v1");
      setContextWindow(32768);
      setReasoningEffort("");
      setServerKind("none");
      setServerStart("");
      setModelsText("gemma4:e4b, e4b, gemma4-e4b");
      setDefaultModel("gemma4:e4b");
    } else {
      setId("");
      setLabel("");
      setBaseUrl("http://127.0.0.1:8080/v1");
      setContextWindow(65536);
      setReasoningEffort("");
      setServerKind("none");
      setServerStart("");
      setModelsText("");
      setDefaultModel("");
    }
  };

  const startEdit = (idx: number) => {
    const ep = endpoints[idx];
    if (!ep) return;
    setEditingIndex(idx);
    setId(ep.id);
    setLabel(ep.label);
    setBaseUrl(ep.baseUrl);
    setContextWindow(ep.contextWindow);
    setReasoningEffort(ep.reasoningEffort ?? "");
    setServerKind(ep.server.kind);
    setServerStart(ep.server.kind === "llama-router" ? ep.server.start : "");
    setModelsText(formatModelsText(ep.models));
    setDefaultModel(ep.defaultModel);
    setError(null);
  };

  const parsedModels = parseModelsText(modelsText);

  const persist = async (next: Endpoint[]) => {
    setBusy(true);
    setError(null);
    try {
      const saved = await api.endpointsSave(next);
      setEndpoints(saved);
      set({ notice: t("endpoints.saved") });
      setEditingIndex(null);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const saveForm = () => {
    const models = parseModelsText(modelsText);
    const chosenDefault =
      models.some((m) => m.model === defaultModel)
        ? defaultModel
        : (models[0]?.model ?? "");
    const server: ServerConfig =
      serverKind === "llama-router"
        ? { kind: "llama-router", start: serverStart.trim() }
        : { kind: "none" };
    const entry: Endpoint = {
      id: id.trim(),
      label: label.trim() || id.trim(),
      baseUrl: baseUrl.trim(),
      contextWindow: Number(contextWindow) || 32768,
      ...(reasoningEffort ? { reasoningEffort } : {}),
      models,
      defaultModel: chosenDefault,
      server,
    };
    const next =
      editingIndex === "new"
        ? [...endpoints, entry]
        : endpoints.map((e, i) => (i === editingIndex ? entry : e));
    void persist(next);
  };

  const remove = (idx: number) => {
    const next = endpoints.filter((_, i) => i !== idx);
    void persist(next);
  };

  return (
    <div className="endpoints">
      <div className="endpoints__head">
        <strong>{t("endpoints.title")}</strong>
        {editingIndex === null && (
          <div className="endpoints__btns">
            <button type="button" className="btn btn--small" onClick={() => startNew("llama")}>
              {t("endpoints.presetLlama")}
            </button>
            <button type="button" className="btn btn--small" onClick={() => startNew("ollama")}>
              {t("endpoints.presetOllama")}
            </button>
            <button type="button" className="btn btn--small btn--primary" onClick={() => startNew()}>
              {t("endpoints.add")}
            </button>
          </div>
        )}
      </div>
      <p className="field__hint" style={{ margin: "4px 0 8px" }}>
        {t("endpoints.hint")}
      </p>
      {endpoints.length === 0 && editingIndex === null && (
        <p className="muted" style={{ margin: "4px 0" }}>
          {t("endpoints.empty")}
        </p>
      )}
      {endpoints.length > 0 && (
        <ul className="endpoints__list">
          {endpoints.map((ep, i) => (
            <li key={ep.id} className="endpoints__item">
              <div className="endpoints__info">
                <strong>{ep.label}</strong> <span className="muted">({ep.id})</span>
                <div className="muted endpoints__meta">
                  {ep.baseUrl} ·{" "}
                  {ep.models
                    .map((m) =>
                      m.contextWindow && m.contextWindow !== ep.contextWindow
                        ? `${m.label || m.model} [${m.contextWindow}]`
                        : m.label || m.model,
                    )
                    .join(", ")}
                </div>
              </div>
              <div className="endpoints__btns">
                <button
                  type="button"
                  className="btn btn--small"
                  disabled={busy}
                  onClick={() => startEdit(i)}
                >
                  {t("endpoints.edit")}
                </button>
                <button
                  type="button"
                  className="btn btn--small btn--danger"
                  disabled={busy}
                  onClick={() => remove(i)}
                >
                  {t("endpoints.delete")}
                </button>
              </div>
            </li>
          ))}
        </ul>
      )}
      {editingIndex !== null && (
        <div className="endpoints__form">
          <div className="field__grid">
            <Field label={t("endpoints.id")} hint={t("endpoints.idHint")}>
              <input value={id} onChange={(e) => setId(e.target.value)} placeholder="glimmer" />
            </Field>
            <Field label={t("endpoints.label")}>
              <input value={label} onChange={(e) => setLabel(e.target.value)} placeholder="glimmer" />
            </Field>
          </div>
          <Field
            label={t("endpoints.baseUrl")}
            hint={baseUrl.includes(":11434") ? t("endpoints.ollamaHint") : undefined}
          >
            <input
              value={baseUrl}
              onChange={(e) => setBaseUrl(e.target.value)}
              placeholder="http://127.0.0.1:8080/v1"
            />
          </Field>
          <div className="field__grid">
            <Field label={t("endpoints.contextWindow")}>
              <input
                type="number"
                min={1024}
                step={1024}
                value={contextWindow}
                onChange={(e) => setContextWindow(Number(e.target.value) || 32768)}
              />
            </Field>
            <Field label={t("endpoints.reasoningEffort")}>
              <select
                value={reasoningEffort}
                onChange={(e) => setReasoningEffort(e.target.value)}
              >
                <option value="">{t("endpoints.reasoningNone")}</option>
                <option value="low">low</option>
                <option value="medium">medium</option>
                <option value="high">high</option>
              </select>
            </Field>
          </div>
          <Field label={t("endpoints.serverKind")}>
            <select
              value={serverKind}
              onChange={(e) => setServerKind(e.target.value as "none" | "llama-router")}
            >
              <option value="none">{t("endpoints.serverNone")}</option>
              <option value="llama-router">{t("endpoints.serverLlamaRouter")}</option>
            </select>
          </Field>
          {serverKind === "llama-router" && (
            <Field label={t("endpoints.serverStart")}>
              <input
                value={serverStart}
                onChange={(e) => setServerStart(e.target.value)}
                placeholder="G:\workspace\glimmer\start-router.bat"
              />
            </Field>
          )}
          <Field label={t("endpoints.models")} hint={t("endpoints.modelsHint")}>
            <textarea
              className="endpoints__textarea"
              rows={4}
              value={modelsText}
              onChange={(e) => setModelsText(e.target.value)}
              placeholder={
                "glimmer-q3, Q3（速い）, glimmer-q3\n" +
                "glimmer-q4, Q4（質を優先）, glimmer-q4\n" +
                "glimmer-q3-vision, Q3（画像入力）, glimmer-q3-vision, 16384"
              }
            />
          </Field>
          {parsedModels.length > 0 && (
            <Field label={t("endpoints.defaultModel")}>
              <select
                value={
                  parsedModels.some((m) => m.model === defaultModel)
                    ? defaultModel
                    : parsedModels[0].model
                }
                onChange={(e) => setDefaultModel(e.target.value)}
              >
                {parsedModels.map((m) => (
                  <option key={m.model} value={m.model}>
                    {m.label || m.model} ({m.model})
                  </option>
                ))}
              </select>
            </Field>
          )}
          {error && <p className="error">{error}</p>}
          <div className="endpoints__actions">
            <button
              type="button"
              className="btn btn--small btn--ghost"
              disabled={busy}
              onClick={() => setEditingIndex(null)}
            >
              {t("dialog.cancel")}
            </button>
            <button
              type="button"
              className="btn btn--small btn--primary"
              disabled={busy}
              onClick={saveForm}
            >
              {t("endpoints.save")}
            </button>
          </div>
        </div>
      )}
    </div>
  );
}

type SettingsTab = "general" | "endpoints" | "history" | "messaging" | "remote" | "updates";

function MessagingSettings({
  setup,
  onChange,
}: {
  setup: MessagingSetupView | null;
  onChange: (next: MessagingSetupView) => void;
}) {
  const t = useT();
  const set = useStore((s) => s.set);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const refresh = async () => {
    setBusy(true);
    setError(null);
    try {
      onChange(await api.messagingSetupState());
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const apply = async (targets: string[]) => {
    setBusy(true);
    setError(null);
    try {
      const next = await api.messagingSetupApply(targets);
      onChange(next);
      set({ notice: t("messaging.applied") });
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const renderRow = (item: SetupTargetStatus) => {
    const actionLabel =
      item.state === "missing"
        ? t("messaging.action.install")
        : item.state === "outdated"
          ? t("messaging.action.update")
          : t("messaging.action.reinstall");
    return (
      <li key={item.id} className="endpoints__item">
        <div className="endpoints__info">
          <div className="setup-item__title">
            <strong>{item.label}</strong>
            <span className={`setup-badge setup-badge--${item.state}`}>
              {t(`messaging.state.${item.state}`)}
            </span>
          </div>
          <div className="muted endpoints__meta" title={item.path}>
            {item.path}
          </div>
        </div>
        <div className="endpoints__btns">
          <button
            type="button"
            className={`btn btn--small ${item.state === "installed" ? "" : "btn--primary"}`}
            disabled={busy}
            onClick={() => void apply([item.id])}
          >
            {actionLabel}
          </button>
        </div>
      </li>
    );
  };

  return (
    <div className="messaging-setup">
      <div className="endpoints__head">
        <strong>{t("messaging.title")}</strong>
        <div className="endpoints__btns">
          <button type="button" className="btn btn--small" disabled={busy} onClick={() => void refresh()}>
            {t("messaging.refresh")}
          </button>
          <button
            type="button"
            className="btn btn--small btn--primary"
            disabled={busy}
            onClick={() => void apply(["all"])}
          >
            {t("messaging.setupAll")}
          </button>
        </div>
      </div>
      <p className="field__hint" style={{ margin: "4px 0 12px" }}>
        {t("messaging.hint")}
      </p>

      {setup && (
        <>
          <div className="endpoints__head" style={{ marginBottom: 6 }}>
            <span className="field__label">{t("messaging.skillsTitle")}</span>
            <button
              type="button"
              className="btn btn--small"
              disabled={busy}
              onClick={() => void apply(["skills"])}
            >
              {t("messaging.installSkills")}
            </button>
          </div>
          <ul className="endpoints__list">{setup.skills.map(renderRow)}</ul>

          <div className="endpoints__head" style={{ marginTop: 14, marginBottom: 6 }}>
            <span className="field__label">{t("messaging.mcpTitle")}</span>
            <button
              type="button"
              className="btn btn--small"
              disabled={busy}
              onClick={() => void apply(["mcp"])}
            >
              {t("messaging.installMcp")}
            </button>
          </div>
          <ul className="endpoints__list">{setup.mcp.map(renderRow)}</ul>
          <p className="field__hint" style={{ marginTop: 4 }}>
            {t("messaging.mcpHint")}
          </p>
        </>
      )}
      {error && <p className="error">{error}</p>}
    </div>
  );
}

export function SettingsDialog() {
  const t = useT();
  const settings = useStore((s) => s.settings);
  const setSettings = useStore((s) => s.setSettings);
  const claudePath = useStore((s) => s.claudePath);
  const dataDir = useStore((s) => s.dataDir);
  const set = useStore((s) => s.set);
  const updateBadge = useUpdater((s) => updateNeedsAttention(s.phase));
  const [tab, setTab] = useState<SettingsTab>("general");
  const [messagingSetup, setMessagingSetup] = useState<MessagingSetupView | null>(null);
  const close = () => set({ dialog: null });

  const patch = (p: Partial<typeof settings>) => {
    const next = { ...settings, ...p };
    setSettings(p);
    if ("fontFamily" in p || "fontSize" in p || "scrollback" in p) {
      applySettingsToAll(next);
    }
  };

  const tabs: { id: SettingsTab; label: MessageKey; icon: typeof SlidersHorizontal; dot?: boolean }[] = [
    { id: "general", label: "settings.tabGeneral", icon: SlidersHorizontal },
    { id: "endpoints", label: "settings.tabEndpoints", icon: Cpu },
    { id: "history", label: "settings.tabHistory", icon: TextSearch },
    { id: "messaging", label: "settings.tabMessaging", icon: Send },
    { id: "remote", label: "settings.tabRemote", icon: RadioTower },
    { id: "updates", label: "settings.tabUpdates", icon: Download, dot: updateBadge },
  ];

  return (
    <Modal
      title={t("settings.title")}
      className="modal--settings"
      onClose={close}
      footer={
        <>
          <span className="spacer" />
          <button className="btn btn--primary" onClick={close}>
            {t("settings.close")}
          </button>
        </>
      }
    >
      <div className="settings-layout">
        <nav className="settings-nav" role="tablist" aria-label={t("settings.title")}>
          {tabs.map(({ id, label, icon: Icon, dot }) => (
            <button
              key={id}
              type="button"
              role="tab"
              aria-selected={tab === id}
              className={`settings-nav__item ${tab === id ? "settings-nav__item--on" : ""}`}
              onClick={() => {
                setTab(id);
                if (id === "updates") useUpdater.getState().refreshQuietly();
                if (id === "messaging") {
                  void api
                    .messagingSetupState()
                    .then(setMessagingSetup)
                    .catch(() => {});
                }
              }}
            >
              <Icon size={15} />
              <span>{t(label)}</span>
              {dot && <span className="settings-nav__dot" aria-hidden />}
            </button>
          ))}
        </nav>
        <div className="settings-pane" role="tabpanel">
          {tab === "general" && (
            <>
              <h3 className="settings-section">{t("settings.sectionAppearance")}</h3>
              <div className="field__grid">
                <Field label={t("settings.language")}>
                  <select
                    value={settings.language}
                    onChange={(e) => patch({ language: e.target.value as LanguageSetting })}
                  >
                    <option value="auto">{t("settings.languageAuto")}</option>
                    {LANGUAGES.map((l) => (
                      <option key={l.value} value={l.value}>
                        {l.label}
                      </option>
                    ))}
                  </select>
                </Field>
                <Field label={t("settings.fontSize")}>
                  <input
                    type="number"
                    min={8}
                    max={32}
                    value={settings.fontSize}
                    onChange={(e) => patch({ fontSize: Number(e.target.value) || 14 })}
                  />
                </Field>
              </div>
              <div className="field__grid">
                <Field label={t("settings.font")} hint={t("settings.fontHint")}>
                  <input
                    value={settings.fontFamily}
                    onChange={(e) => patch({ fontFamily: e.target.value })}
                    spellCheck={false}
                  />
                </Field>
                <Field label={t("settings.scrollback")}>
                  <input
                    type="number"
                    min={1000}
                    max={100000}
                    step={1000}
                    value={settings.scrollback}
                    onChange={(e) => patch({ scrollback: Number(e.target.value) || 5000 })}
                  />
                </Field>
              </div>

              <h3 className="settings-section">{t("settings.sectionBehavior")}</h3>
              <div className="field__grid">
                <Field label={t("settings.defaultShell")}>
                  <select
                    value={settings.defaultShell}
                    onChange={(e) => patch({ defaultShell: e.target.value as ShellName })}
                  >
                    {SHELLS.filter((s) => s.value).map((s) => (
                      <option key={s.value} value={s.value}>
                        {t(s.label)}
                      </option>
                    ))}
                  </select>
                </Field>
                <Field label={t("settings.closeAction")}>
                  <select
                    value={settings.closeAction}
                    onChange={(e) => patch({ closeAction: e.target.value as CloseAction })}
                  >
                    <option value="ask">{t("settings.closeAsk")}</option>
                    <option value="tray">{t("settings.closeTray")}</option>
                    <option value="quit">{t("settings.closeQuit")}</option>
                  </select>
                </Field>
              </div>
              <label className="check">
                <input
                  type="checkbox"
                  checked={settings.notifications}
                  onChange={(e) => patch({ notifications: e.target.checked })}
                />
                {t("settings.notifications")}
              </label>
              <label className="check">
                <input
                  type="checkbox"
                  checked={settings.autoOpenImages}
                  onChange={(e) => patch({ autoOpenImages: e.target.checked })}
                />
                {t("settings.autoOpenImages")}
              </label>
              <div className="check-block">
                <label className="check">
                  <input
                    type="checkbox"
                    checked={settings.autoStartClaude}
                    onChange={(e) => patch({ autoStartClaude: e.target.checked })}
                  />
                  {t("settings.autoStartClaude")}
                </label>
                <span className="field__hint">{t("settings.autoStartClaudeHint")}</span>
              </div>

              <h3 className="settings-section">{t("settings.sectionAbout")}</h3>
              <dl className="about">
                <dt>Claude Code</dt>
                <dd>{claudePath ?? t("settings.claudeMissing")}</dd>
                <dt>{t("settings.dataDir")}</dt>
                <dd>{dataDir}</dd>
              </dl>
            </>
          )}
          {tab === "endpoints" && <EndpointSettings />}
          {tab === "history" && (
            <HistorySettings
              enabled={settings.historySearch}
              onChange={(v) => patch({ historySearch: v })}
            />
          )}
          {tab === "messaging" && (
            <MessagingSettings setup={messagingSetup} onChange={setMessagingSetup} />
          )}
          {tab === "remote" && <RemoteSettings />}
          {tab === "updates" && <UpdatePanel />}
        </div>
      </div>
    </Modal>
  );
}

/** Hides the window to the notification area; the panes keep running. */
export async function hideToTray(t: ReturnType<typeof useT>) {
  try {
    await api.hideToTray("Terminal Conductor", t("close.trayShow"), t("close.trayQuit"));
  } catch (e) {
    useStore.getState().set({ notice: String(e) });
  }
}

/** Asked when the window's close button is pressed (unless set otherwise). */
export function CloseDialog() {
  const t = useT();
  const set = useStore((s) => s.set);
  const setSettings = useStore((s) => s.setSettings);
  const [remember, setRemember] = useState(false);
  const cancel = () => set({ closePrompt: false });
  const choose = (action: "tray" | "quit") => {
    set({ closePrompt: false });
    if (remember) setSettings({ closeAction: action });
    if (action === "tray") void hideToTray(t);
    // Write notes typed in the last moment before the app goes away.
    else void flushDocuments().finally(() => void api.quit());
  };
  return (
    <Modal
      title={t("close.title")}
      onClose={cancel}
      footer={
        <>
          <button className="btn btn--danger btn--small" onClick={() => choose("quit")}>
            {t("close.quit")}
          </button>
          <span className="spacer" />
          <button className="btn btn--ghost" onClick={cancel}>
            {t("dialog.cancel")}
          </button>
          {/* The safe choice takes the focus, so Enter does not quit. */}
          <button className="btn btn--primary" autoFocus onClick={() => choose("tray")}>
            {t("close.tray")}
          </button>
        </>
      }
    >
      <p className="modal__text muted">{t("close.body")}</p>
      <label className="check">
        <input type="checkbox" checked={remember} onChange={(e) => setRemember(e.target.checked)} />
        {t("close.remember")}
      </label>
    </Modal>
  );
}
