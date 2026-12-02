import { formatBytes } from "../lib/format";
import { useI18n } from "../lib/i18n";

const PER_LINE = 16;

/** 十六进制查看：偏移、每行 16 字节、可打印字符。hex 可能只是开头部分，len 是总长度。 */
export default function HexView({ hex, len }: { hex: string; len: number }) {
  const { t } = useI18n();
  const shown = Math.floor(hex.length / 2);
  const lines: string[] = [];
  for (let off = 0; off < shown; off += PER_LINE) {
    const bytes: number[] = [];
    for (let i = off; i < Math.min(shown, off + PER_LINE); i++) bytes.push(parseInt(hex.slice(i * 2, i * 2 + 2), 16));
    const hexPart = bytes
      .map((b, i) => (i === 8 ? " " : "") + b.toString(16).padStart(2, "0").toUpperCase())
      .join(" ")
      .padEnd(PER_LINE * 3, " ");
    const ascii = bytes.map((b) => (b >= 0x20 && b < 0x7f ? String.fromCharCode(b) : ".")).join("");
    lines.push(`${off.toString(16).padStart(8, "0").toUpperCase()}  ${hexPart}  ${ascii}`);
  }
  return (
    <>
      <pre className="selectable mb-2 max-h-[55vh] overflow-auto rounded-lg border border-line bg-subtle/40 p-3 font-mono text-[12.5px] leading-5 whitespace-pre">
        {lines.join("\n") || " "}
      </pre>
      <div className="mb-1 text-xs text-muted">
        {shown < len ? t("grid.binPartial", { shown: formatBytes(shown), total: formatBytes(len) }) : t("grid.binSize", { size: formatBytes(len) })}
      </div>
    </>
  );
}
