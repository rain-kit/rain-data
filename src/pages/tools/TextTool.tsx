import { ArrowLeftRight, CircleAlert, Eraser } from "lucide-react";
import { useMemo, useState } from "react";
import { Button, Input, Segmented, Select, TextArea } from "../../components/ui";
import { useI18n } from "../../lib/i18n";
import {
  caseModes,
  charCount,
  convertCase,
  joinSeps,
  lineOps,
  processLines,
  processSpace,
  replaceText,
  resolveSep,
  spaceOps,
  splitJoin,
  splitSeps,
  textStats,
  toJsonArray,
  toSqlIn,
  type CaseMode,
  type JoinSep,
  type LineOp,
  type SpaceOp,
  type SplitSep,
} from "../../lib/tools";
import type { MessageKey } from "../../locales/zh-CN";
import { CopyButton, CountBadge, FilterChip, Pane } from "./common";

type Mode = "case" | "split" | "replace" | "lines" | "space" | "convert";
type ConvertKind = "json" | "sqlIn";

const modes: { value: Mode; label: MessageKey }[] = [
  { value: "case", label: "tools.text.mode.case" },
  { value: "split", label: "tools.text.mode.split" },
  { value: "replace", label: "tools.text.mode.replace" },
  { value: "lines", label: "tools.text.mode.lines" },
  { value: "space", label: "tools.text.mode.space" },
  { value: "convert", label: "tools.text.mode.convert" },
];

