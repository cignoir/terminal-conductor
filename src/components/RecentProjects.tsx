import { ChevronDown, Check, Search } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import { useT } from "../i18n";
import { projectStatus, useStore, utcDayString } from "../store";
import type { Project, ProjectUsage, RecentSortMode } from "../types";
import { relativeTime } from "../util";
import { StatusDot } from "./StatusBadge";

const DAY_MS = 24 * 60 * 60 * 1000;
const USAGE_WINDOW_MS = 30 * DAY_MS;

export type RecentProjectItem = {
  project: Project;
  isOpen: boolean;
  lastUsedAt: number;
  days: number;
  queued: number;
  frecency: number;
};

export function selectRecentProjects(
  projects: Project[],
  usage: Record<string, ProjectUsage>,
  openIds: string[],
  queuedByProject: Record<string, number> | undefined,
  sortMode: RecentSortMode,
  nowMs: number,
): RecentProjectItem[] {
  const cutoffMs = nowMs - USAGE_WINDOW_MS;
  const cutoffDay = utcDayString(cutoffMs);
  const openSet = new Set(openIds);
  const items: RecentProjectItem[] = [];

  for (const project of projects) {
    const u = usage[project.id];
    const activeDays = (u?.activeDays ?? []).filter((d) => d >= cutoffDay);
    const lastUsedAt = u?.lastUsedAt ?? 0;
    const isOpen = openSet.has(project.id);
    const queued = queuedByProject?.[project.id] ?? 0;

    if (lastUsedAt < cutoffMs && activeDays.length === 0 && !isOpen && queued === 0) {
      continue;
    }
    const days = Math.max(activeDays.length, lastUsedAt >= cutoffMs ? 1 : 0);
    const ageDays = lastUsedAt > 0 ? Math.max(0, (nowMs - lastUsedAt) / DAY_MS) : 30;
    const frecency = days + 3 / (1 + ageDays / 2);
    items.push({ project, isOpen, lastUsedAt, days, queued, frecency });
  }

  items.sort((a, b) => {
    if (sortMode === "recent") {
      return (
        b.lastUsedAt - a.lastUsedAt ||
        b.days - a.days ||
        a.project.name.localeCompare(b.project.name, "ja")
      );
    }
    return (
      b.frecency - a.frecency ||
      b.lastUsedAt - a.lastUsedAt ||
      a.project.name.localeCompare(b.project.name, "ja")
    );
  });

  return items;
}

function SortTabs({
  mode,
  onChange,
}: {
  mode: RecentSortMode;
  onChange: (mode: RecentSortMode) => void;
}) {
  const t = useT();
  return (
    <div className="recent-tabs" role="tablist">
      <button
        type="button"
        role="tab"
        aria-selected={mode === "frequent"}
        className={`recent-tabs__btn ${mode === "frequent" ? "is-on" : ""}`}
        onClick={() => onChange("frequent")}
      >
        {t("recent.sortFrequent")}
      </button>
      <button
        type="button"
        role="tab"
        aria-selected={mode === "recent"}
        className={`recent-tabs__btn ${mode === "recent" ? "is-on" : ""}`}
        onClick={() => onChange("recent")}
      >
        {t("recent.sortRecent")}
      </button>
    </div>
  );
}

function RecentRow({
  item,
  active,
  highlighted,
  onHover,
  onSelect,
}: {
  item: RecentProjectItem;
  active: boolean;
  highlighted?: boolean;
  onHover?: () => void;
  onSelect: () => void;
}) {
  const t = useT();
  const status = useStore((s) => (item.isOpen ? projectStatus(s, item.project.id) : undefined));
  const unread = useStore((s) => !!s.unread[item.project.id]);
  const statusTip = item.isOpen
    ? status
      ? t(`status.${status}`)
      : t("status.idle")
    : t("status.notStarted");

  return (
    <li
      role="option"
      aria-selected={active}
      className={`recent-item ${active ? "recent-item--active" : ""} ${highlighted ? "recent-item--hi" : ""}`}
      onMouseEnter={onHover}
      onClick={onSelect}
      title={[item.project.name, `${statusTip}`, item.project.description, item.project.path]
        .filter(Boolean)
        .join("\n")}
    >
      <span className="row__color" style={{ background: item.project.color }} />
      <span title={statusTip} className="recent-item__dot">
        <StatusDot status={status} unread={unread} />
      </span>
      <span className="recent-item__name">{item.project.name}</span>
      {active && <Check size={13} className="recent-item__check" />}
      {item.queued > 0 && (
        <span
          className="row__mail"
          title={t("sidebar.queuedMessages", { count: item.queued })}
        >
          ✉ {item.queued}
        </span>
      )}
      <span className="recent-item__meta">
        {item.days > 0 && (
          <span
            className="recent-item__days"
            title={t("recent.daysTip", { n: item.days })}
          >
            {t("recent.daysCount", { n: item.days })}
          </span>
        )}
        <span className="row__time">
          {relativeTime(item.lastUsedAt > 0 ? item.lastUsedAt : undefined, t)}
        </span>
      </span>
    </li>
  );
}

