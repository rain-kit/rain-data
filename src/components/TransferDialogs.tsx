import { ArrowLeft, ArrowRight, FileUp, FolderOpen, Key, Loader2, Play, ShieldAlert, Square } from "lucide-react";
import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { dbApi, errorMessage, transferApi } from "../lib/api";
import { useDb } from "../lib/db";
import { fileName, formatBytes, formatDuration, formatNumber } from "../lib/format";
import { useI18n } from "../lib/i18n";
import { objId, objLabel, objRef } from "../lib/objects";
import { useToast } from "../lib/store";
import type {
  ColumnInfo,
  DbKind,
  DbObject,
  DumpContent,
  DumpProgress,
  ImportFormat,
  ImportMode,
  ImportPreview,
  ImportProgress,
  ImportResult,
  ObjRef,
  RunFileProgress,
  RunFileResult,
  ServerFileFormat,
  ServerImportResult,
  SourceOptions,
} from "../lib/types";
import KindIcon from "./KindIcon";
import type { ObjTarget } from "./ObjectActions";
import ObjectIcon from "./ObjectIcon";
import { Button, Confirm, cx, Dialog, Field, Input, Segmented, Select, SwitchRow } from "./ui";

export const ENCODINGS = ["utf-8", "gbk", "gb18030", "big5", "shift_jis", "utf-16le", "utf-16be"].map((v) => ({ value: v, label: v.toUpperCase() }));

/** 连接、数据库和模式拼成的位置名称，显示在标题里。 */
export function where(target: ObjTarget) {
  return [target.conn.name, target.conn.caps.databases ? target.database : "", target.schema].filter(Boolean).join(" · ");
}

export function ProductionWarning({ target }: { target: ObjTarget }) {
  const { t } = useI18n();
  if (!target.conn.production) return null;
  return (
    <div className="flex items-start gap-2 rounded-lg border border-red-500/30 bg-red-500/5 px-3 py-2 text-xs text-red-600 dark:text-red-400">
      <ShieldAlert size={14} className="mt-px shrink-0" />
      {t("obj.productionWarning", { name: target.conn.name })}
    </div>
  );
}

export function ProgressBar({ value }: { value: number | null }) {
  return (
    <div className="h-1.5 overflow-hidden rounded-full bg-subtle">
      {value === null ? (
        <div className="h-full w-1/3 animate-pulse rounded-full bg-accent/60" />
      ) : (
        <div className="h-full rounded-full bg-accent transition-[width]" style={{ width: `${Math.min(100, Math.max(0, value * 100))}%` }} />
      )}
    </div>
  );
}

/** 步骤条右侧显示的一端：连接 · 数据库 · 模式（或快照文件名），还没选时 label 为空。 */
export interface StepEnd {
  label: string;
  kind?: DbKind;
}

function EndLabel({ side, end }: { side: string; end: StepEnd }) {
  const { t } = useI18n();
  return (
    <span className="flex min-w-0 items-center gap-1.5">
      <span className="shrink-0 text-muted">{side}</span>
      {end.label && end.kind && <KindIcon kind={end.kind} size={12} className="shrink-0" />}
      <span className={cx("max-w-[16rem] truncate", end.label ? "font-mono text-ink" : "text-muted")} title={end.label || undefined}>
        {end.label || t("transfer.notPicked")}
      </span>
    </span>
  );
}

/** 向导顶部的步骤条。传入 source 和 target 时在右侧显示两端。 */
export function Steps({ steps, step, source, target }: { steps: string[]; step: number; source?: StepEnd; target?: StepEnd }) {
  const { t } = useI18n();
  return (
    <div className="mb-4 flex flex-wrap items-center justify-between gap-x-4 gap-y-2">
      <div className="flex items-center gap-2 text-xs">
        {steps.map((s, i) => (
          <div key={i} className="flex items-center gap-2">
            {i > 0 && <span className="h-px w-6 bg-line" />}
            <span
              className={cx(
                "flex size-5 items-center justify-center rounded-full text-[11px] font-medium",
                i === step ? "bg-accent text-white" : i < step ? "bg-accent/15 text-accent" : "bg-subtle text-muted",
              )}
            >
              {i + 1}
            </span>
            <span className={i === step ? "font-medium" : "text-muted"}>{s}</span>
          </div>
        ))}
      </div>
      {source && target && (
        <div className="flex max-w-full min-w-0 items-center gap-2 rounded-lg border border-line bg-subtle/35 px-2.5 py-1 text-xs">
          <EndLabel side={t("transfer.source")} end={source} />
          <ArrowRight size={12} className="shrink-0 text-muted" />
          <EndLabel side={t("transfer.target")} end={target} />
        </div>
      )}
    </div>
  );
}

