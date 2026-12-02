import { writeText } from "@tauri-apps/plugin-clipboard-manager";
import { Copy, Loader2 } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { errorMessage } from "../lib/api";
import { formatBytes } from "../lib/format";
import { useI18n } from "../lib/i18n";
import { kvApi, type Bytes, type Codec, type Decoded } from "../lib/kv";
import { useToast } from "../lib/store";
import HexView from "./HexView";
import { cx, IconButton, Select, Tag } from "./ui";

const CODECS: Codec[] = ["auto", "gzip", "zlib", "msgpack", "protobuf"];
const CODEC_STORE = "kv.decode.codec";
const STEP_LABELS: Record<string, string> = { gzip: "gzip", zlib: "zlib", msgpack: "MessagePack", protobuf: "Protobuf", json: "JSON" };

function savedCodec(): Codec {
  const v = localStorage.getItem(CODEC_STORE) as Codec | null;
  return v && CODECS.includes(v) ? v : "auto";
}

/** 值的解码：选择解码方式后在本机解码，显示用到的步骤和结果。source 变化时重新读取和解码。 */
export default function KvDecode({ source, load, className }: { source: string; load: () => Promise<Bytes>; className?: string }) {
  const { t } = useI18n();
  const toast = useToast();
  const [codec, setCodecState] = useState<Codec>(savedCodec);
  const [state, setState] = useState<{ loading: boolean; result?: Decoded; error?: string }>({ loading: true });
  const gen = useRef(0);

  useEffect(() => {
    const g = ++gen.current;
    setState((s) => ({ ...s, loading: true }));
    load()
      .then((b) => kvApi.decode(b, codec))
      .then((result) => g === gen.current && setState({ loading: false, result }))
      .catch((e) => g === gen.current && setState({ loading: false, error: errorMessage(e) }));
  }, [source, codec]);

  const setCodec = (c: Codec) => {
    localStorage.setItem(CODEC_STORE, c);
    setCodecState(c);
  };

  const r = state.error ? undefined : state.result;
  const last = r?.steps[r.steps.length - 1];
  const text = (() => {
    if (!r || last === "hex") return "";
    if (last !== "json" || r.truncated) return r.text;
    try {
      return JSON.stringify(JSON.parse(r.text), null, 2);
    } catch {
      return r.text;
    }
  })();
  const stepLabel = (s: string) => STEP_LABELS[s] ?? (s === "hex" ? t("kv.string.hex") : t("kv.decode.text"));

  return (
    <div className={cx("flex min-h-0 flex-1 flex-col", className)}>
      <div className="flex h-9 shrink-0 items-center gap-2 border-b border-line px-3">
        <span className="text-xs text-muted">{t("kv.decode.codec")}</span>
        <Select
          className="h-7 w-36"
          value={codec}
          options={CODECS.map((c) => ({ value: c, label: c === "auto" ? t("kv.decode.auto") : STEP_LABELS[c] }))}
          onChange={setCodec}
        />
        {state.loading && <Loader2 size={14} className="animate-spin text-muted" />}
        {r && (
          <>
            <div className="flex min-w-0 items-center gap-1">
              {r.steps.map((s, i) => (
                <Tag key={i}>{stepLabel(s)}</Tag>
              ))}
            </div>
            <span className="truncate text-xs text-muted">{t("kv.decode.size", { size: formatBytes(r.len) })}</span>
            {r.truncated && <span className="truncate text-xs text-amber-700 dark:text-amber-400">{t("kv.decode.truncated")}</span>}
          </>
        )}
        {r && last !== "hex" && (
          <IconButton
            className="ml-auto"
            size="sm"
            label={t("common.copy")}
            onClick={() =>
              writeText(text)
                .then(() => toast.success(t("common.copied")))
                .catch((e) => toast.error(e))
            }
          >
            <Copy size={13} />
          </IconButton>
        )}
      </div>
      <div className="min-h-0 flex-1 overflow-auto p-3">
        {state.error ? (
          <div className="selectable text-xs text-red-600 dark:text-red-400">{state.error}</div>
        ) : r && last === "hex" ? (
          <HexView hex={r.text} len={r.len} />
        ) : r ? (
          <pre className="selectable font-mono text-[12.5px] leading-5 whitespace-pre-wrap break-all">{text}</pre>
        ) : null}
      </div>
    </div>
  );
}