export default function TextTool() {
  const { t } = useI18n();
  const [mode, setMode] = useState<Mode>("case");
  const [input, setInput] = useState("");
  const [caseMode, setCaseMode] = useState<CaseMode>("upper");
  const [splitFrom, setSplitFrom] = useState<SplitSep>("comma");
  const [convertKind, setConvertKind] = useState<ConvertKind>("json");
  const [convertFrom, setConvertFrom] = useState<SplitSep>("newline");
  const [convertCustom, setConvertCustom] = useState("");
  const [convertEscapes, setConvertEscapes] = useState(false);
  const [convertRegex, setConvertRegex] = useState(false);
  const [convertTrim, setConvertTrim] = useState(true);
  const [convertDropEmpty, setConvertDropEmpty] = useState(true);
  const [jsonPretty, setJsonPretty] = useState(false);
  const [joinTo, setJoinTo] = useState<JoinSep>("newline");
  const [splitCustom, setSplitCustom] = useState("");
  const [joinCustom, setJoinCustom] = useState(",");
  const [splitEscapes, setSplitEscapes] = useState(false);
  const [splitRegex, setSplitRegex] = useState(false);
  const [trimParts, setTrimParts] = useState(true);
  const [dropEmpty, setDropEmpty] = useState(true);
  const [find, setFind] = useState("");
  const [repl, setRepl] = useState("");
  const [useRegex, setUseRegex] = useState(false);
  const [ignoreCase, setIgnoreCase] = useState(false);
  const [replaceAll, setReplaceAll] = useState(true);
  const [replaceEscapes, setReplaceEscapes] = useState(false);
  const [lineOp, setLineOp] = useState<LineOp>("sortAsc");
  const [spaceOp, setSpaceOp] = useState<SpaceOp>("trim");

  const stats = useMemo(() => textStats(input), [input]);

  const result = useMemo((): { output: string; count: number; error?: string } => {
    if (!input) return { output: "", count: 0 };
    try {
      if (mode === "case") return { output: convertCase(input, caseMode), count: 0 };
      if (mode === "split") {
        const from = resolveSep(splitFrom, splitCustom, splitEscapes);
        const to = resolveSep(joinTo, joinCustom, splitEscapes);
        if (!from) return { output: "", count: 0, error: t("tools.text.splitEmpty") };
        return splitJoin(input, from, to, { trim: trimParts, dropEmpty, regex: splitRegex });
      }
      if (mode === "replace") {
        const r = replaceText(input, find, repl, { regex: useRegex, ignoreCase, all: replaceAll, escapes: replaceEscapes });
        return { output: r.output, count: r.count };
      }
      if (mode === "lines") return { output: processLines(input, lineOp), count: 0 };
      if (mode === "space") return { output: processSpace(input, spaceOp), count: 0 };
      const from = resolveSep(convertFrom, convertCustom, convertEscapes);
      if (!from) return { output: "", count: 0, error: t("tools.text.splitEmpty") };
      const opts = { trim: convertTrim, dropEmpty: convertDropEmpty, regex: convertRegex };
      return convertKind === "json" ? toJsonArray(input, from, { ...opts, pretty: jsonPretty }) : toSqlIn(input, from, opts);
    } catch (e) {
      const cause = e instanceof Error ? e.message : String(e);
      return { output: "", count: 0, error: t("tools.invalid", { cause }) };
    }
  }, [
    input,
    mode,
    caseMode,
    splitFrom,
    joinTo,
    splitCustom,
    joinCustom,
    splitEscapes,
    splitRegex,
    trimParts,
    dropEmpty,
    find,
    repl,
    useRegex,
    ignoreCase,
    replaceAll,
    replaceEscapes,
    convertKind,
    convertFrom,
    convertCustom,
    convertEscapes,
    convertRegex,
    convertTrim,
    convertDropEmpty,
    jsonPretty,
    lineOp,
    spaceOp,
    t,
  ]);

  const sepOptions = (kinds: readonly (SplitSep | JoinSep)[]) =>
    kinds.map((k) => ({ value: k, label: t(`tools.text.sep.${k}`) }));

  return (
    <div className="flex h-full flex-col gap-3">
      <div className="flex shrink-0 flex-wrap items-center gap-2">
        <Segmented value={mode} onChange={setMode} options={modes.map((m) => ({ value: m.value, label: t(m.label) }))} />
        <div className="flex-1" />
        <Button size="sm" icon={<ArrowLeftRight size={13} />} disabled={!result.output} onClick={() => setInput(result.output)}>
          {t("tools.useOutput")}
        </Button>
        <Button size="sm" icon={<Eraser size={13} />} disabled={!input} onClick={() => setInput("")}>
          {t("tools.clear")}
        </Button>
      </div>

      {mode === "case" && (
        <div className="flex shrink-0 flex-wrap items-center gap-1.5">
          {caseModes.map((m) => (
            <FilterChip key={m} active={caseMode === m} onClick={() => setCaseMode(m)}>
              {t(`tools.text.case.${m}`)}
            </FilterChip>
          ))}
        </div>
      )}

      {mode === "split" && (
        <div className="flex shrink-0 flex-col gap-2">
          <div className="flex flex-wrap items-center gap-2">
            <span className="text-xs text-muted">{t("tools.text.splitBy")}</span>
            <Select size="sm" className="w-28" value={splitFrom} onChange={setSplitFrom} options={sepOptions(splitSeps)} />
            {splitFrom === "custom" && (
              <Input
                mono
                className="h-7 w-36 text-xs"
                value={splitCustom}
                placeholder={t("tools.text.customSep")}
                onChange={(e) => setSplitCustom(e.target.value)}
              />
            )}
            <span className="text-xs text-muted">{t("tools.text.joinWith")}</span>
            <Select size="sm" className="w-28" value={joinTo} onChange={setJoinTo} options={sepOptions(joinSeps)} />
            {joinTo === "custom" && (
              <Input
                mono
                className="h-7 w-36 text-xs"
                value={joinCustom}
                placeholder={t("tools.text.customSep")}
                onChange={(e) => setJoinCustom(e.target.value)}
              />
            )}
          </div>
          <div className="flex flex-wrap items-center gap-1.5">
            <FilterChip active={trimParts} onClick={() => setTrimParts((v) => !v)}>
              {t("tools.text.trimParts")}
            </FilterChip>
            <FilterChip active={dropEmpty} onClick={() => setDropEmpty((v) => !v)}>
              {t("tools.text.dropEmpty")}
            </FilterChip>
            <FilterChip
              active={splitRegex}
              onClick={() => {
                setSplitRegex((v) => !v);
                if (!splitRegex) setSplitFrom("custom");
              }}
            >
              {t("tools.text.regex")}
            </FilterChip>
            <FilterChip active={splitEscapes} onClick={() => setSplitEscapes((v) => !v)}>
              {t("tools.text.escapes")}
            </FilterChip>
          </div>
        </div>
      )}

      {mode === "replace" && (
        <div className="flex shrink-0 flex-col gap-2">
          <div className="grid grid-cols-2 gap-2">
            <Input mono value={find} placeholder={t("tools.text.find")} onChange={(e) => setFind(e.target.value)} />
            <Input mono value={repl} placeholder={t("tools.text.replaceWith")} onChange={(e) => setRepl(e.target.value)} />
          </div>
          <div className="flex flex-wrap items-center gap-1.5">
            <FilterChip active={useRegex} onClick={() => setUseRegex((v) => !v)}>
              {t("tools.text.regex")}
            </FilterChip>
            <FilterChip active={ignoreCase} onClick={() => setIgnoreCase((v) => !v)}>
              {t("tools.text.ignoreCase")}
            </FilterChip>
            <FilterChip active={replaceAll} onClick={() => setReplaceAll((v) => !v)}>
              {t("tools.text.replaceAll")}
            </FilterChip>
            <FilterChip active={replaceEscapes} onClick={() => setReplaceEscapes((v) => !v)}>
              {t("tools.text.escapes")}
            </FilterChip>
          </div>
        </div>
      )}

      {mode === "lines" && (
        <div className="flex shrink-0 flex-wrap items-center gap-1.5">
          {lineOps.map((op) => (
            <FilterChip key={op} active={lineOp === op} onClick={() => setLineOp(op)}>
              {t(`tools.text.lines.${op}`)}
            </FilterChip>
          ))}
        </div>
      )}

      {mode === "space" && (
        <div className="flex shrink-0 flex-wrap items-center gap-1.5">
          {spaceOps.map((op) => (
            <FilterChip key={op} active={spaceOp === op} onClick={() => setSpaceOp(op)}>
              {t(`tools.text.space.${op}`)}
            </FilterChip>
          ))}
        </div>
      )}

      {mode === "convert" && (
        <div className="flex shrink-0 flex-col gap-2">
          <div className="flex flex-wrap items-center gap-2">
            <Segmented
              value={convertKind}
              onChange={setConvertKind}
              options={[
                { value: "json", label: t("tools.text.convert.json") },
                { value: "sqlIn", label: t("tools.text.convert.sqlIn") },
              ]}
            />
            <span className="text-xs text-muted">{t("tools.text.splitBy")}</span>
            <Select size="sm" className="w-28" value={convertFrom} onChange={setConvertFrom} options={sepOptions(splitSeps)} />
            {convertFrom === "custom" && (
              <Input
                mono
                className="h-7 w-36 text-xs"
                value={convertCustom}
                placeholder={t("tools.text.customSep")}
                onChange={(e) => setConvertCustom(e.target.value)}
              />
            )}
          </div>
          <div className="flex flex-wrap items-center gap-1.5">
            <FilterChip active={convertTrim} onClick={() => setConvertTrim((v) => !v)}>
              {t("tools.text.trimParts")}
            </FilterChip>
            <FilterChip active={convertDropEmpty} onClick={() => setConvertDropEmpty((v) => !v)}>
              {t("tools.text.dropEmpty")}
            </FilterChip>
            {convertKind === "json" && (
              <FilterChip active={jsonPretty} onClick={() => setJsonPretty((v) => !v)}>
                {t("tools.text.jsonPretty")}
              </FilterChip>
            )}
            <FilterChip
              active={convertRegex}
              onClick={() => {
                setConvertRegex((v) => !v);
                if (!convertRegex) setConvertFrom("custom");
              }}
            >
              {t("tools.text.regex")}
            </FilterChip>
            <FilterChip active={convertEscapes} onClick={() => setConvertEscapes((v) => !v)}>
              {t("tools.text.escapes")}
            </FilterChip>
          </div>
        </div>
      )}

      <div className="grid min-h-56 flex-1 grid-cols-2 gap-3.5">
        <Pane
          title={
            <span className="inline-flex items-center gap-1.5 whitespace-nowrap">
              <span>{t("tools.input")}</span>
              {input.length > 0 && (
                <>
                  <CountBadge>{t("tools.chars", { count: stats.chars })}</CountBadge>
                  <CountBadge>{t("tools.diff.lines", { count: stats.lines })}</CountBadge>
                  <CountBadge>{t("tools.text.words", { count: stats.words })}</CountBadge>
                </>
              )}
            </span>
          }
          actions={<CopyButton text={input} />}
        >
          <TextArea className="flex-1" value={input} autoFocus onChange={(e) => setInput(e.target.value)} />
        </Pane>
        <Pane
          title={
            <span className="inline-flex items-center gap-1.5 whitespace-nowrap">
              <span>{t("tools.output")}</span>
              {(mode === "split" || mode === "convert") && input && !result.error && (
                <CountBadge>{t("tools.text.parts", { count: result.count })}</CountBadge>
              )}
              {mode === "replace" && input && find && !result.error && (
                <CountBadge>{t("tools.text.replaced", { count: result.count })}</CountBadge>
              )}
            </span>
          }
          actions={
            <>
              {result.output.length > 0 && (
                <span className="mr-1 font-mono text-[11px] text-muted tabular-nums">{t("tools.chars", { count: charCount(result.output) })}</span>
              )}
              <CopyButton text={result.output} />
            </>
          }
        >
          {!input ? (
            <div className="flex flex-1 flex-col items-center justify-center gap-2.5 rounded-xl border border-dashed border-line bg-subtle/25 px-6 text-center text-muted">
              <div className="flex size-10 items-center justify-center rounded-2xl bg-subtle text-muted/70">
                <ArrowLeftRight size={18} />
              </div>
              <span className="text-xs">{t("tools.outputHint")}</span>
            </div>
          ) : result.error ? (
            <div className="flex flex-1 flex-col items-center justify-center gap-2.5 rounded-xl border border-red-500/25 bg-red-500/[0.04] p-6 text-center">
              <div className="flex size-10 items-center justify-center rounded-2xl bg-red-500/10 text-red-600 dark:text-red-400">
                <CircleAlert size={20} />
              </div>
              <span className="max-w-xs text-xs leading-relaxed break-words text-red-600 dark:text-red-400">{result.error}</span>
            </div>
          ) : (
            <TextArea className="flex-1 bg-subtle/30" readOnly value={result.output} />
          )}
        </Pane>
      </div>
    </div>
  );
}
