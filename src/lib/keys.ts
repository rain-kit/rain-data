import { useMemo } from "react";
import type { MessageKey } from "../locales/zh-CN";
import { isMac, MOD } from "./format";
import { useSettings } from "./store";

/**
 * 快捷键生效的范围：global 在主界面任何地方；tab 在当前标签里（编辑器和表格都算）；
 * editor 只在 SQL 编辑器里；grid 只在结果表格里（页内查找例外：显示表数据或文档标签时焦点在哪里都有效，
 * 焦点在编辑器里时编辑器优先，所以仍归在 grid，可以和编辑器的查找用同一个按键）。同一个按键在重叠的范围里只能给一个命令。
 */
export type KeyScope = "global" | "tab" | "editor" | "grid";

export const SCOPES: KeyScope[] = ["global", "tab", "editor", "grid"];

/** 可以修改的命令和默认按键。按键用 CodeMirror 的写法：Mod 在 macOS 是 ⌘，其他平台是 Ctrl。 */
export const COMMANDS = [
  { id: "quickOpen", scope: "global", keys: ["Mod-p"] },
  { id: "newQuery", scope: "global", keys: ["Mod-t"] },
  { id: "closeTab", scope: "global", keys: ["Mod-w"] },
  { id: "nextTab", scope: "global", keys: ["Ctrl-Tab"] },
  { id: "prevTab", scope: "global", keys: ["Ctrl-Shift-Tab"] },
  { id: "openSettings", scope: "global", keys: ["Mod-,"] },
  { id: "save", scope: "tab", keys: ["Mod-s"] },
  { id: "run", scope: "editor", keys: ["Mod-Enter", "F9"] },
  { id: "runAll", scope: "editor", keys: ["Mod-Shift-Enter"] },
  { id: "explain", scope: "editor", keys: ["Mod-Shift-e"] },
  { id: "stop", scope: "editor", keys: [] },
  { id: "format", scope: "editor", keys: ["Shift-Alt-f"] },
  { id: "toggleComment", scope: "editor", keys: ["Mod-/"] },
  { id: "upperCase", scope: "editor", keys: ["Mod-Shift-u"] },
  { id: "lowerCase", scope: "editor", keys: ["Mod-Shift-l"] },
  { id: "find", scope: "editor", keys: ["Mod-f"] },
  { id: "complete", scope: "editor", keys: ["Ctrl-Space"] },
  { id: "copyWithHeader", scope: "grid", keys: ["Mod-Shift-c"] },
  { id: "editCell", scope: "grid", keys: ["F2"] },
  { id: "viewCell", scope: "grid", keys: ["Mod-Enter"] },
  { id: "deleteRow", scope: "grid", keys: ["Mod-Delete"] },
  { id: "pickFk", scope: "grid", keys: ["Alt-ArrowDown"] },
  { id: "findInPage", scope: "grid", keys: ["Mod-f"] },
  { id: "findNext", scope: "grid", keys: ["F3"] },
  { id: "findPrev", scope: "grid", keys: ["Shift-F3"] },
] as const satisfies readonly { id: string; scope: KeyScope; keys: readonly string[] }[];

export type CommandId = (typeof COMMANDS)[number]["id"];
export type Keymap = Record<CommandId, string[]>;

export const commandLabel = (id: CommandId) => `keys.cmd.${id}` as MessageKey;
export const scopeLabel = (s: KeyScope) => `keys.scope.${s}` as MessageKey;

const NAMED = [
  "Enter",
  "Tab",
  "Backspace",
  "Delete",
  "Insert",
  "Home",
  "End",
  "PageUp",
  "PageDown",
  "ArrowUp",
  "ArrowDown",
  "ArrowLeft",
  "ArrowRight",
  "Escape",
  "Space",
  ...Array.from({ length: 24 }, (_, i) => `F${i + 1}`),
];
const NAMED_LOWER = new Map(NAMED.map((k) => [k.toLowerCase(), k]));
NAMED_LOWER.set("esc", "Escape");
NAMED_LOWER.set(" ", "Space");

/** 与 CodeMirror 一样按 - 拆分，最后一个 - 可以是按键本身（如 Mod--）。 */
const splitKey = (key: string) => key.split(/-(?!$)/);

/** 统一写法：修饰键按 Mod、Ctrl、Alt、Shift 排序，字母小写；macOS 以外 Ctrl 就是 Mod。 */
export function normalizeKey(key: string): string {
  const parts = splitKey(key.trim());
  const name = parts.pop() ?? "";
  let mod = false;
  let ctrl = false;
  let alt = false;
  let shift = false;
  for (const p of parts) {
    const m = p.toLowerCase();
    if (m === "mod" || m === "cmd" || m === "meta") mod = true;
    else if (m === "ctrl" || m === "control") {
      if (isMac) ctrl = true;
      else mod = true;
    } else if (m === "alt" || m === "option") alt = true;
    else if (m === "shift") shift = true;
  }
  const k = name.length === 1 ? name.toLowerCase() : (NAMED_LOWER.get(name.toLowerCase()) ?? name);
  return [mod && "Mod", ctrl && "Ctrl", alt && "Alt", shift && "Shift", k].filter(Boolean).join("-");
}

