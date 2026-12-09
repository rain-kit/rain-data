import { Download, Loader2, Square } from "lucide-react";
import { useEffect, useState } from "react";
import { fileApi, tabApi } from "../lib/api";
import { fileName, formatDatePattern, formatDuration } from "../lib/format";
import { useI18n } from "../lib/i18n";
import { isCancelled, type useTabSession } from "../lib/session";
import { useToast } from "../lib/store";
import type { ExportFormat, ExportOptions, TableSource } from "../lib/types";
import { ENCODINGS } from "./TransferDialogs";
import { Button, Dialog, Field, Input, Segmented, Select, SwitchRow } from "./ui";

const STORE = "export.options";
const DEFAULTS: ExportOptions = { format: "csv", header: true, bom: true, delimiter: ",", encoding: "utf-8", nullText: "", dateFormat: "" };
const FORMATS: { value: ExportFormat; label: string }[] = [
  { value: "csv", label: "CSV" },
  { value: "json", label: "JSON" },
  { value: "xlsx", label: "Excel" },
  { value: "sql", label: "SQL" },
  { value: "markdown", label: "Markdown" },
];
const DATE_PRESETS = ["YYYY/MM/DD", "DD/MM/YYYY", "MM/DD/YYYY", "DD.MM.YYYY", "YYYYMMDD", "YYYY年M月D日"];
const CUSTOM = "custom";

function loadOptions(): ExportOptions {
  try {
    return { ...DEFAULTS, ...JSON.parse(localStorage.getItem(STORE) ?? "{}") };
  } catch {
    return DEFAULTS;
  }
}

/** 导出的数据来源：查询语句（重新执行）或整张表。 */
export type ExportSource = { sql: string } | { table: TableSource };

