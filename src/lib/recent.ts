/** 最近打开或保存的 SQL 文件，快速打开里列出。记住当时所在的连接和数据库，打开时用。 */
export interface RecentFile {
  path: string;
  connId: string;
  database: string;
  /** 最后一次打开或保存的时间（毫秒）。 */
  at: number;
}

const STORE = "workbench.recentFiles";
const MAX = 50;

export function recentFiles(): RecentFile[] {
  try {
    const v = JSON.parse(localStorage.getItem(STORE) ?? "[]");
    return Array.isArray(v) ? v.filter((x) => x && typeof x.path === "string" && typeof x.connId === "string") : [];
  } catch {
    return [];
  }
}

const save = (list: RecentFile[]) => localStorage.setItem(STORE, JSON.stringify(list.slice(0, MAX)));

/** 记到最前面，同一路径只保留一条。 */
export function addRecentFile(f: Omit<RecentFile, "at">) {
  save([{ ...f, at: Date.now() }, ...recentFiles().filter((x) => x.path !== f.path)]);
}

export function removeRecentFile(path: string) {
  save(recentFiles().filter((x) => x.path !== path));
}
