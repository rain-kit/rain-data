import type { Completion, CompletionContext, CompletionResult } from "@codemirror/autocomplete";
import type { CommandDoc } from "./kv";

export interface RedisCompleter {
  /** 命令说明，还没读到时为空。 */
  commands: () => CommandDoc[];
  /** 已加载的、以 prefix 开头的键名。 */
  keys: (prefix: string) => string[];
}

/** 补全列表里最多列出的键名个数。 */
const MAX_KEYS = 200;

const TOKEN = /"(?:[^"\\]|\\.)*"?|'(?:[^'\\]|\\.)*'?|\S+/g;

/** 光标前的文本拆成参数：done 是已经输完的参数，word 是正在输入的（可能为空）。 */
function tokens(before: string): { done: string[]; word: string } {
  const all = before.match(TOKEN) ?? [];
  if (!all.length || /\s$/.test(before)) return { done: all, word: "" };
  return { done: all.slice(0, -1), word: all[all.length - 1] };
}

/** 有子命令的命令（`CLIENT`、`XGROUP` 等）。 */
function containers(docs: CommandDoc[]): Set<string> {
  const s = new Set<string>();
  for (const d of docs) {
    const i = d.name.indexOf(" ");
    if (i > 0) s.add(d.name.slice(0, i));
  }
  return s;
}

/** 光标所在命令的说明，和光标在第几个参数（从 0 起，不含命令名和子命令）。 */
export function commandAt(docs: CommandDoc[], before: string): { doc: CommandDoc; arg: number } | null {
  if (before.trimStart().startsWith("#")) return null;
  const { done, word } = tokens(before);
  const words = [...done, word].filter(Boolean);
  if (!words.length) return null;
  const first = words[0].toUpperCase();
  if (words.length > 1 || done.length) {
    const sub = words.length > 1 ? `${first} ${words[1].toUpperCase()}` : "";
    const d = sub && docs.find((x) => x.name === sub);
    if (d) return { doc: d, arg: done.length - 2 };
  }
  const d = docs.find((x) => x.name === first);
  return d ? { doc: d, arg: done.length - 1 } : null;
}

/** 参数写法里的选项关键字（NX、EX、WITHSCORES 等）。 */
function syntaxTokens(syntax: string): string[] {
  return [...new Set(syntax.match(/\b[A-Z][A-Z0-9_-]+\b/g) ?? [])];
}

function quote(s: string): string {
  return /[\s"'\\]/.test(s) || !s ? `"${s.replace(/[\\"]/g, (c) => `\\${c}`)}"` : s;
}

function commandOption(d: CommandDoc, label: string): Completion {
  return {
    label,
    type: "keyword",
    detail: d.syntax.length > 60 ? `${d.syntax.slice(0, 57)}…` : d.syntax,
    info: [d.summary, `${d.name} ${d.syntax}`.trim()].filter(Boolean).join("\n\n"),
    boost: d.deprecated ? -50 : 0,
  };
}

/** Redis 命令行的补全：命令名、子命令、键名、选项关键字。 */
export function redisCompletion(get: () => RedisCompleter | undefined) {
  return (ctx: CompletionContext): CompletionResult | null => {
    const c = get();
    if (!c) return null;
    const line = ctx.state.doc.lineAt(ctx.pos);
    const before = line.text.slice(0, ctx.pos - line.from);
    if (before.trimStart().startsWith("#")) return null;
    const { done, word } = tokens(before);
    if (word.startsWith('"') || word.startsWith("'")) return null;
    if (!word && !ctx.explicit) return null;
    const from = ctx.pos - word.length;
    const docs = c.commands();

    if (!done.length) {
      if (!docs.length) return null;
      const seen = new Set<string>();
      const options: Completion[] = [];
      for (const d of docs) {
        const name = d.name.split(" ")[0];
        if (seen.has(name)) continue;
        seen.add(name);
        options.push(commandOption(d.name === name ? d : { ...d, syntax: "", summary: "" }, name));
      }
      return { from, options, validFor: /^[\w-]*$/ };
    }

    const first = done[0].toUpperCase();
    if (done.length === 1 && containers(docs).has(first)) {
      const options = docs.filter((d) => d.name.startsWith(`${first} `)).map((d) => commandOption(d, d.name.slice(first.length + 1)));
      return { from, options, validFor: /^[\w-]*$/ };
    }

    const at = commandAt(docs, before);
    if (!at) return null;
    const options: Completion[] = [];
    const keyArg = (at.doc.keys === "first" && at.arg === 0) || (at.doc.keys === "all" && at.arg >= 0);
    if (keyArg) {
      for (const k of c.keys(word).slice(0, MAX_KEYS)) options.push({ label: quote(k), displayLabel: k, type: "variable" });
    }
    for (const t of syntaxTokens(at.doc.syntax)) options.push({ label: t, type: "keyword", boost: -10 });
    if (!options.length) return null;
    return { from, options, validFor: /^[^\s"']*$/ };
  };
}
