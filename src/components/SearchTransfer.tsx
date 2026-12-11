import { FileDown, FileUp, Loader2, Square } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { errorMessage, transferApi } from "../lib/api";
import { fileName, formatDuration, formatNumber } from "../lib/format";
import { useI18n } from "../lib/i18n";
import {
  notifySearchChanged,
  searchApi,
  useSearchStore,
  type DocExportProgress,
  type DocFilter,
  type DocFormat,
  type DocImportProgress,
  type DocImportResult,
  type SortKey,
} from "../lib/search";
import { useToast } from "../lib/store";
import type { ConnView, ImportFormat, ImportPreview, SourceOptions } from "../lib/types";
import { ENCODINGS, ErrorLog, FilePicker, formatOf, ProgressBar } from "./TransferDialogs";
import { Button, ComboInput, cx, Dialog, Field, Input, Segmented, Select, SwitchRow } from "./ui";

/** Excel 一个工作表最多的数据行，与后端 XLSX_MAX_ROWS 一致。 */
const XLSX_MAX_ROWS = 1_048_575;

export interface DocExportTask {
  conn: ConnView;
  index: string;
  /** 文档页当前的条件，有它时可以只导出符合条件的文档。 */
  query?: unknown;
  filter?: DocFilter;
  sort?: SortKey[];
  /** 文档页显示的列，可以只导出这些字段。 */
  fields?: string[];
  /** 当前条件下的文档数。 */
  count?: number;
}

/** 导出文档：NDJSON、JSON、CSV、Excel，后台按批读取。 */
export function ExportDocs({ task, onClose }: { task: DocExportTask; onClose: () => void }) {
  const { t } = useI18n();
  const toast = useToast();
  const hasCondition = task.query !== undefined || !!task.filter?.nodes.length || !!task.filter?.text?.trim();
  const [format, setFormat] = useState<DocFormat>("ndjson");
  const [scope, setScope] = useState<"filtered" | "all">(hasCondition ? "filtered" : "all");
  const [onlyShown, setOnlyShown] = useState(false);
  const [withId, setWithId] = useState(true);
  const [progress, setProgress] = useState<DocExportProgress | null>(null);
  const running = useRef<string | null>(null);

  const tooMany = format === "xlsx" && task.count !== undefined && scope === "filtered" && task.count > XLSX_MAX_ROWS;

  const start = async () => {
    try {
      const path = await searchApi.exportPick(task.index.replace(/[*,]/g, "_"), format);
      if (!path) return;
      const id = transferApi.newTask();
      running.current = id;
      setProgress({ docs: 0, total: 0 });
      const filtered = scope === "filtered";
      const r = await searchApi.exportDocs(
        id,
        task.conn.id,
        {
          index: task.index,
          query: filtered ? task.query : undefined,
          filter: filtered ? task.filter : undefined,
          sort: task.sort,
          fields: onlyShown ? (task.fields ?? []) : [],
          withId,
          format,
          path,
        },
        setProgress,
      );
      if (r.cancelled) toast.info(t("transfer.cancelled"));
      else {
        toast.success(t("search.transfer.exportDone", { file: fileName(path), n: formatNumber(r.docs), time: formatDuration(r.elapsedMs) }));
        onClose();
      }
    } catch (e) {
      toast.error(e);
    } finally {
      running.current = null;
      setProgress(null);
    }
  };

  return (
    <Dialog
      open
      onClose={progress ? undefined : onClose}
      title={t("search.transfer.exportTitle", { index: task.index })}
      width="max-w-lg"
      divided
      footer={
        progress ? (
          <>
            <span className="flex min-w-0 flex-1 items-center gap-1.5 text-xs text-muted">
              <Loader2 size={13} className="shrink-0 animate-spin" />
              <span className="truncate">{t("search.transfer.exportProgress", { done: formatNumber(progress.docs), total: formatNumber(progress.total) })}</span>
            </span>
            <Button icon={<Square size={11} className="text-red-500" />} onClick={() => running.current && transferApi.cancel(running.current)}>
              {t("query.stop")}
            </Button>
          </>
        ) : (
          <>
            <Button onClick={onClose}>{t("common.cancel")}</Button>
            <Button variant="primary" icon={<FileDown size={14} />} disabled={tooMany} onClick={start}>
              {t("search.transfer.exportStart")}
            </Button>
          </>
        )
      }
    >
      <div className="flex flex-col gap-4 pb-1">
        <Field label={t("transfer.format")} hint={t(`search.transfer.format.${format}`)}>
          <Segmented
            value={format}
            onChange={setFormat}
            options={[
              { value: "ndjson", label: "NDJSON" },
              { value: "json", label: "JSON" },
              { value: "csv", label: "CSV" },
              { value: "xlsx", label: "Excel" },
            ]}
          />
        </Field>
        {hasCondition && (
          <Field label={t("search.transfer.scope")}>
            <Segmented
              value={scope}
              onChange={setScope}
              options={[
                {
                  value: "filtered",
                  label: task.count === undefined ? t("search.transfer.scopeFiltered") : t("search.transfer.scopeFilteredN", { n: formatNumber(task.count) }),
                },
                { value: "all", label: t("search.transfer.scopeAll") },
              ]}
            />
          </Field>
        )}
        {!!task.fields?.length && (
          <SwitchRow
            title={t("search.transfer.onlyShown")}
            desc={t("search.transfer.onlyShownDesc", { n: task.fields.length })}
            checked={onlyShown}
            onChange={setOnlyShown}
          />
        )}
        <SwitchRow title={t("search.transfer.withId")} checked={withId} onChange={setWithId} />
        {tooMany && <div className="text-xs text-red-600 dark:text-red-400">{t("err.exportTooManyRows")}</div>}
        {progress && <ProgressBar value={progress.total ? progress.docs / progress.total : null} />}
      </div>
    </Dialog>
  );
}