/** 导出查询结果或表：选择格式和选项，在标签会话上执行并写入文件。 */
export default function ExportDialog({
  open,
  onClose,
  session,
  source,
  name,
  fileName: suggested,
}: {
  open: boolean;
  onClose: () => void;
  session: ReturnType<typeof useTabSession>;
  source: ExportSource;
  /** SQL 格式默认的表名，没有 fileName 时也是建议的文件名。 */
  name: string;
  /** 建议的文件名（不含扩展名），如查询结果的名称。 */
  fileName?: string;
}) {
  const { t } = useI18n();
  const toast = useToast();
  const [opts, setOpts] = useState(loadOptions);
  const [insertTable, setInsertTable] = useState(name);
  const [customDate, setCustomDate] = useState(false);
  const [rows, setRows] = useState<number | null>(null);
  const running = rows !== null;
  const isQuery = "sql" in source;
  const { format } = opts;
  const textFile = format !== "xlsx";
  const utf8 = opts.encoding === "utf-8";
  const dateCustom = customDate || (opts.dateFormat !== "" && !DATE_PRESETS.includes(opts.dateFormat));

  useEffect(() => {
    if (open) setInsertTable(name);
  }, [open, name]);

  const set = (patch: Partial<ExportOptions>) =>
    setOpts((o) => {
      const next = { ...o, ...patch };
      localStorage.setItem(STORE, JSON.stringify(next));
      return next;
    });

  const pickDate = (v: string) => {
    setCustomDate(v === CUSTOM);
    if (v !== CUSTOM) set({ dateFormat: v });
    else if (!opts.dateFormat) set({ dateFormat: "YYYY-MM-DD" });
  };

  const start = async () => {
    try {
      const path = await fileApi.exportPick(suggested?.replace(/[\\/:*?"<>|]/g, "_").trim() || name, format);
      if (!path) return;
      setRows(0);
      const r = await session.call((id) =>
        fileApi.exportRun(id, { path, options: opts, insertTable: insertTable.trim(), ...source }, setRows),
      );
      const done = { n: r.rows, file: fileName(path), time: formatDuration(r.elapsedMs) };
      if (r.cancelled) toast.info(t("export.cancelled"));
      else if (r.replaced) toast.info(t("export.doneReplaced", { ...done, replaced: r.replaced, encoding: opts.encoding.toUpperCase() }));
      else toast.success(t("export.done", done));
      onClose();
    } catch (e) {
      if (!isCancelled(e)) toast.error(e);
    } finally {
      setRows(null);
    }
  };

  const stop = () => {
    const id = session.currentId();
    if (id) tabApi.cancel(id).catch(toast.error);
  };

  const sample = opts.dateFormat ? `${formatDatePattern(opts.dateFormat, 2026, 1, 5)} 13:45:30` : "2026-01-05 13:45:30";

  return (
    <Dialog
      open={open}
      onClose={running ? undefined : onClose}
      title={isQuery ? t("export.titleResult") : t("export.titleTable", { name })}
      width="max-w-lg"
      footer={
        running ? (
          <>
            <span className="flex flex-1 items-center gap-1.5 text-xs text-muted">
              <Loader2 size={13} className="animate-spin" />
              {t("export.progress", { n: rows })}
            </span>
            <Button icon={<Square size={11} className="text-red-500" />} onClick={stop}>
              {t("query.stop")}
            </Button>
          </>
        ) : (
          <>
            <Button onClick={onClose}>{t("common.cancel")}</Button>
            <Button variant="primary" icon={<Download size={14} />} onClick={start}>
              {t("export.start")}
            </Button>
          </>
        )
      }
    >
      <div className="flex flex-col gap-4 pb-2">
        <Field label={t("export.format")}>
          <Segmented value={format} options={FORMATS} onChange={(format) => !running && set({ format })} />
        </Field>
        <div className="grid grid-cols-2 gap-3">
          {format === "csv" && (
            <Field label={t("export.delimiter")}>
              <Select
                value={opts.delimiter}
                disabled={running}
                options={[
                  { value: ",", label: t("export.comma") },
                  { value: "\t", label: t("export.tab") },
                  { value: ";", label: t("export.semicolon") },
                  { value: "|", label: t("export.pipe") },
                ]}
                onChange={(delimiter) => set({ delimiter })}
              />
            </Field>
          )}
          {textFile && (
            <Field label={t("transfer.encoding")}>
              <Select value={opts.encoding} options={ENCODINGS} disabled={running} onChange={(encoding) => set({ encoding })} />
            </Field>
          )}
          {(format === "csv" || format === "markdown" || format === "xlsx") && (
            <Field label={t("export.nullText")}>
              <Input
                mono
                value={opts.nullText}
                disabled={running}
                placeholder={t("export.nullTextEmpty")}
                onChange={(e) => set({ nullText: e.target.value })}
              />
            </Field>
          )}
          {format !== "sql" && (
            <Field label={t("export.dateFormat")}>
              <Select
                value={dateCustom ? CUSTOM : opts.dateFormat}
                disabled={running}
                options={[
                  { value: "", label: t("export.dateOriginal") },
                  ...DATE_PRESETS.map((p) => ({ value: p, label: p })),
                  { value: CUSTOM, label: t("export.dateCustom") },
                ]}
                onChange={pickDate}
              />
            </Field>
          )}
          {format !== "sql" && dateCustom && (
            <Field label={t("export.datePattern")}>
              <Input mono value={opts.dateFormat} disabled={running} onChange={(e) => set({ dateFormat: e.target.value })} />
            </Field>
          )}
        </div>
        {format !== "sql" && <p className="-mt-2 text-xs text-muted">{t("export.dateHint", { sample })}</p>}
        {format === "csv" && (
          <>
            <SwitchRow title={t("export.header")} checked={opts.header} disabled={running} onChange={(header) => set({ header })} />
            {utf8 && <SwitchRow title={t("export.bom")} desc={t("export.bomDesc")} checked={opts.bom} disabled={running} onChange={(bom) => set({ bom })} />}
          </>
        )}
        {format === "sql" && isQuery && (
          <Field label={t("export.insertTable")} hint={t("export.insertTableHint")}>
            <Input mono value={insertTable} disabled={running} onChange={(e) => setInsertTable(e.target.value)} />
          </Field>
        )}
        <p className="text-xs text-muted">{isQuery ? t("export.resultHint") : t("export.tableHint")}</p>
      </div>
    </Dialog>
  );
}
