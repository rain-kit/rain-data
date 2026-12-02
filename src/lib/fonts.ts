import type { FontFamily } from "./types";

/** 设置里没有选字体时编辑器和结果表格用的字体，依次尝试；选了字体时接在后面，补上所选字体里没有的字（如中文）。 */
export const DEFAULT_FONT =
  '"Cascadia Mono", "JetBrains Mono", "SF Mono", Menlo, Consolas, "Microsoft YaHei UI", "PingFang SC", "Noto Sans Mono CJK SC", monospace';

/** 给单个字体名加上引号，名字里有空格、数字时 CSS 也能认。 */
export const quoteFont = (name: string) => `"${name.replace(/["\\]/g, "")}"`;

/** 设置里的字体转成 CSS font-family：单个字体名加引号，配置文件里手写的字体列表原样使用。 */
export function editorFont(value: string) {
  const v = value.trim();
  if (!v) return DEFAULT_FONT;
  return `${/[,"']/.test(v) ? v : quoteFont(v)}, ${DEFAULT_FONT}`;
}

const PROBE = "mmmmmmmmmmlliiWW@#0Oo 中文汉字";
const BASES = ["monospace", "serif", "sans-serif"];

/**
 * 去掉界面里按名字用不了的字体。字体文件里的族名和系统登记的不一定一样
 * （如 Windows 上的 Eras Bold ITC、Segoe UI Variable），这类字体选了也不会生效。
 */
export function usableFonts(list: FontFamily[]) {
  const ctx = document.createElement("canvas").getContext("2d");
  if (!ctx) return list;
  const width = (family: string) => {
    ctx.font = `40px ${family}`;
    return ctx.measureText(PROBE).width;
  };
  const base = BASES.map(width);
  return list.filter((f) => BASES.some((b, i) => width(`${quoteFont(f.name)}, ${b}`) !== base[i]));
}
