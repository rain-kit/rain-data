import { cx } from "./ui";

const STYLE: Record<string, [string, string]> = {
  string: ["S", "bg-sky-500/15 text-sky-700 dark:text-sky-300"],
  hash: ["H", "bg-amber-500/15 text-amber-700 dark:text-amber-300"],
  list: ["L", "bg-emerald-500/15 text-emerald-700 dark:text-emerald-300"],
  set: ["E", "bg-violet-500/15 text-violet-700 dark:text-violet-300"],
  zset: ["Z", "bg-pink-500/15 text-pink-700 dark:text-pink-300"],
  stream: ["X", "bg-cyan-500/15 text-cyan-700 dark:text-cyan-300"],
};

/** 键的类型标记：一个字母的小方块，模块类型显示为灰色的问号。 */
export default function KeyTypeIcon({ type, size = 14 }: { type: string; size?: number }) {
  const [letter, color] = STYLE[type] ?? ["?", "bg-subtle text-muted"];
  return (
    <span
      title={type}
      className={cx("inline-flex shrink-0 items-center justify-center rounded-[3px] font-mono font-semibold", color)}
      style={{ width: size, height: size, fontSize: size * 0.64, lineHeight: 1 }}
    >
      {letter}
    </span>
  );
}
