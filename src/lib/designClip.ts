import type { Capabilities, CheckDef, ColumnDef, DbKind, DesignInfo, ForeignKeyDef, IndexDef, TableDef } from "./types";

/** 表设计器里可以多选、复制和粘贴的部分。 */
export type DesignPart = "columns" | "indexes" | "foreignKeys" | "checks";

export const DESIGN_PARTS: DesignPart[] = ["columns", "indexes", "foreignKeys", "checks"];

const MARK = "rain-data/table-design";

/** 复制到剪贴板的表结构片段，JSON 文本，粘贴时按 MARK 识别。 */
export interface DesignClip {
  rainData: typeof MARK;
  /** 来源的数据库类型，和目标不同时去掉不通用的属性。 */
  kind: DbKind;
  /** 来源表名，粘贴时索引、外键和检查约束名称里的表名换成目标表名。 */
  table: string;
  part: DesignPart;
  columns: ColumnDef[];
  /** 复制的列里属于主键的。 */
  primaryKey: string[];
  indexes: IndexDef[];
  foreignKeys: ForeignKeyDef[];
  checks: CheckDef[];
}

export const newColumn = (): ColumnDef => ({
  name: "",
  dataType: "",
  notNull: false,
  default: "",
  autoIncrement: false,
  identity: "",
  generated: "",
  stored: false,
  onUpdate: "",
  charset: "",
  collation: "",
  comment: "",
  orig: "",
});

const newIndex = (): IndexDef => ({ name: "", columns: [], unique: false, kind: "", method: "", constraint: false, sql: "" });
const newFk = (): ForeignKeyDef => ({ name: "", columns: [], refSchema: "", refTable: "", refColumns: [], onUpdate: "", onDelete: "" });
const newCheck = (): CheckDef => ({ name: "", expr: "" });

export function makeClip(d: TableDef, kind: DbKind, part: DesignPart, rows: number[]): DesignClip {
  const pick = <T>(list: T[]) => rows.filter((i) => i < list.length).map((i) => list[i]);
  const columns = part === "columns" ? pick(d.columns) : [];
  const names = new Set(columns.map((c) => c.name));
  return {
    rainData: MARK,
    kind,
    table: d.name.trim(),
    part,
    columns,
    primaryKey: d.primaryKey.filter((n) => names.has(n)),
    indexes: part === "indexes" ? pick(d.indexes) : [],
    foreignKeys: part === "foreignKeys" ? pick(d.foreignKeys) : [],
    checks: part === "checks" ? pick(d.checks) : [],
  };
}

export const clipText = (clip: DesignClip) => JSON.stringify(clip, null, 2);

/** 不是复制出来的表结构时返回 null。 */
export function parseClip(text: string): DesignClip | null {
  if (!text.includes(MARK)) return null;
  let o: Partial<DesignClip>;
  try {
    o = JSON.parse(text);
  } catch {
    return null;
  }
  if (!o || o.rainData !== MARK || !DESIGN_PARTS.includes(o.part as DesignPart)) return null;
  const arr = <T>(v: unknown, init: () => T): T[] => (Array.isArray(v) ? v.filter((x) => x && typeof x === "object").map((x) => ({ ...init(), ...x })) : []);
  const clip: DesignClip = {
    rainData: MARK,
    kind: o.kind as DbKind,
    table: typeof o.table === "string" ? o.table : "",
    part: o.part as DesignPart,
    columns: arr(o.columns, newColumn),
    primaryKey: Array.isArray(o.primaryKey) ? o.primaryKey.filter((n) => typeof n === "string") : [],
    indexes: arr(o.indexes, newIndex),
    foreignKeys: arr(o.foreignKeys, newFk),
    checks: arr(o.checks, newCheck),
  };
  return clip[clip.part].length ? clip : null;
}

/** 同名时加上 _1、_2，不区分大小写。 */
function uniqueName(name: string, taken: Set<string>): string {
  if (!name) return name;
  let out = name;
  for (let n = 1; taken.has(out.toLowerCase()); n++) out = `${name}_${n}`;
  taken.add(out.toLowerCase());
  return out;
}

export interface PasteTarget {
  kind: DbKind;
  caps: Capabilities;
  info: DesignInfo | null;
  /** 插入到这个位置，超出时加在最后。 */
  at: number;
}