export function FilePicker({ path, disabled, onPick }: { path: string; disabled?: boolean; onPick: () => void }) {
  const { t } = useI18n();
  return (
    <div className="flex items-center gap-2">
      <div
        className={cx("flex h-8.5 min-w-0 flex-1 items-center rounded-lg border border-line bg-subtle/40 px-3 font-mono text-xs", !path && "text-muted")}
        title={path || undefined}
      >
        <span className="truncate">{path || t("transfer.noFile")}</span>
      </div>
      <Button icon={<FolderOpen size={14} />} disabled={disabled} onClick={onPick}>
        {t("transfer.browse")}
      </Button>
    </div>
  );
}

/** 出错记录：位置（行号）和数据库返回的错误。 */
export function ErrorLog({ items }: { items: { at: string; sql?: string; error: string }[] }) {
  if (!items.length) return null;
  return (
    <div className="max-h-56 overflow-auto rounded-lg border border-line text-xs">
      {items.map((x, i) => (
        <div key={i} className="border-t border-line px-3 py-2 first:border-t-0">
          <div className="flex gap-2">
            <span className="shrink-0 font-medium text-muted tabular-nums">{x.at}</span>
            <span className="min-w-0 text-red-600 select-text dark:text-red-400">{x.error}</span>
          </div>
          {x.sql && <pre className="mt-1 truncate font-mono text-[11px] text-muted select-text">{x.sql}</pre>}
        </div>
      ))}
    </div>
  );
}

/** 运行 SQL 文件：逐条执行，显示进度，出错时停止或继续。 */
export function RunFileDialog({ target, onClose, onDone }: { target: ObjTarget; onClose: () => void; onDone: () => void }) {
  const { t } = useI18n();
  const toast = useToast();
  const db = useDb();
  const [path, setPath] = useState("");
  const [encoding, setEncoding] = useState("utf-8");
  const [goOn, setGoOn] = useState(false);
  const [progress, setProgress] = useState<RunFileProgress | null>(null);
  const [result, setResult] = useState<RunFileResult | null>(null);
  const [confirm, setConfirm] = useState(false);
  const task = useRef<string | null>(null);
  const running = progress !== null;

  const pick = async () => {
    try {
      const p = await transferApi.pickRunFile();
      if (p) {
        setPath(p);
        setResult(null);
      }
    } catch (e) {
      toast.error(e);
    }
  };

  const run = async () => {
    if (!(await db.open(target.conn.id))) return;
    const id = transferApi.newTask();
    task.current = id;
    setResult(null);
    setProgress({ bytes: 0, total: 0, statements: 0, errors: 0 });
    try {
      const r = await transferApi.runFile(
        id,
        { connId: target.conn.id, database: target.database, path, encoding, continueOnError: goOn },
        setProgress,
      );
      setResult(r);
      onDone();
      if (r.cancelled) toast.info(t("transfer.cancelled"));
      else if (!r.errors) toast.success(t("transfer.runDone", { n: r.statements, errors: 0, time: formatDuration(r.elapsedMs) }));
    } catch (e) {
      toast.error(e);
    } finally {
      task.current = null;
      setProgress(null);
    }
  };

  const start = () => (target.conn.production ? setConfirm(true) : run());

  return (
    <Dialog
      open
      onClose={running ? undefined : onClose}
      title={t("transfer.runFileTitle", { name: where(target) })}
      width="max-w-xl"
      divided
      footer={
        running ? (
          <Button icon={<Square size={11} className="text-red-500" />} onClick={() => task.current && transferApi.cancel(task.current)}>
            {t("query.stop")}
          </Button>
        ) : (
          <>
            <Button onClick={onClose}>{t("common.close")}</Button>
            <Button variant={target.conn.production ? "danger" : "primary"} icon={<Play size={14} />} disabled={!path} onClick={start}>
              {t("transfer.start")}
            </Button>
          </>
        )
      }
    >
      <div className="flex flex-col gap-4 pb-1">
        <Field label={t("transfer.file")}>
          <FilePicker path={path} disabled={running} onPick={pick} />
        </Field>
        <Field label={t("transfer.encoding")}>
          <Select value={encoding} options={ENCODINGS} disabled={running} onChange={setEncoding} />
        </Field>
        <SwitchRow title={t("transfer.continueOnError")} desc={t("transfer.continueOnErrorDesc")} checked={goOn} disabled={running} onChange={setGoOn} />
        <p className="text-xs text-muted">{t("transfer.runFileHint")}</p>
        <ProductionWarning target={target} />
        {progress && (
          <div className="flex flex-col gap-1.5">
            <ProgressBar value={progress.total ? progress.bytes / progress.total : null} />
            <span className="flex items-center gap-1.5 text-xs text-muted">
              <Loader2 size={12} className="animate-spin" />
              {t("transfer.runProgress", { n: formatNumber(progress.statements), errors: formatNumber(progress.errors) })}
            </span>
          </div>
        )}
        {result && (
          <div className="flex flex-col gap-2">
            <div className={cx("text-xs", result.errors ? "text-red-600 dark:text-red-400" : "text-muted")}>
              {result.cancelled
                ? t("transfer.cancelled")
                : t("transfer.runDone", { n: formatNumber(result.statements), errors: formatNumber(result.errors), time: formatDuration(result.elapsedMs) })}
            </div>
            <ErrorLog items={result.log.map((x) => ({ at: t("transfer.line", { n: x.line }), sql: x.sql, error: errorMessage(x.error) }))} />
          </div>
        )}
      </div>
      <Confirm
        open={confirm}
        title={t("conn.productionConfirmTitle")}
        message={t("transfer.productionRunFile", { name: target.conn.name })}
        danger
        onConfirm={run}
        onClose={() => setConfirm(false)}
      />
    </Dialog>
  );
}