const CODE_KEYS: Record<string, string> = {
  Slash: "/",
  Backslash: "\\",
  Minus: "-",
  Equal: "=",
  BracketLeft: "[",
  BracketRight: "]",
  Semicolon: ";",
  Quote: "'",
  Comma: ",",
  Period: ".",
  Backquote: "`",
  Space: "Space",
};
const MODIFIERS = new Set(["Control", "Shift", "Alt", "Meta", "AltGraph", "CapsLock", "OS", "Dead", "Unidentified", "Process"]);

type KeyEventLike = Pick<KeyboardEvent, "key" | "code" | "ctrlKey" | "metaKey" | "altKey" | "shiftKey">;

/** 按下的按键，统一写法；只按了修饰键时返回 null。字母、数字和符号按键位取，不受 Shift 影响。 */
export function eventKey(e: KeyEventLike): string | null {
  if (MODIFIERS.has(e.key)) return null;
  let name = /^Key([A-Z])$/.exec(e.code)?.[1].toLowerCase() ?? /^Digit(\d)$/.exec(e.code)?.[1] ?? CODE_KEYS[e.code];
  if (!name) name = e.key.length === 1 ? e.key.toLowerCase() : (NAMED_LOWER.get(e.key.toLowerCase()) ?? e.key);
  const mod = isMac ? e.metaKey : e.ctrlKey;
  return [mod && "Mod", isMac && e.ctrlKey && "Ctrl", e.altKey && "Alt", e.shiftKey && "Shift", name].filter(Boolean).join("-");
}

const KEY_NAMES: Record<string, string> = { ArrowUp: "↑", ArrowDown: "↓", ArrowLeft: "←", ArrowRight: "→", Escape: "Esc" };

/** 显示用的写法，如 Ctrl+Shift+Enter、⌘+P。 */
export function keyLabel(key: string): string {
  return splitKey(normalizeKey(key))
    .map((p) => {
      if (p === "Mod") return MOD;
      if (p === "Ctrl") return "Ctrl";
      if (p === "Alt" || p === "Shift") return p;
      return KEY_NAMES[p] ?? (p.length === 1 ? p.toUpperCase() : p);
    })
    .join("+");
}

const DEFAULTS = Object.fromEntries(COMMANDS.map((c) => [c.id, c.keys.map(normalizeKey)])) as Keymap;
const SCOPE_OF = Object.fromEntries(COMMANDS.map((c) => [c.id, c.scope])) as Record<CommandId, KeyScope>;

export const defaultKeys = (id: CommandId) => DEFAULTS[id];
export const commandScope = (id: CommandId) => SCOPE_OF[id];

/** 设置里保存的修改合并到默认按键上，不认识的命令忽略。 */
export function resolveKeymap(overrides?: Record<string, string[]>): Keymap {
  const km = { ...DEFAULTS };
  for (const [id, keys] of Object.entries(overrides ?? {})) {
    if (id in km) km[id as CommandId] = [...new Set(keys.map(normalizeKey))];
  }
  return km;
}

/** 只保留与默认不同的命令，写回设置。 */
export function keymapOverrides(km: Keymap): Record<string, string[]> {
  const out: Record<string, string[]> = {};
  for (const c of COMMANDS) {
    const keys = km[c.id];
    const def = DEFAULTS[c.id];
    if (keys.length !== def.length || keys.some((k, i) => k !== def[i])) out[c.id] = keys;
  }
  return out;
}

/** 两个范围有重叠时，同一个按键会冲突。 */
export const scopesOverlap = (a: KeyScope, b: KeyScope) => a === b || a === "global" || b === "global" || a === "tab" || b === "tab";

/** 剪切、复制、粘贴、全选、撤销、重做由系统和编辑器处理，不能占用。 */
const RESERVED = new Set(["Mod-c", "Mod-v", "Mod-x", "Mod-a", "Mod-z", "Mod-y", "Mod-Shift-z"]);

/** 能不能作为快捷键：要带 Ctrl / ⌘ / Alt，功能键可以单独使用。 */
export function checkKey(key: string): "reserved" | "needModifier" | null {
  if (RESERVED.has(key)) return "reserved";
  const parts = splitKey(key);
  const name = parts[parts.length - 1];
  if (/^F\d+$/.test(name)) return null;
  return parts.some((p) => p === "Mod" || p === "Ctrl" || p === "Alt") ? null : "needModifier";
}

/** 当前生效的快捷键，设置改变时更新。 */
export function useKeymap(): Keymap {
  const { settings } = useSettings();
  const overrides = settings?.keymap;
  return useMemo(() => resolveKeymap(overrides), [overrides]);
}

/** 按键事件是不是这个命令的快捷键。 */
export function isHotkey(e: KeyEventLike, km: Keymap, id: CommandId): boolean {
  const key = eventKey(e);
  return !!key && km[id].includes(key);
}

/** 命令的第一个快捷键的显示写法，没有绑定时为空。 */
export const hotkey = (km: Keymap, id: CommandId) => (km[id][0] ? keyLabel(km[id][0]) : "");

/** 按钮提示：名称后面括号里写上快捷键。 */
export const withHotkey = (label: string, km: Keymap, id: CommandId) => {
  const k = hotkey(km, id);
  return k ? `${label} (${k})` : label;
};
