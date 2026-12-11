import { forwardRef, useState } from "react";
import type { SortKey } from "../lib/search";
import type { Cell, Column } from "../lib/types";
import type { MenuItem } from "./ui";
import ResultGrid, { type GridEdit, type GridHandle, type GridLayout } from "./ResultGrid";

const layoutKey = (connId: string, index: string) => `search.grid.${connId}.${index}`;

function loadLayout(key: string): GridLayout | null {
  try {
    const v = JSON.parse(localStorage.getItem(key) ?? "null") as GridLayout | null;
    return v && typeof v.sig === "string" && Array.isArray(v.hidden) ? v : null;
  } catch {
    return null;
  }
}

/** 文档表格：列和行由 docGrid 算出（_id、有分数时的 _score，加上 _source 的顶层字段）；隐藏和冻结的列按「连接 + 索引」记住。 */
const DocGrid = forwardRef<
  GridHandle,
  {
    connId: string;
    index: string;
    columns: Column[];
    rows: Cell[][];
    rowOffset: number;
    sort: SortKey[];
    onSort: (column: string, desc: boolean | null) => void;
    /** 不能编辑时双击打开详情。 */
    onActivate: (r: number) => void;
    cellMenu: (r: number) => MenuItem[];
    onRefresh: () => void;
    refreshing: boolean;
    /** 传入时可以就地编辑字段。 */
    edit?: GridEdit;
    /** _id 列需要注意的问题，列头显示为黄色，鼠标移上去显示。 */
    idWarning?: string;
    /** 选中的单元格内容比列宽长很多时为 true。 */
    onLongCell?: (long: boolean) => void;
  }
>(function DocGrid({ connId, index, columns, rows, rowOffset, sort, onSort, onActivate, cellMenu, onRefresh, refreshing, edit, idWarning, onLongCell }, ref) {
  const key = layoutKey(connId, index);
  const [layout, setLayout] = useState(() => loadLayout(key));
  return (
    <ResultGrid
      ref={ref}
      columns={columns}
      rows={rows}
      rowOffset={rowOffset}
      sort={sort.map((s) => ({ column: s.column ?? s.field, desc: s.desc }))}
      onSort={onSort}
      onActivate={onActivate}
      cellMenu={(r) => cellMenu(r)}
      edit={edit}
      columnWarning={(i) => (columns[i]?.name === "_id" ? idWarning : undefined)}
      layout={layout}
      onLayoutChange={(l) => {
        setLayout(l);
        localStorage.setItem(key, JSON.stringify(l));
      }}
      onRefresh={onRefresh}
      refreshing={refreshing}
      onLongCell={onLongCell}
    />
  );
});

export default DocGrid;
