import { forwardRef, useState } from "react";
import type { SortKey } from "../lib/search";
import type { Cell, Column } from "../lib/types";
import type { FindHit } from "./FindBar";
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

/** 文档表格隐藏和冻结的列，按「连接 + 索引」记住。 */
export function useDocLayout(connId: string, index: string) {
  const key = layoutKey(connId, index);
  const [layout, setLayout] = useState(() => loadLayout(key));
  const save = (l: GridLayout) => {
    setLayout(l);
    localStorage.setItem(key, JSON.stringify(l));
  };
  return [layout, save] as const;
}

/** 文档表格：列和行由 docGrid 算出（_id、有分数时的 _score，加上 _source 的顶层字段）。 */
const DocGrid = forwardRef<
  GridHandle,
  {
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
    layout: GridLayout | null;
    onLayoutChange: (l: GridLayout) => void;
    findHits?: FindHit[];
    findCurrent?: FindHit | null;
  }
>(function DocGrid(
  { columns, rows, rowOffset, sort, onSort, onActivate, cellMenu, onRefresh, refreshing, edit, idWarning, onLongCell, layout, onLayoutChange, findHits, findCurrent },
  ref,
) {
  return (
    <ResultGrid
      ref={ref}
      selectionStats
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
      onLayoutChange={onLayoutChange}
      onRefresh={onRefresh}
      refreshing={refreshing}
      onLongCell={onLongCell}
      findHits={findHits}
      findCurrent={findCurrent}
    />
  );
});

export default DocGrid;
