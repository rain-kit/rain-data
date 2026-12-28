import type { Capabilities, DbObject, ObjectKind, ObjRef } from "./types";

/** 对象树里分类的顺序。 */
export const OBJECT_KINDS: ObjectKind[] = [
  "table",
  "view",
  "materializedView",
  "dictionary",
  "function",
  "procedure",
  "package",
  "type",
  "trigger",
  "event",
  "sequence",
  "synonym",
];

/** 只有部分数据库有的对象种类，这种数据库没有时不列出来供选择。 */
export const kindSupported = (caps: Capabilities | undefined, kind: ObjectKind) =>
  kind === "package" ? !!caps?.packages : kind === "type" ? !!caps?.types : kind === "synonym" ? !!caps?.synonyms : kind === "dictionary" ? !!caps?.mutations : true;

/** 能像表一样查询数据的对象。 */
export const isRelation = (kind: ObjectKind) => kind === "table" || kind === "view" || kind === "materializedView" || kind === "dictionary";

export const objRef = (o: DbObject): ObjRef => ({ kind: o.kind, name: o.name, table: o.table, args: o.args });

/** 公有同义词，不属于任何模式。 */
export const isPublicSynonym = (o: ObjRef) => o.kind === "synonym" && o.args === "PUBLIC";

/** 区分同名对象：PostgreSQL 的重载函数、不同表上的同名触发器，和私有同义词同名的公有同义词。 */
export const objId = (o: ObjRef) => [o.kind, o.name, o.table ?? "", o.args ?? ""].join("\u0000");

/** 有重载参数时带上参数，如 f_add(a integer, b integer)。 */
export const objLabel = (o: ObjRef) => (o.args && o.kind !== "synonym" ? `${o.name}(${o.args})` : o.name);