/** Header project-name label that doubles as a 30-day frequent/recent selector. */
export function ProjectNamePicker({ project }: { project: Project }) {
  const t = useT();
  const projects = useStore((s) => s.projects);
  const usage = useStore((s) => s.usage);
  const openIds = useStore((s) => s.workspace.openProjectIds);
  const queuedByProject = useStore((s) => s.remote?.queuedByProject);
  const recentSort = useStore((s) => s.recentSort);
  const setRecentSort = useStore((s) => s.setRecentSort);
  const activate = useStore((s) => s.activate);
  const set = useStore((s) => s.set);

  const [open, setOpen] = useState(false);
  const [sel, setSel] = useState(0);
  const wrapRef = useRef<HTMLDivElement>(null);

  const items = useMemo(
    () =>
      open
        ? selectRecentProjects(projects, usage, openIds, queuedByProject, recentSort, Date.now())
        : [],
    [open, projects, usage, openIds, queuedByProject, recentSort],
  );
  const clampedSel = Math.min(sel, Math.max(0, items.length - 1));

  // Sync with external DOM document pointer/keyboard events while the popover is open.
  useEffect(() => {
    if (!open) return;
    const onPointerDown = (e: MouseEvent) => {
      if (wrapRef.current && !wrapRef.current.contains(e.target as Node)) {
        setOpen(false);
      }
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        setOpen(false);
      } else if (e.key === "ArrowDown" && items.length > 0) {
        e.preventDefault();
        setSel((i) => Math.min(Math.min(i, items.length - 1) + 1, items.length - 1));
      } else if (e.key === "ArrowUp" && items.length > 0) {
        e.preventDefault();
        setSel((i) => Math.max(Math.min(i, items.length - 1) - 1, 0));
      } else if (e.key === "Enter" && items[clampedSel]) {
        e.preventDefault();
        const chosen = items[clampedSel].project.id;
        setOpen(false);
        activate(chosen);
      }
    };
    document.addEventListener("mousedown", onPointerDown);
    document.addEventListener("keydown", onKeyDown, true);
    return () => {
      document.removeEventListener("mousedown", onPointerDown);
      document.removeEventListener("keydown", onKeyDown, true);
    };
  }, [open, items, clampedSel, activate]);

  const toggle = () => {
    if (!open) setSel(0);
    setOpen((v) => !v);
  };

  return (
    <div className="phead__picker" ref={wrapRef}>
      <button
        type="button"
        className={`phead__trigger ${open ? "phead__trigger--open" : ""}`}
        onClick={toggle}
        aria-haspopup="listbox"
        aria-expanded={open}
        data-tip={!open ? t("recent.triggerTip") : undefined}
      >
        <span className="phead__dot" style={{ background: project.color }} />
        <span className="phead__name">{project.name}</span>
        <ChevronDown size={14} className="phead__caret" />
      </button>

      {open && (
        <div className="recent-pop" role="dialog">
          <div className="recent-pop__head">
            <span className="recent-pop__title">
              {t("recent.title")}
              <span className="recent-pop__count">{items.length}</span>
            </span>
            <SortTabs mode={recentSort} onChange={setRecentSort} />
          </div>
          {items.length > 0 ? (
            <ul className="recent-list" role="listbox">
              {items.map((item, idx) => (
                <RecentRow
                  key={item.project.id}
                  item={item}
                  active={item.project.id === project.id}
                  highlighted={idx === clampedSel}
                  onHover={() => setSel(idx)}
                  onSelect={() => {
                    setOpen(false);
                    activate(item.project.id);
                  }}
                />
              ))}
            </ul>
          ) : (
            <p className="recent-pop__empty">{t("recent.empty")}</p>
          )}
          <div className="recent-pop__foot">
            <button
              type="button"
              className="recent-pop__all"
              onClick={() => {
                setOpen(false);
                set({ switcherOpen: true });
              }}
            >
              <Search size={12} />
              <span>{t("recent.searchAll")}</span>
            </button>
          </div>
        </div>
      )}
    </div>
  );
}

/** Quick 30-day project list shown on the empty welcome screen when all panes are closed. */
export function EmptyRecentProjects() {
  const t = useT();
  const projects = useStore((s) => s.projects);
  const usage = useStore((s) => s.usage);
  const openIds = useStore((s) => s.workspace.openProjectIds);
  const queuedByProject = useStore((s) => s.remote?.queuedByProject);
  const recentSort = useStore((s) => s.recentSort);
  const setRecentSort = useStore((s) => s.setRecentSort);
  const activate = useStore((s) => s.activate);

  const items = useMemo(
    () =>
      selectRecentProjects(projects, usage, openIds, queuedByProject, recentSort, Date.now()).slice(
        0,
        12,
      ),
    [projects, usage, openIds, queuedByProject, recentSort],
  );

  if (items.length === 0) return null;

  return (
    <div className="empty-recent">
      <div className="recent-pop__head">
        <span className="recent-pop__title">
          {t("recent.title")}
          <span className="recent-pop__count">{items.length}</span>
        </span>
        <SortTabs mode={recentSort} onChange={setRecentSort} />
      </div>
      <ul className="recent-list" role="listbox">
        {items.map((item) => (
          <RecentRow
            key={item.project.id}
            item={item}
            active={false}
            onSelect={() => activate(item.project.id)}
          />
        ))}
      </ul>
    </div>
  );
}