const DUMP_KINDS = ["table", "view", "materializedView", "dictionary", "sequence", "type", "function", "procedure", "package", "synonym", "trigger", "event"] as const;

/** 转储为 SQL 文件：选择对象和内容。selected 为空时默认全选。 */
export function DumpDialog({ target, selected, onClose }: { target: ObjTarget; selected?: ObjRef[]; onClose: () => void }) {
  const { t } = useI18n();
  const toast = useToast();
  const db = useDb();
  const [objects, setObjects] = useState<DbObject[] | null>(null);
  const [checked, setChecked] = useState<Set<string>>(new Set());
  const [content, setContent] = useState<DumpContent>("both");
  const [drop, setDrop] = useState(true);
  const [progress, setProgress] = useState<DumpProgress | null>(null);
  const task = useRef<string | null>(null);
  const running = progress !== null;

  useEffect(() => {
    dbApi
      .objects(target.conn.id, target.database, target.schema)
      .then((list) => {
        const sorted = [...list].sort((a, b) => DUMP_KINDS.indexOf(a.kind) - DUMP_KINDS.indexOf(b.kind));
        setObjects(sorted);
        const want = selected?.length ? new Set(selected.map(objId)) : null;
        setChecked(new Set(sorted.map(objId).filter((id) => !want || want.has(id))));
      })
      .catch((e) => {
        toast.error(e);
        onClose();
      });
  }, []);

  const toggle = (id: string) =>
    setChecked((cur) => {
      const next = new Set(cur);
      if (!next.delete(id)) next.add(id);
      return next;
    });
  const all = !!objects?.length && checked.size === objects.length;

  const start = async () => {
    if (!objects || !(await db.open(target.conn.id))) return;
    const picked = objects.filter((o) => checked.has(objId(o)));
    const name = picked.length === 1 ? picked[0].name : target.schema || target.database || target.conn.name;
    try {
      const path = await transferApi.pickDump(name);
      if (!path) return;
      const id = transferApi.newTask();
      task.current = id;
      setProgress({ object: "", done: 0, total: 0, rows: 0 });
      const r = await transferApi.dump(
        id,
        {
          connId: target.conn.id,
          database: target.database,
          schema: target.schema,
          path,
          objects: all ? [] : picked.map(objRef),
          content,
          drop,
        },
        setProgress,
      );
      if (r.cancelled) toast.info(t("transfer.cancelled"));
      else {
        toast.success(t("transfer.dumpDone", { file: fileName(path), rows: formatNumber(r.rows), time: formatDuration(r.elapsedMs) }));
        onClose();
      }
    } catch (e) {
      toast.error(e);
    } finally {
      task.current = null;
      setProgress(null);
    }
  };

  return (
    <Dialog
      open
      onClose={running ? undefined : onClose}
      title={t("transfer.dumpTitle", { name: where(target) })}
      width="max-w-xl"
      divided
      footer={
        running ? (
          <>
            <span className="flex min-w-0 flex-1 items-center gap-1.5 text-xs text-muted">
              <Loader2 size={13} className="shrink-0 animate-spin" />
              <span className="truncate">
                {t("transfer.dumpProgress", { object: progress.object, done: progress.done, total: progress.total, rows: formatNumber(progress.rows) })}
              </span>
            </span>
            <Button icon={<Square size={11} className="text-red-500" />} onClick={() => task.current && transferApi.cancel(task.current)}>
              {t("query.stop")}
            </Button>
          </>
        ) : (
          <>
            <Button onClick={onClose}>{t("common.cancel")}</Button>
            <Button variant="primary" icon={<FileUp size={14} />} disabled={!checked.size} onClick={start}>
              {t("transfer.dumpStart")}
            </Button>
          </>
        )
      }
    >
      <div className="flex flex-col gap-4 pb-1">
        <Field label={t("transfer.content")}>
          <Segmented
            value={content}
            onChange={(v) => !running && setContent(v)}
            options={[
              { value: "both", label: t("transfer.contentBoth") },
              { value: "structure", label: t("transfer.contentStructure") },
              { value: "data", label: t("transfer.contentData") },
            ]}
          />
        </Field>
        <SwitchRow title={t("transfer.drop")} desc={t("transfer.dropDesc")} checked={drop} disabled={running || content === "data"} onChange={setDrop} />
        <Field
          label={t("transfer.objects", { n: checked.size, total: objects?.length ?? 0 })}
          extra={
            <button
              className="text-xs text-accent hover:underline disabled:opacity-50"
              disabled={running || !objects?.length}
              onClick={() => setChecked(all ? new Set() : new Set(objects!.map(objId)))}
            >
              {all ? t("transfer.selectNone") : t("transfer.selectAll")}
            </button>
          }
        >
          <div className="h-56 overflow-auto rounded-lg border border-line py-1">
            {!objects ? (
              <div className="flex items-center gap-1.5 px-3 py-2 text-xs text-muted">
                <Loader2 size={12} className="animate-spin" />
                {t("common.loading")}
              </div>
            ) : (
              objects.map((o) => {
                const id = objId(o);
                return (
                  <label key={id} className="flex h-7 cursor-pointer items-center gap-2 px-3 text-[13px] hover:bg-subtle">
                    <input type="checkbox" className="accent-[var(--color-accent)]" checked={checked.has(id)} disabled={running} onChange={() => toggle(id)} />
                    <ObjectIcon kind={o.kind} />
                    <span className="truncate">{objLabel(o)}</span>
                    {o.table && <span className="truncate text-[11px] text-muted">{o.table}</span>}
                  </label>
                );
              })
            )}
          </div>
        </Field>
        <p className="text-xs text-muted">{t("transfer.dumpHint")}</p>
      </div>
    </Dialog>
  );
}

