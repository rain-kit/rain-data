import { FileCode2, Loader2, Search } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { dbApi } from "../lib/api";
import { cacheKey, useDb } from "../lib/db";
import { connAddress, fileName } from "../lib/format";
import { useI18n } from "../lib/i18n";
import { recentFiles, type RecentFile } from "../lib/recent";
import { useConns } from "../lib/store";
import type { ConnView, Relation } from "../lib/types";
import KindIcon from "./KindIcon";
import ObjectIcon from "./ObjectIcon";
import { cx } from "./ui";

/** 最多显示的条数。 */
const LIMIT = 100;
/** 没有输入时显示的最近文件数。 */
const RECENT = 8;

type Item =
  | { type: "file"; key: string; conn: ConnView; file: RecentFile; name: string; detail: string }
  | { type: "conn"; key: string; conn: ConnView; name: string; detail: string }
  | { type: "table"; key: string; conn: ConnView; rel: Relation; name: string; detail: string };

const RANK: Record<Item["type"], number> = { file: 0, conn: 1, table: 2 };

/** 匹配程度，越小越好：完全相同、开头相同、包含、按顺序包含每个字符；不匹配为 null。q 已转成小写。 */
function score(text: string, q: string): number | null {
  const s = text.toLowerCase();
  if (s === q) return 0;
  if (s.startsWith(q)) return 1;
  if (s.includes(q)) return 2;
  const chars = Array.from(q);
  let i = 0;
  for (const ch of s) if (ch === chars[i] && ++i === chars.length) return 3;
  return null;
}

/** 几个候选文本中最好的匹配；后面的文本（路径、所在位置）降一级。 */
function best(q: string, primary: string, ...rest: string[]): number | null {
  const a = score(primary, q);
  if (a !== null) return a;
  for (const r of rest) {
    const b = score(r, q);
    if (b !== null) return b + 4;
  }
  return null;
}

