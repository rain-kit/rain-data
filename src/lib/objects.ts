import type { DbObject, ObjectKind, ObjRef } from "./types";

/** 对象树里分类的顺序。 */
export const OBJECT_KINDS: ObjectKind[] = ["table", "view", "materializedView", "function", "procedure", "trigger", "event", "sequence"];

/** 能像表一样查询数据的对象。 */
export const isRelation = (kind: ObjectKind) => kind === "table" || kind === "view" || kind === "materializedView";

export const objRef = (o: DbObject): ObjRef => ({ kind: o.kind, name: o.name, table: o.table, args: o.args });

/** 区分同名对象：PostgreSQL 的重载函数、不同表上的同名触发器。 */
export const objId = (o: ObjRef) => [o.kind, o.name, o.table ?? "", o.args ?? ""].join("\u0000");

/** 有重载参数时带上参数，如 f_add(a integer, b integer)。 */
export const objLabel = (o: ObjRef) => (o.args ? `${o.name}(${o.args})` : o.name);