export function formatOf(path: string): Partial<SourceOptions> {
  const ext = path.split(".").pop()?.toLowerCase() ?? "";
  if (["json", "ndjson", "jsonl"].includes(ext)) return { format: "json" };
  if (["xlsx", "xls", "xlsm", "ods"].includes(ext)) return { format: "excel", sheet: "" };
  return { format: "csv", delimiter: ext === "tsv" ? "\t" : "," };
}

const SERVER_FORMATS: { value: ServerFileFormat; label: string }[] = [
  { value: "csv", label: "CSV" },
  { value: "tsv", label: "TSV" },
  { value: "json", label: "JSON" },
  { value: "parquet", label: "Parquet" },
];

function serverFormatOf(path: string): ServerFileFormat | null {
  const ext = path.split(".").pop()?.toLowerCase() ?? "";
  if (["json", "ndjson", "jsonl"].includes(ext)) return "json";
  if (ext === "parquet" || ext === "csv" || ext === "tsv") return ext;
  return ext === "tab" ? "tsv" : null;
}

/** 把文件原样发给服务器解析并写入表（caps.serverFormats），按列名对应字段，适合很大的文件。 */
export function ServerImportDialog({ target, table, onClose, onDone }: { target: ObjTarget; table: string; onClose: () => void; onDone: () => void }) {
  const { t } = useI18n();
  const toast = useToast();
  const db = useDb();
  const { conn } = target;
  const [path, setPath] = useState("");
  const [format, setFormat] = useState<ServerFileFormat>("csv");
  const [header, setHeader] = useState(true);
  const [delimiter, setDelimiter] = useState(",");
  const [encoding, setEncoding] = useState("utf-8");
  const [skipUnknown, setSkipUnknown] = useState(false);
  const [progress, setProgress] = useState<{ bytes: number; total: number } | null>(null);
  const [result, setResult] = useState<ServerImportResult | null>(null);
  const [confirm, setConfirm] = useState(false);
  const task = useRef<string | null>(null);
  const running = progress !== null;

  const pick = async () => {
    try {
      const p = await transferApi.pickServerImport();
      if (!p) return;
      setPath(p);
      setResult(null);
      setFormat((f) => serverFormatOf(p) ?? f);
    } catch (e) {
      toast.error(e);
    }
  };

  const run = async () => {
    if (!(await db.open(conn.id))) return;
    const id = transferApi.newTask();
    task.current = id;
    setResult(null);
    setProgress({ bytes: 0, total: 0 });
    try {
      const r = await transferApi.serverImport(
        id,
        { connId: conn.id, database: target.database, table, path, format, header, delimiter: format === "csv" ? delimiter : "\t", array: false, encoding, skipUnknown },
        setProgress,
      );
      setResult(r);
      onDone();
    } catch (e) {
      toast.error(e);
      // 出错前已经写入的数据不会撤销，表里可能多了行。
      onDone();
    } finally {
      task.current = null;
      setProgress(null);
    }
  };

  return (
    <Dialog
      open
      onClose={running ? undefined : onClose}
      title={t("transfer.serverImportTitle", { name: table })}
      width="max-w-xl"
      footer={
        running ? (
          <Button icon={<Square size={11} className="text-red-500" />} onClick={() => task.current && transferApi.cancel(task.current)}>
            {t("query.stop")}
          </Button>
        ) : (
          <>
            <Button onClick={onClose}>{t(result ? "common.close" : "common.cancel")}</Button>
            <Button
              variant={conn.production ? "danger" : "primary"}
              icon={<Play size={14} />}
              disabled={!path}
              onClick={() => (conn.production ? setConfirm(true) : run())}
            >
              {t("transfer.importStart")}
            </Button>
          </>
        )
      }
    >
      <div className="flex flex-col gap-4 pb-2">
        <Field label={t("transfer.file")} hint={t("transfer.serverImportHint")}>
          <FilePicker path={path} disabled={running} onPick={pick} />
        </Field>
        <Field label={t("transfer.format")}>
          <Segmented value={format} options={SERVER_FORMATS} onChange={(f) => !running && setFormat(f)} />
        </Field>
        {format !== "parquet" && (
          <div className="grid grid-cols-2 gap-x-4 gap-y-3">
            <Field label={t("transfer.encoding")}>
              <Select value={encoding} options={ENCODINGS} disabled={running} onChange={setEncoding} />
            </Field>
            {format === "csv" && (
              <Field label={t("export.delimiter")}>
                <Select
                  value={delimiter}
                  disabled={running}
                  options={[
                    { value: ",", label: t("export.comma") },
                    { value: "\t", label: t("export.tab") },
                    { value: ";", label: t("export.semicolon") },
                    { value: "|", label: t("export.pipe") },
                  ]}
                  onChange={setDelimiter}
                />
              </Field>
            )}
          </div>
        )}
        {(format === "csv" || format === "tsv") && (
          <SwitchRow title={t("transfer.header")} desc={t("transfer.serverHeaderDesc")} checked={header} disabled={running} onChange={setHeader} />
        )}
        <SwitchRow title={t("transfer.skipUnknown")} desc={t("transfer.skipUnknownDesc")} checked={skipUnknown} disabled={running} onChange={setSkipUnknown} />
        <ProductionWarning target={target} />
        {progress && (
          <div className="flex flex-col gap-1.5">
            <ProgressBar value={progress.total ? progress.bytes / progress.total : null} />
            <span className="flex items-center gap-1.5 text-xs text-muted">
              <Loader2 size={12} className="animate-spin" />
              {t("transfer.serverImportProgress", { size: formatBytes(progress.bytes), total: formatBytes(progress.total) })}
            </span>
          </div>
        )}
        {result && (
          <div className={cx("text-xs", result.cancelled ? "text-amber-600 dark:text-amber-400" : "text-muted")}>
            {result.cancelled
              ? t("transfer.serverImportStopped")
              : t("transfer.serverImportDone", { n: formatNumber(result.rows), time: formatDuration(result.elapsedMs) })}
          </div>
        )}
      </div>
      <Confirm
        open={confirm}
        title={t("conn.productionConfirmTitle")}
        message={t("transfer.productionImport", { name: conn.name })}
        danger
        onConfirm={run}
        onClose={() => setConfirm(false)}
      />
    </Dialog>
  );
}