/** 快速打开：搜索连接、已打开连接中的表和视图、最近打开或保存的 SQL 文件。 */
export default function QuickOpen({
  open,
  onClose,
  onOpenConn,
  onOpenTable,
  onOpenFile,
}: {
  open: boolean;
  onClose: () => void;
  onOpenConn: (conn: ConnView) => void;
  onOpenTable: (conn: ConnView, rel: Relation) => void;
  onOpenFile: (conn: ConnView, file: RecentFile) => void;
}) {
  const { t } = useI18n();
  const { conns } = useConns();
  const db = useDb();
  const [q, setQ] = useState("");
  const [active, setActive] = useState(0);
  const [files, setFiles] = useState<RecentFile[]>([]);
  const [rels, setRels] = useState<Record<string, Relation[]>>({});
  const [loading, setLoading] = useState(0);
  const list = useRef<HTMLDivElement>(null);

  // 每次打开时重新读取已打开连接的表和视图。PostgreSQL 只读当前数据库和对象树里展开过的数据库。
  useEffect(() => {
    if (!open) return;
    setQ("");
    setActive(0);
    setFiles(recentFiles());
    setRels({});
    let alive = true;
    const next: Record<string, Relation[]> = {};
    for (const c of conns) {
      const info = db.states[c.id]?.info;
      if (db.states[c.id]?.status !== "open" || !info || c.caps.model !== "sql") continue;
      const dbs = new Set<string>();
      if (c.caps.databasePerSession) {
        if (info.database) dbs.add(info.database);
        for (const k of Object.keys(db.schemas)) if (k.startsWith(cacheKey(c.id, ""))) dbs.add(k.split("\u0000")[1]);
      }
      setLoading((n) => n + 1);
      dbApi
        .relations(c.id, [...dbs])
        .then((r) => {
          next[c.id] = r;
          if (alive) setRels({ ...next });
        })
        .catch(() => {})
        .finally(() => alive && setLoading((n) => n - 1));
    }
    return () => {
      alive = false;
      setLoading(0);
    };
  }, [open]);

  const byId = useMemo(() => new Map(conns.map((c) => [c.id, c])), [conns]);
  const qn = q.trim().toLowerCase();

  const items = useMemo((): Item[] => {
    const fileItems: Item[] = [];
    for (const f of files) {
      const conn = byId.get(f.connId);
      if (conn) fileItems.push({ type: "file", key: `f${f.path}`, conn, file: f, name: fileName(f.path), detail: `${conn.name} · ${f.path}` });
    }
    const connItems: Item[] = conns.map((c) => ({ type: "conn", key: `c${c.id}`, conn: c, name: c.name, detail: connAddress(c) }));
    if (!qn) {
      const isOpen = (c: ConnView) => (db.states[c.id]?.status === "open" ? 0 : 1);
      return [...fileItems.slice(0, RECENT), ...connItems.sort((a, b) => isOpen(a.conn) - isOpen(b.conn))];
    }

    const scored: { item: Item; s: number }[] = [];
    const add = (item: Item, s: number | null) => s !== null && scored.push({ item, s });
    for (const it of fileItems) if (it.type === "file") add(it, best(qn, it.name, it.file.path));
    for (const it of connItems) add(it, best(qn, it.name, it.detail));
    for (const [id, list] of Object.entries(rels)) {
      const conn = byId.get(id);
      if (!conn) continue;
      for (const rel of list) {
        const where = [conn.caps.databases || rel.database !== "main" ? rel.database : "", rel.schema].filter(Boolean);
        const s = best(qn, rel.name, [...where, rel.name].join("."));
        if (s === null) continue;
        const detail = [conn.name, where.join(".")].filter(Boolean).join(" · ");
        add({ type: "table", key: `t${id}\u0000${rel.database}\u0000${rel.schema}\u0000${rel.name}`, conn, rel, name: rel.name, detail }, s);
      }
    }
    scored.sort((a, b) => a.s - b.s || RANK[a.item.type] - RANK[b.item.type] || a.item.name.length - b.item.name.length || a.item.name.localeCompare(b.item.name));
    return scored.slice(0, LIMIT).map((x) => x.item);
  }, [files, conns, byId, rels, db.states, qn]);

  useEffect(() => setActive(0), [qn]);
  useEffect(() => {
    list.current?.querySelector(`[data-index="${active}"]`)?.scrollIntoView({ block: "nearest" });
  }, [active]);

  const pick = (it: Item | undefined) => {
    if (!it) return;
    onClose();
    if (it.type === "file") onOpenFile(it.conn, it.file);
    else if (it.type === "conn") onOpenConn(it.conn);
    else onOpenTable(it.conn, it.rel);
  };

  const onKey = (e: React.KeyboardEvent) => {
    const move = (d: number) => {
      e.preventDefault();
      if (items.length) setActive((a) => (a + d + items.length) % items.length);
    };
    if (e.key === "ArrowDown") move(1);
    else if (e.key === "ArrowUp") move(-1);
    else if (e.key === "Enter") {
      e.preventDefault();
      pick(items[active]);
    } else if (e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      onClose();
    }
  };

  if (!open) return null;
  const section = (i: number) => {
    if (qn) return null;
    const it = items[i];
    if (i > 0 && items[i - 1].type === it.type) return null;
    return <div className="px-3 pt-2 pb-1 text-[11px] font-medium text-muted">{t(it.type === "file" ? "quickOpen.recentFiles" : "quickOpen.connections")}</div>;
  };

  return createPortal(
    <div className="fixed inset-0 z-50 flex justify-center px-6 pt-[12vh]">
      <div className="absolute inset-0 animate-fade bg-black/20 dark:bg-black/40" onMouseDown={onClose} />
      <div role="dialog" aria-modal="true" className="relative flex h-fit max-h-[70vh] w-full max-w-xl animate-pop flex-col overflow-hidden rounded-xl border border-line bg-surface shadow-2xl">
        <div className="flex shrink-0 items-center gap-2 border-b border-line px-3">
          <Search size={15} className="shrink-0 text-muted" />
          <input
            autoFocus
            spellCheck={false}
            autoComplete="off"
            value={q}
            placeholder={t("quickOpen.placeholder")}
            onChange={(e) => setQ(e.target.value)}
            onKeyDown={onKey}
            className="h-11 min-w-0 flex-1 bg-transparent text-sm outline-none placeholder:text-muted"
          />
          {loading > 0 && <Loader2 size={14} className="shrink-0 animate-spin text-muted" />}
        </div>
        <div ref={list} className="min-h-0 flex-1 overflow-y-auto py-1">
          {items.length === 0 ? (
            <div className="px-3 py-6 text-center text-xs text-muted">{t(qn ? "quickOpen.empty" : "quickOpen.nothing")}</div>
          ) : (
            items.map((it, i) => (
              <div key={it.key}>
                {section(i)}
                <button
                  data-index={i}
                  onMouseMove={() => setActive(i)}
                  onClick={() => pick(it)}
                  className={cx("flex w-full items-center gap-2.5 px-3 py-1.5 text-left", i === active && "bg-accent/10")}
                >
                  {it.type === "file" ? (
                    <FileCode2 size={14} className="shrink-0 text-muted" />
                  ) : it.type === "conn" ? (
                    <KindIcon kind={it.conn.kind} size={14} />
                  ) : (
                    <ObjectIcon kind={it.rel.kind} />
                  )}
                  <span className="max-w-[60%] shrink-0 truncate text-[13px]">{it.name}</span>
                  <span className="min-w-0 flex-1 truncate text-right text-xs text-muted">{it.detail}</span>
                </button>
              </div>
            ))
          )}
        </div>
        <div className="shrink-0 border-t border-line px-3 py-1.5 text-[11px] text-muted">{t("quickOpen.hint")}</div>
      </div>
    </div>,
    document.body,
  );
}
