import type { ConnView } from "./types";

const KEY = "conn.groups";
const ORDER_KEY = "conn.groupOrder";

function loadList(key: string): string[] {
  try {
    const v = JSON.parse(localStorage.getItem(key) ?? "[]") as unknown;
    if (!Array.isArray(v)) return [];
    return v.filter((x): x is string => typeof x === "string" && x.trim().length > 0);
  } catch {
    return [];
  }
}

/** 用户显式新建、还没有连接的分组。有连接的分组记在连接自己的 group 字段上。 */
export const loadGroups = () => loadList(KEY);

export function saveGroups(groups: string[]) {
  localStorage.setItem(KEY, JSON.stringify(groups));
}

/** 拖动排好的分组顺序；不在里面的分组排在后面，按原来的先后。 */
export const loadGroupOrder = () => loadList(ORDER_KEY);

export function saveGroupOrder(order: string[]) {
  localStorage.setItem(ORDER_KEY, JSON.stringify(order));
}

/** 全部分组的先后：按拖动排好的顺序，没排过的在后面，先是显式新建的，再按其中第一个连接出现的位置。 */
export function sortGroups(conns: ConnView[], stored: string[], order: string[]): string[] {
  const out = [...stored];
  for (const c of conns) if (c.group && !out.includes(c.group)) out.push(c.group);
  const rank = new Map(order.map((g, i) => [g, i]));
  return out.sort((a, b) => (rank.get(a) ?? order.length) - (rank.get(b) ?? order.length));
}

/** 按对象树里的顺序排好连接：分组按拖动排好的顺序，组内保持原来的先后，未分组的在最后。 */
export function connsByGroup(conns: ConnView[]): ConnView[] {
  const groups = sortGroups(conns, loadGroups(), loadGroupOrder());
  const rank = (c: ConnView) => {
    const i = c.group ? groups.indexOf(c.group) : -1;
    return i < 0 ? groups.length : i;
  };
  return conns.map((c, i) => ({ c, i, r: rank(c) })).sort((a, b) => a.r - b.r || a.i - b.i).map((x) => x.c);
}

/** 按连接的数据库分组排好：分组在前，组内保持 databases 的先后，未分组的（group 为空）在最后。 */
export function dbsByGroup(conn: ConnView, databases: string[]): { name: string; group: string }[] {
  const groups = conn.dbGroups ?? [];
  const groupOf = new Map<string, string>();
  for (const g of groups) for (const d of g.databases ?? []) groupOf.set(d, g.name);
  return [
    ...groups.flatMap((g) => databases.filter((d) => groupOf.get(d) === g.name).map((name) => ({ name, group: g.name }))),
    ...databases.filter((d) => !groupOf.has(d)).map((name) => ({ name, group: "" })),
  ];
}