/** 文件名去掉扩展名，作为新建表的默认名称。 */
const stem = (path: string) => fileName(path).replace(/\.[^.]*$/, "").replace(/[^\p{L}\p{N}_]+/gu, "_");

type NewCol = { include: boolean; name: string; type: string };

/** 导入向导：数据源 → 目标表和字段映射 → 导入。table 不为空时导入到这张表。 */
export function ImportWizard({ target, table, onClose, onDone }: { target: ObjTarget; table?: string; onClose: () => void; onDone: () => void }) {
  const { t } = useI18n();
  const toast = useToast();
  const db = useDb();
  const { conn } = target;
  const [step, setStep] = useState(0);
  const [path, setPath] = useState("");
  const [source, setSource] = useState<SourceOptions>({ format: "csv", encoding: "utf-8", delimiter: ",", header: true, nullText: "\\N", sheet: "" });
  const [preview, setPreview] = useState<ImportPreview | null>(null);
  const [previewError, setPreviewError] = useState("");
  const [tables, setTables] = useState<string[]>([]);
  const [create, setCreate] = useState(false);
  const [tableName, setTableName] = useState(table ?? "");
  const [newName, setNewName] = useState("");
  const [columns, setColumns] = useState<ColumnInfo[] | null>(null);
  const [key, setKey] = useState<string[]>([]);
  /** 已有的表：目标列 → 来源列下标，-1 表示跳过。 */
  const [mapping, setMapping] = useState<Record<string, number>>({});
  /** 新建表：每个来源列一项。 */
  const [newCols, setNewCols] = useState<NewCol[]>([]);
  const [mode, setMode] = useState<ImportMode>("append");
  const [goOn, setGoOn] = useState(false);
  const [emptyAsNull, setEmptyAsNull] = useState(true);
  const [progress, setProgress] = useState<ImportProgress | null>(null);
  const [result, setResult] = useState<ImportResult | null>(null);
  const [confirm, setConfirm] = useState(false);
  const task = useRef<string | null>(null);
  const running = progress !== null;

  useEffect(() => {
    dbApi
      .objects(conn.id, target.database, target.schema)
      .then((list) => setTables(list.filter((o) => o.kind === "table").map((o) => o.name)))
      .catch(toast.error);
  }, []);

  // 选了文件或改了读取选项后重新预览。
  useEffect(() => {
    if (!path) return;
    let stale = false;
    setPreviewError("");
    transferApi
      .preview(path, source, conn.kind)
      .then((p) => {
        if (stale) return;
        setPreview(p);
        setNewCols(p.columns.map((c, i) => ({ include: true, name: c, type: p.types[i] ?? "" })));
        if (source.format === "excel" && !source.sheet && p.sheets.length) setSource((s) => ({ ...s, sheet: p.sheets[0] }));
      })
      .catch((e) => {
        if (stale) return;
        setPreview(null);
        setPreviewError(errorMessage(e));
      });
    return () => {
      stale = true;
    };
  }, [path, source]);

  // 选了已有的表后读取列，按名称自动对应来源列。
  useEffect(() => {
    if (create || !tableName) return setColumns(null);
    let stale = false;
    dbApi
      .tableMeta(conn.id, target.database, target.schema, tableName)
      .then((m) => {
        if (stale) return;
        setColumns(m.columns);
        setKey(m.key);
        const src = preview?.columns ?? [];
        const lower = src.map((c) => c.toLowerCase());
        setMapping(Object.fromEntries(m.columns.map((c) => [c.name, lower.indexOf(c.name.toLowerCase())])));
      })
      .catch((e) => !stale && toast.error(e));
    return () => {
      stale = true;
    };
  }, [create, tableName, preview?.columns.join("\u0000")]);

  const pick = async () => {
    try {
      const p = await transferApi.pickImport();
      if (!p) return;
      setPath(p);
      setSource((s) => ({ ...s, ...formatOf(p) }));
      if (!newName) setNewName(stem(p));
    } catch (e) {
      toast.error(e);
    }
  };

  const mapped = create
    ? newCols.map((c, i) => ({ ...c, source: i })).filter((c) => c.include && c.name.trim())
    : (columns ?? []).filter((c) => (mapping[c.name] ?? -1) >= 0).map((c) => ({ name: c.name, type: "", source: mapping[c.name] }));
  const needsKey = mode === "update" || mode === "upsert";
  const keyMissing = needsKey && (create || !key.length || !key.every((k) => mapped.some((m) => m.name === k)));
  const ready = !!preview && mapped.length > 0 && (create ? !!newName.trim() : !!tableName) && !keyMissing;

  const run = async () => {
    if (!(await db.open(conn.id))) return;
    const id = transferApi.newTask();
    task.current = id;
    setResult(null);
    setProgress({ read: 0, imported: 0, errors: 0, done: 0, total: 0 });
    try {
      const r = await transferApi.import(
        id,
        {
          connId: conn.id,
          database: target.database,
          schema: target.schema,
          path,
          source,
          table: create ? newName.trim() : tableName,
          create,
          columns: mapped.map((m) => ({ target: m.name.trim(), source: m.source, typeName: m.type })),
          mode,
          continueOnError: goOn,
          emptyAsNull,
        },
        setProgress,
      );
      setResult(r);
      if (r.kept || (!r.rolledBack && !r.cancelled)) onDone();
    } catch (e) {
      toast.error(e);
    } finally {
      task.current = null;
      setProgress(null);
    }
  };

  const steps = [t("transfer.stepSource"), t("transfer.stepTarget"), t("transfer.stepRun")];
  const srcOptions = useMemo(
    () => [{ value: "-1", label: t("transfer.skip") }, ...(preview?.columns ?? []).map((c, i) => ({ value: String(i), label: c }))],
    [preview],
  );

  let body: ReactNode;
  if (step === 0) {
    body = (
      <div className="flex flex-col gap-4">
        <Field label={t("transfer.file")} hint={t("transfer.importFileHint")}>
          <FilePicker path={path} onPick={pick} />
        </Field>
        <div className="grid grid-cols-2 gap-x-4 gap-y-3">
          <Field label={t("transfer.format")} className="col-span-2">
            <Segmented
              value={source.format}
              onChange={(format: ImportFormat) => setSource((s) => ({ ...s, format }))}
              options={[
                { value: "csv", label: "CSV" },
                { value: "json", label: "JSON" },
                { value: "excel", label: "Excel" },
              ]}
            />
          </Field>
          {source.format === "csv" && (
            <>
              <Field label={t("transfer.encoding")}>
                <Select value={source.encoding} options={ENCODINGS} onChange={(encoding) => setSource((s) => ({ ...s, encoding }))} />
              </Field>
              <Field label={t("export.delimiter")}>
                <Select
                  value={source.delimiter}
                  options={[
                    { value: ",", label: t("export.comma") },
                    { value: "\t", label: t("export.tab") },
                    { value: ";", label: t("export.semicolon") },
                    { value: "|", label: t("export.pipe") },
                  ]}
                  onChange={(delimiter) => setSource((s) => ({ ...s, delimiter }))}
                />
              </Field>
              <Field label={t("transfer.nullText")} hint={t("transfer.nullTextHint")} className="col-span-2">
                <Input mono value={source.nullText ?? ""} onChange={(e) => setSource((s) => ({ ...s, nullText: e.target.value }))} />
              </Field>
            </>
          )}
          {source.format === "excel" && (
            <Field label={t("transfer.sheet")} className="col-span-2">
              <Select
                value={source.sheet}
                options={(preview?.sheets ?? (source.sheet ? [source.sheet] : [])).map((s) => ({ value: s, label: s }))}
                onChange={(sheet) => setSource((s) => ({ ...s, sheet }))}
              />
            </Field>
          )}
        </div>
        {source.format !== "json" && (
          <SwitchRow title={t("transfer.header")} checked={source.header} onChange={(header) => setSource((s) => ({ ...s, header }))} />
        )}
        {previewError && <div className="text-xs text-red-600 select-text dark:text-red-400">{previewError}</div>}
        {preview && (
          <Field label={t("transfer.preview", { n: Math.min(preview.rows.length, 10) })}>
            {preview.columns.length ? (
              <div className="max-h-52 overflow-auto rounded-lg border border-line">
                <table className="w-full text-xs">
                  <thead className="sticky top-0 bg-subtle">
                    <tr>
                      {preview.columns.map((c, i) => (
                        <th key={i} className="px-2.5 py-1.5 text-left font-medium whitespace-nowrap text-muted">
                          {c}
                        </th>
                      ))}
                    </tr>
                  </thead>
                  <tbody>
                    {preview.rows.slice(0, 10).map((r, i) => (
                      <tr key={i} className="border-t border-line">
                        {r.map((v, j) => (
                          <td key={j} className={cx("max-w-60 truncate px-2.5 py-1 font-mono", v === null && "text-muted")}>
                            {v ?? "NULL"}
                          </td>
                        ))}
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            ) : (
              <div className="text-xs text-muted">{t("transfer.noData")}</div>
            )}
          </Field>
        )}
      </div>
    );
  } else if (step === 1) {
    body = (
      <div className="flex flex-col gap-4">
        <div className="grid grid-cols-[auto_1fr] items-end gap-3">
          <Segmented
            value={create ? "new" : "existing"}
            onChange={(v) => {
              setCreate(v === "new");
              if (v === "new" && (mode === "update" || mode === "upsert")) setMode("append");
            }}
            options={[
              { value: "existing", label: t("transfer.existingTable") },
              { value: "new", label: t("transfer.newTable") },
            ]}
          />
          {create ? (
            <Input mono value={newName} placeholder={t("transfer.tableName")} onChange={(e) => setNewName(e.target.value)} />
          ) : (
            <Select value={tableName} options={tables.map((x) => ({ value: x, label: x }))} onChange={setTableName} />
          )}
        </div>
        <Field label={t("transfer.mode")} hint={t(`transfer.mode.${mode}Desc`)}>
          <Segmented
            value={mode}
            onChange={setMode}
            options={(["append", "update", "upsert", "replace"] as const)
              .filter((m) => (!create && conn.caps.transactions) || m === "append" || m === "replace")
              .map((m) => ({ value: m, label: t(`transfer.mode.${m}`) }))}
          />
        </Field>
        {keyMissing && <div className="text-xs text-red-600 dark:text-red-400">{t("err.importNoKey")}</div>}
        <Field label={t("transfer.mapping")}>
          <div className="max-h-64 overflow-auto rounded-lg border border-line">
            <table className="w-full text-xs">
              <thead className="sticky top-0 z-10 bg-subtle">
                <tr>
                  {create && <th className="w-8" />}
                  <th className="px-2.5 py-1.5 text-left font-medium text-muted">{create ? t("transfer.sourceColumn") : t("transfer.targetColumn")}</th>
                  <th className="px-2.5 py-1.5 text-left font-medium text-muted">{create ? t("transfer.targetColumn") : t("transfer.sourceColumn")}</th>
                  {create && <th className="px-2.5 py-1.5 text-left font-medium text-muted">{t("transfer.type")}</th>}
                </tr>
              </thead>
              <tbody>
                {create
                  ? newCols.map((c, i) => (
                      <tr key={i} className="border-t border-line">
                        <td className="pl-2.5">
                          <input
                            type="checkbox"
                            className="accent-[var(--color-accent)]"
                            checked={c.include}
                            onChange={() => setNewCols((l) => l.map((x, j) => (j === i ? { ...x, include: !x.include } : x)))}
                          />
                        </td>
                        <td className="px-2.5 py-1 font-mono">{preview?.columns[i]}</td>
                        <td className="px-1.5 py-1">
                          <Input
                            mono
                            className="h-7"
                            value={c.name}
                            disabled={!c.include}
                            onChange={(e) => setNewCols((l) => l.map((x, j) => (j === i ? { ...x, name: e.target.value } : x)))}
                          />
                        </td>
                        <td className="px-1.5 py-1">
                          <Input
                            mono
                            className="h-7"
                            value={c.type}
                            disabled={!c.include}
                            onChange={(e) => setNewCols((l) => l.map((x, j) => (j === i ? { ...x, type: e.target.value } : x)))}
                          />
                        </td>
                      </tr>
                    ))
                  : (columns ?? []).map((c) => (
                      <tr key={c.name} className="border-t border-line">
                        <td className="px-2.5 py-1 font-mono">
                          <span className="flex items-center gap-1.5">
                            {key.includes(c.name) && <Key size={11} className="shrink-0 text-amber-500" />}
                            <span className="truncate">{c.name}</span>
                            <span className="truncate text-[11px] text-muted">{c.typeName}</span>
                          </span>
                        </td>
                        <td className="px-1.5 py-1">
                          <Select
                            className="h-7"
                            value={String(mapping[c.name] ?? -1)}
                            options={srcOptions}
                            onChange={(v) => setMapping((m) => ({ ...m, [c.name]: Number(v) }))}
                          />
                        </td>
                      </tr>
                    ))}
              </tbody>
            </table>
          </div>
        </Field>
      </div>
    );
  } else {
    body = (
      <div className="flex flex-col gap-4">
        <SwitchRow title={t("transfer.continueOnError")} desc={t(conn.caps.transactions ? "transfer.continueImportDesc" : "transfer.continueKeptDesc")} checked={goOn} disabled={running} onChange={setGoOn} />
        <SwitchRow title={t("transfer.emptyAsNull")} checked={emptyAsNull} disabled={running} onChange={setEmptyAsNull} />
        <ProductionWarning target={target} />
        {progress && (
          <div className="flex flex-col gap-1.5">
            <ProgressBar value={progress.total ? progress.done / progress.total : null} />
            <span className="flex items-center gap-1.5 text-xs text-muted">
              <Loader2 size={12} className="animate-spin" />
              {t("transfer.importProgress", {
                read: formatNumber(progress.read),
                imported: formatNumber(progress.imported),
                errors: formatNumber(progress.errors),
              })}
            </span>
          </div>
        )}
        {result && (
          <div className="flex flex-col gap-2">
            <div className={cx("text-xs", result.errors || result.rolledBack ? "text-red-600 dark:text-red-400" : "text-muted")}>
              {result.kept
                ? t(result.cancelled ? "transfer.importStoppedKept" : "transfer.importFailedKept", { imported: formatNumber(result.imported) })
                : result.cancelled
                ? t("transfer.importCancelled")
                : result.rolledBack
                  ? t("transfer.importRolledBack")
                  : t("transfer.importDone", {
                      imported: formatNumber(result.imported),
                      errors: formatNumber(result.errors),
                      time: formatDuration(result.elapsedMs),
                    })}
            </div>
            <ErrorLog items={result.log.map((x) => ({ at: t("transfer.row", { n: x.row }), error: errorMessage(x.error) }))} />
          </div>
        )}
      </div>
    );
  }

  return (
    <Dialog
      open
      onClose={running ? undefined : onClose}
      title={t("transfer.importTitle", { name: where(target) })}
      width="max-w-3xl"
      divided
      footer={
        running ? (
          <Button icon={<Square size={11} className="text-red-500" />} onClick={() => task.current && transferApi.cancel(task.current)}>
            {t("query.stop")}
          </Button>
        ) : (
          <>
            <Button onClick={onClose}>{t(result ? "common.close" : "common.cancel")}</Button>
            {step > 0 && (
              <Button icon={<ArrowLeft size={14} />} onClick={() => setStep(step - 1)}>
                {t("transfer.back")}
              </Button>
            )}
            {step < 2 ? (
              <Button variant="primary" disabled={step === 0 ? !preview?.columns.length : !ready} onClick={() => setStep(step + 1)}>
                {t("transfer.next")}
                <ArrowRight size={14} />
              </Button>
            ) : (
              <Button
                variant={conn.production ? "danger" : "primary"}
                icon={<Play size={14} />}
                disabled={!ready}
                onClick={() => (conn.production ? setConfirm(true) : run())}
              >
                {t("transfer.importStart")}
              </Button>
            )}
          </>
        )
      }
    >
      <Steps steps={steps} step={step} />
      {body}
      <Confirm
        open={confirm}
        title={t("conn.productionConfirmTitle")}
        message={t("transfer.productionImport", { name: conn.name })}
        danger
        onConfirm={run}
        onClose={() => setConfirm(false)}
      />
    </Dialog>
  );
}