const PREVIEW_ROWS = 10;

/** 从文件导入文档：NDJSON / JSON、CSV、Excel，用 _bulk 分批写入。 */
export function ImportDocs({ conn, index, onClose, onDone }: { conn: ConnView; index?: string; onClose: () => void; onDone?: () => void }) {
  const { t } = useI18n();
  const toast = useToast();
  const lists = useSearchStore().lists;
  const [path, setPath] = useState("");
  const [source, setSource] = useState<SourceOptions>({ format: "json", encoding: "utf-8", delimiter: ",", header: true, sheet: "" });
  const [preview, setPreview] = useState<ImportPreview | null>(null);
  const [previewError, setPreviewError] = useState("");
  const [target, setTarget] = useState(index ?? "");
  const [action, setAction] = useState<"index" | "create">("index");
  const [batch, setBatch] = useState("1000");
  const [infer, setInfer] = useState(true);
  const [stopOnError, setStopOnError] = useState(false);
  const [progress, setProgress] = useState<DocImportProgress | null>(null);
  const [result, setResult] = useState<DocImportResult | null>(null);
  const running = useRef<string | null>(null);

  useEffect(() => {
    if (!path) return;
    let stale = false;
    setPreviewError("");
    transferApi
      .preview(path, source, conn.kind)
      .then((p) => {
        if (stale) return;
        setPreview(p);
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

  const pick = async () => {
    try {
      const p = await transferApi.pickImport();
      if (!p) return;
      setPath(p);
      setResult(null);
      setSource((s) => ({ ...s, ...formatOf(p) }));
    } catch (e) {
      toast.error(e);
    }
  };

  const batchSize = Number(batch);
  const batchOk = /^\d+$/.test(batch) && batchSize >= 1 && batchSize <= 10000;
  const ready = !!path && !!preview && !!target.trim() && batchOk;
  const indexNames = (lists[conn.id]?.indices ?? []).filter((i) => !i.name.startsWith(".")).map((i) => i.name);
  const aliasNames = (lists[conn.id]?.aliases ?? []).map((a) => a.name);
  const names = [...new Set([...indexNames, ...aliasNames])].sort();

  const run = async () => {
    const id = transferApi.newTask();
    running.current = id;
    setResult(null);
    setProgress({ read: 0, ok: 0, failed: 0, done: 0, total: 0 });
    try {
      const r = await searchApi.importDocs(
        id,
        conn.id,
        { index: target.trim(), path, source, action, batchSize, infer: source.format !== "json" && infer, stopOnError },
        setProgress,
      );
      setResult(r);
      if (r.ok) {
        notifySearchChanged(conn.id);
        onDone?.();
      }
    } catch (e) {
      toast.error(e);
    } finally {
      running.current = null;
      setProgress(null);
    }
  };

  const busy = !!progress;
  const summary = (r: DocImportResult) => {
    if (r.cancelled) return t("search.transfer.importCancelled", { ok: formatNumber(r.ok) });
    if (r.halted) return t("search.transfer.importHalted", { ok: formatNumber(r.ok), failed: formatNumber(r.failed) });
    return t("search.transfer.importDone", { ok: formatNumber(r.ok), failed: formatNumber(r.failed), time: formatDuration(r.elapsedMs) });
  };

  return (
    <Dialog
      open
      onClose={busy ? undefined : onClose}
      title={t("search.transfer.importTitle", { name: conn.name })}
      width="max-w-3xl"
      divided
      footer={
        busy ? (
          <Button icon={<Square size={11} className="text-red-500" />} onClick={() => running.current && transferApi.cancel(running.current)}>
            {t("query.stop")}
          </Button>
        ) : (
          <>
            <Button onClick={onClose}>{t(result ? "common.close" : "common.cancel")}</Button>
            <Button variant="primary" icon={<FileUp size={14} />} disabled={!ready} onClick={run}>
              {t("search.transfer.importStart")}
            </Button>
          </>
        )
      }
    >
      <div className="flex flex-col gap-4 pb-1">
        <Field label={t("transfer.file")} hint={t("search.transfer.importFileHint")}>
          <FilePicker path={path} disabled={busy} onPick={pick} />
        </Field>
        <div className="grid grid-cols-2 gap-x-4 gap-y-3">
          <Field label={t("transfer.format")} className="col-span-2">
            <Segmented
              value={source.format}
              onChange={(format: ImportFormat) => setSource((s) => ({ ...s, format }))}
              options={[
                { value: "json", label: "NDJSON / JSON" },
                { value: "csv", label: "CSV" },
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
          <SwitchRow title={t("transfer.header")} desc={t("search.transfer.headerDesc")} checked={source.header} onChange={(header) => setSource((s) => ({ ...s, header }))} />
        )}
        {previewError && <div className="text-xs text-red-600 select-text dark:text-red-400">{previewError}</div>}
        {preview && (
          <Field label={t("transfer.preview", { n: Math.min(preview.rows.length, PREVIEW_ROWS) })}>
            {preview.columns.length ? (
              <div className="max-h-44 overflow-auto rounded-lg border border-line">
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
                    {preview.rows.slice(0, PREVIEW_ROWS).map((r, i) => (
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
        <div className="grid grid-cols-2 gap-x-4 gap-y-3">
          <Field label={t("search.transfer.target")} hint={t("search.transfer.targetHint")}>
            <ComboInput value={target} options={names} placeholder={t("search.index.name")} onChange={setTarget} />
          </Field>
          <Field label={t("search.transfer.batchSize")} error={batchOk ? undefined : t("search.index.numberInvalid")}>
            <Input mono value={batch} disabled={busy} onChange={(e) => setBatch(e.target.value.trim())} />
          </Field>
          <Field label={t("search.transfer.action")} hint={t(`search.transfer.action.${action}Desc`)} className="col-span-2">
            <Segmented
              value={action}
              onChange={setAction}
              options={[
                { value: "index", label: t("search.transfer.action.index") },
                { value: "create", label: t("search.transfer.action.create") },
              ]}
            />
          </Field>
        </div>
        {source.format !== "json" && <SwitchRow title={t("search.transfer.infer")} desc={t("search.transfer.inferDesc")} checked={infer} disabled={busy} onChange={setInfer} />}
        <SwitchRow title={t("search.transfer.stopOnError")} desc={t("search.transfer.stopOnErrorDesc")} checked={stopOnError} disabled={busy} onChange={setStopOnError} />
        {progress && (
          <div className="flex flex-col gap-1.5">
            <ProgressBar value={progress.total ? progress.done / progress.total : null} />
            <span className="flex items-center gap-1.5 text-xs text-muted">
              <Loader2 size={12} className="animate-spin" />
              {t("search.transfer.importProgress", { read: formatNumber(progress.read), ok: formatNumber(progress.ok), failed: formatNumber(progress.failed) })}
            </span>
          </div>
        )}
        {result && (
          <div className="flex flex-col gap-2">
            <div className={cx("text-xs", result.failed || result.halted || result.fileError ? "text-red-600 dark:text-red-400" : "text-muted")}>{summary(result)}</div>
            {result.fileError && <div className="text-xs text-red-600 select-text dark:text-red-400">{errorMessage(result.fileError)}</div>}
            <ErrorLog
              items={result.errors.map((x) => ({
                at: x.id ? t("search.transfer.itemId", { n: x.item, id: x.id }) : t("search.transfer.item", { n: x.item }),
                error: x.reason,
              }))}
            />
          </div>
        )}
      </div>
    </Dialog>
  );
}
