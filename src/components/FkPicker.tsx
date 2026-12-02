import { ChevronLeft, ChevronRight, Loader2, Search } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { errorMessage, tabApi } from "../lib/api";
import { buildWhere } from "../lib/filter";
import { useI18n } from "../lib/i18n";
import { isCancelled, type useTabSession } from "../lib/session";
import type { Cell, Column, DbKind, PageResult } from "../lib/types";
import ResultGrid, { type GridHandle } from "./ResultGrid";
import { Button, Dialog, IconButton, Input } from "./ui";

/** 外键引用的表和列。 */
export interface FkTarget {
  database: string;
  schema: string;
  table: string;
  columns: string[];
}

const PAGE_SIZE = 200;

const sameCell = (a: Cell, b: Cell) => (a === null || b === null || typeof a === "string" || typeof b === "string" ? a === b : a.hex === b.hex);

/** 从参考表里选一行，返回它在参考列上的值。current 是当前的值，打开时选中对应的行。 */
export default function FkPicker({
  kind,
  session,
  target,
  current,
  onPick,
  onClose,
}: {
  kind: DbKind;
  session: ReturnType<typeof useTabSession>;
  target: FkTarget;
  current: Cell[];
  onPick: (values: Cell[]) => void;
  onClose: () => void;
}) {
  const { t } = useI18n();
  const [search, setSearch] = useState("");
  const [filter, setFilter] = useState("");
  const [page, setPage] = useState(0);
  const [data, setData] = useState<PageResult | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  /** 第一次读到的列，搜索时用。 */
  const [columns, setColumns] = useState<Column[]>([]);
  const grid = useRef<GridHandle>(null);
  const seq = useRef(0);
  /** 打开后第一次读取时选中当前值所在的行。 */
  const located = useRef(false);

  useEffect(() => {
    const n = ++seq.current;
    setLoading(true);
    session
      .call((id) =>
        tabApi.page(id, {
          database: target.database,
          schema: target.schema,
          table: target.table,
          page,
          pageSize: PAGE_SIZE,
          sort: target.columns.map((column) => ({ column, desc: false })),
          filter,
        }),
      )
      .then((r) => {
        if (n !== seq.current) return;
        setData(r);
        setError(null);
        setColumns((c) => (c.length ? c : r.columns));
      })
      .catch((e) => n === seq.current && !isCancelled(e) && setError(errorMessage(e)))
      .finally(() => n === seq.current && setLoading(false));
  }, [page, filter]);

  const refIdx = data ? target.columns.map((name) => data.columns.findIndex((c) => c.name === name)) : [];

  // 表格换了结果后会清空选区，要在它之后选中。
  useEffect(() => {
    if (!data?.rows.length) return;
    let r = 0;
    if (!located.current) {
      located.current = true;
      const hit = data.rows.findIndex((row) => refIdx.every((i, k) => i >= 0 && sameCell(row[i], current[k])));
      if (hit >= 0) r = hit;
    }
    grid.current?.select(r, Math.max(0, refIdx[0] ?? 0));
  }, [data]);

  const apply = () => {
    const text = search.trim();
    const where = text
      ? buildWhere(
          kind,
          columns.map((c) => ({ column: c.name, op: "contains", value: text, value2: "" })),
          true,
          () => false,
        )
      : "";
    setPage(0);
    setFilter(where);
  };

  const pick = (r: number) => {
    const row = data?.rows[r];
    if (row) onPick(refIdx.map((i) => (i >= 0 ? row[i] : null)));
  };

  const missing = data ? target.columns.find((_, k) => refIdx[k] < 0) : undefined;
  const from = page * PAGE_SIZE;
  const n = data?.rows.length ?? 0;

  return (
    <Dialog
      open
      onClose={onClose}
      title={t("fk.pickTitle", { table: target.table })}
      width="max-w-4xl"
      divided
      footer={
        <>
          <IconButton label={t("table.prevPage")} size="sm" disabled={page === 0 || loading} onClick={() => setPage((p) => p - 1)}>
            <ChevronLeft size={15} />
          </IconButton>
          <span className="text-xs text-muted tabular-nums">{n ? t("table.range", { from: from + 1, to: from + n }) : t("table.noRows")}</span>
          <IconButton label={t("table.nextPage")} size="sm" disabled={!data?.hasMore || loading} onClick={() => setPage((p) => p + 1)}>
            <ChevronRight size={15} />
          </IconButton>
          {loading && <Loader2 size={14} className="animate-spin text-muted" />}
          <span className="flex-1" />
          <Button onClick={onClose}>{t("common.cancel")}</Button>
          <Button variant="primary" disabled={!n || !!missing} onClick={() => pick(grid.current?.selected()?.r ?? -1)}>
            {t("fk.select")}
          </Button>
        </>
      }
    >
      <div className="mb-2 flex items-center gap-2">
        <div className="min-w-0 flex-1">
          <Input
            autoFocus
            className="h-7.5"
            value={search}
            placeholder={t("fk.search")}
            disabled={!columns.length}
            onChange={(e) => setSearch(e.target.value)}
            onKeyDown={(e) => {
              if (e.key !== "Enter") return;
              e.preventDefault();
              apply();
            }}
          />
        </div>
        <IconButton label={t("table.applyFilter")} size="sm" disabled={!columns.length} onClick={apply}>
          <Search size={14} />
        </IconButton>
      </div>
      <div className="mb-2 text-xs text-muted">
        {missing ? <span className="text-red-600 dark:text-red-400">{t("fk.noColumn", { column: missing })}</span> : t("fk.fills", { columns: target.columns.join(", ") })}
      </div>
      <div className="flex h-[55vh] flex-col overflow-hidden rounded-lg border border-line">
        {error ? (
          <div className="m-3 rounded-lg border border-red-500/30 bg-red-500/5 px-3 py-2 text-[13px] whitespace-pre-wrap text-red-600 selectable dark:text-red-400">
            {error}
          </div>
        ) : data ? (
          <ResultGrid ref={grid} columns={data.columns} rows={data.rows} rowOffset={from} onActivate={missing ? undefined : pick} />
        ) : (
          <div className="flex flex-1 items-center justify-center text-xs text-muted">
            <Loader2 size={14} className="mr-1.5 animate-spin" />
            {t("common.loading")}
          </div>
        )}
      </div>
    </Dialog>
  );
}
