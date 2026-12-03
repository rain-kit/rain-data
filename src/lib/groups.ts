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