/** 把剪贴板里的片段加进表结构，返回新的表结构和粘贴出来的行。 */
export function pasteClip(d: TableDef, clip: DesignClip, target: PasteTarget): { def: TableDef; rows: number[] } {
  const same = clip.kind === target.kind;
  const info = target.info;
  /** 目标数据库没有这个选项时清空；还没读到选项时只保留同类数据库的。 */
  const keep = (v: string, list: string[] | undefined) => (!v || (list?.length ? list.includes(v) : same) ? v : "");
  const to = d.name.trim();
  /** 名称里作为一段出现（前后是开头、结尾或非字母数字）的原表名换成目标表名。 */
  const from = clip.table && to && clip.table !== to ? new RegExp(`(^|[^\\p{L}\\p{N}])${clip.table.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}(?=[^\\p{L}\\p{N}]|$)`, "u") : null;
  const retitle = (name: string) => (from ? name.replace(from, (_, lead: string) => lead + to) : name);
  const taken = (names: string[]) => new Set(names.map((n) => n.toLowerCase()));

  const insert = <T>(list: T[], items: T[]) => {
    const at = Math.max(0, Math.min(target.at, list.length));
    return { list: [...list.slice(0, at), ...items, ...list.slice(at)], rows: items.map((_, i) => at + i) };
  };

  switch (clip.part) {
    case "columns": {
      const names = taken(d.columns.map((c) => c.name));
      const renamed = new Map<string, string>();
      let hasAuto = d.columns.some((c) => c.autoIncrement);
      const cols = clip.columns.map((c) => {
        const name = uniqueName(c.name, names);
        renamed.set(c.name, name);
        const auto = c.autoIncrement && !hasAuto;
        hasAuto ||= auto;
        return {
          ...c,
          name,
          orig: "",
          inherited: false,
          always: same && !!c.always,
          autoIncrement: auto,
          charset: target.caps.charset ? keep(c.charset, info?.charsets.map((x) => x.name)) : "",
          collation: keep(c.collation, info?.collations.map((x) => x.name)),
          onUpdate: target.caps.onUpdate ? c.onUpdate : "",
          comment: target.caps.comments ? c.comment : "",
          codec: same ? c.codec : undefined,
          ttl: same ? c.ttl : undefined,
          ephemeral: same ? c.ephemeral : undefined,
        };
      });
      const { list, rows } = insert(d.columns, cols);
      // 主键由表选项里的排序键决定时，不带主键。
      const pk = d.primaryKey.length || info?.mergeTree ? [] : clip.primaryKey.map((n) => renamed.get(n) ?? n);
      return {
        def: { ...d, columns: pk.length ? list.map((c) => (pk.includes(c.name) ? { ...c, notNull: true } : c)) : list, primaryKey: pk.length ? pk : d.primaryKey },
        rows,
      };
    }
    case "indexes": {
      const names = taken(d.indexes.map((x) => x.name));
      const items = clip.indexes.map((x) => {
        const constraint = same && x.constraint;
        const name = uniqueName(retitle(x.name) || (constraint ? "" : `idx_${to || "t"}`), names);
        // 跳数索引的类型带参数，不在列出的几种里也能用；别的数据库的索引没有对应的类型，用 minmax。
        const kind = !info?.mergeTree ? keep(x.kind, info?.indexKinds) : same ? x.kind : "minmax";
        const granularity = info?.mergeTree ? (x.granularity ?? 1) : undefined;
        return { ...x, name, constraint, sql: "", attachTo: "", kind, granularity, method: keep(x.method, info?.indexMethods) };
      });
      const { list, rows } = insert(d.indexes, items);
      return { def: { ...d, indexes: list }, rows };
    }
    case "foreignKeys": {
      const names = taken(d.foreignKeys.map((x) => x.name));
      const rules = info?.fkRules;
      const items = clip.foreignKeys.map((x) => ({ ...x, name: uniqueName(retitle(x.name), names), onUpdate: keep(x.onUpdate, rules), onDelete: keep(x.onDelete, rules) }));
      const { list, rows } = insert(d.foreignKeys, items);
      return { def: { ...d, foreignKeys: list }, rows };
    }
    case "checks": {
      const names = taken(d.checks.map((x) => x.name));
      const items = clip.checks.map((x) => ({ ...x, name: uniqueName(retitle(x.name), names) }));
      const { list, rows } = insert(d.checks, items);
      return { def: { ...d, checks: list }, rows };
    }
  }
}
