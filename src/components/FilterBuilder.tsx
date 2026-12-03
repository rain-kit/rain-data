import { Brackets, Plus, X } from "lucide-react";
import { useState, type ReactNode } from "react";
import { FILTER_OPS, NO_VALUE_OPS, type Condition, type FilterNode, type FilterOp, type Join } from "../lib/filter";
import { useI18n } from "../lib/i18n";
import type { Column } from "../lib/types";
import { Button, ContextMenu, IconButton, Input, Select, type MenuItem } from "./ui";

/** 直接对应 SQL 运算符的显示原样写法，不翻译。 */
const OP_SQL = {
  eq: "=",
  ne: "<>",
  gt: ">",
  ge: ">=",
  lt: "<",
  le: "<=",
  in: "IN",
  notIn: "NOT IN",
  between: "BETWEEN",
  isNull: "IS NULL",
  notNull: "IS NOT NULL",
} satisfies Partial<Record<FilterOp, string>>;
const isSqlOp = (op: FilterOp): op is keyof typeof OP_SQL => op in OP_SQL;

let seq = 0;
export const newCond = (column = "", join: Join = "and"): FilterNode => ({ id: ++seq, type: "cond", join, column, op: "eq", value: "", value2: "" });
const newGroup = (column: string, join: Join = "and"): FilterNode => ({ id: ++seq, type: "group", join, children: [newCond(column)] });

/** 先处理里层再处理本层，对每一层的列表应用 f。 */
const mapLists = (nodes: FilterNode[], f: (list: FilterNode[]) => FilterNode[]): FilterNode[] =>
  f(nodes.map((n) => (n.type === "group" ? { ...n, children: mapLists(n.children, f) } : n)));

interface Props {
  columns: Column[];
  nodes: FilterNode[];
  onChange: (nodes: FilterNode[]) => void;
  /** 在值里按回车时应用。 */
  onApply: () => void;
}

/** 按列筛选，参考 Navicat：每行一个“列 运算符 值”，点加号添加条件，点连接词切换 AND / OR，右键添加括号。 */
export default function FilterBuilder({ columns, nodes, onChange, onApply }: Props) {
  const { t } = useI18n();
  const [menu, setMenu] = useState<{ at: { x: number; y: number }; items: MenuItem[] } | null>(null);
  const first = columns[0]?.name ?? "";
  const colOptions = columns.map((c) => ({ value: c.name, label: c.name }));
  const opOptions = FILTER_OPS.map((op) => ({ value: op, label: isSqlOp(op) ? OP_SQL[op] : t(`filter.op.${op}`) }));

  const edit = (f: (list: FilterNode[]) => FilterNode[]) => onChange(mapLists(nodes, f));
  const update = (id: number, patch: Partial<Condition> | { join: Join }) =>
    edit((list) => list.map((n) => (n.id === id ? ({ ...n, ...patch } as FilterNode) : n)));
  const remove = (id: number) => edit((list) => list.filter((n) => n.id !== id));
  const insertAfter = (id: number, node: FilterNode) => edit((list) => list.flatMap((n) => (n.id === id ? [n, node] : [n])));
  const append = (id: number, node: FilterNode) =>
    edit((list) => list.map((n) => (n.id === id && n.type === "group" ? { ...n, children: [...n.children, node] } : n)));
  const wrap = (id: number) =>
    edit((list) => list.map((n) => (n.id === id ? { id: ++seq, type: "group", join: n.join, children: [{ ...n, join: "and" }] } : n)));
  const unwrap = (id: number) =>
    edit((list) => list.flatMap((n) => (n.id === id && n.type === "group" ? n.children.map((c, i) => (i === 0 ? { ...c, join: n.join } : c)) : [n])));

  const openMenu = (e: React.MouseEvent, items: MenuItem[]) => {
    // 菜单通过 portal 渲染，右键菜单本身时事件也会冒泡到这里。
    if (!e.currentTarget.contains(e.target as Node)) return;
    e.preventDefault();
    e.stopPropagation();
    setMenu({ at: { x: e.clientX, y: e.clientY }, items });
  };
  const condMenu = (n: FilterNode & { type: "cond" }): MenuItem[] => [
    { label: t("filter.add"), icon: <Plus size={14} />, onClick: () => insertAfter(n.id, newCond(n.column)) },
    { label: t("filter.addGroup"), icon: <Brackets size={14} />, onClick: () => insertAfter(n.id, newGroup(n.column)) },
    { label: t("filter.wrap"), onClick: () => wrap(n.id) },
    { label: t("filter.remove"), icon: <X size={14} />, danger: true, divider: true, onClick: () => remove(n.id) },
  ];
  const groupMenu = (n: FilterNode & { type: "group" }): MenuItem[] => [
    { label: t("filter.addInside"), icon: <Plus size={14} />, onClick: () => append(n.id, newCond(first)) },
    { label: t("filter.addGroupInside"), icon: <Brackets size={14} />, onClick: () => append(n.id, newGroup(first)) },
    { label: t("filter.addGroup"), divider: true, onClick: () => insertAfter(n.id, newGroup(first)) },
    { label: t("filter.unwrap"), onClick: () => unwrap(n.id) },
    { label: t("filter.removeGroup"), icon: <X size={14} />, danger: true, divider: true, onClick: () => remove(n.id) },
  ];
  const rootMenu: MenuItem[] = [
    { label: t("filter.add"), icon: <Plus size={14} />, disabled: !columns.length, onClick: () => onChange([...nodes, newCond(first)]) },
    { label: t("filter.addGroup"), icon: <Brackets size={14} />, disabled: !columns.length, onClick: () => onChange([...nodes, newGroup(first)]) },
  ];

  const onKey = (e: React.KeyboardEvent) => {
    if (e.key === "Enter") {
      e.preventDefault();
      onApply();
    }
  };

  const joinCell = (n: FilterNode, i: number) =>
    i === 0 ? (
      <span className="w-12 shrink-0" />
    ) : (
      <Button size="sm" variant="ghost" title={t("filter.toggleJoin")} className="w-12 shrink-0 px-0 font-mono" onClick={() => update(n.id, { join: n.join === "and" ? "or" : "and" })}>
        <span className="text-accent">{n.join.toUpperCase()}</span>
      </Button>
    );

  const condRow = (n: FilterNode & { type: "cond" }) => {
    const noValue = NO_VALUE_OPS.includes(n.op);
    return (
      <>
        <Select className="w-52 shrink-0" value={n.column} options={colOptions} onChange={(column) => update(n.id, { column })} />
        <Select<FilterOp> className="w-36 shrink-0" value={n.op} options={opOptions} onChange={(op) => update(n.id, { op })} />
        {!noValue && (
          <div className="min-w-0 flex-1">
            <Input
              mono
              value={n.value}
              placeholder={n.op === "in" || n.op === "notIn" ? t("filter.listPlaceholder") : t("filter.value")}
              onChange={(e) => update(n.id, { value: e.target.value })}
              onKeyDown={onKey}
            />
          </div>
        )}
        {n.op === "between" && (
          <>
            <span className="font-mono text-xs text-muted">AND</span>
            <div className="min-w-0 flex-1">
              <Input mono value={n.value2} placeholder={t("filter.value")} onChange={(e) => update(n.id, { value2: e.target.value })} onKeyDown={onKey} />
            </div>
          </>
        )}
        {noValue && <span className="flex-1" />}
        <IconButton label={t("filter.remove")} size="sm" onClick={() => remove(n.id)}>
          <X size={14} />
        </IconButton>
        <IconButton label={t("filter.add")} size="sm" onClick={() => insertAfter(n.id, newCond(n.column))}>
          <Plus size={14} />
        </IconButton>
      </>
    );
  };

  const paren = (text: string) => <span className="font-mono text-sm font-semibold text-muted">{text}</span>;

  const renderList = (list: FilterNode[], depth: number): ReactNode[] =>
    list.flatMap((n, i) => {
      const indent = { paddingLeft: depth * 20 };
      if (n.type === "cond")
        return [
          <div key={n.id} className="flex items-center gap-2" style={indent} onContextMenu={(e) => openMenu(e, condMenu(n))}>
            {joinCell(n, i)}
            {condRow(n)}
          </div>,
        ];
      const onMenu = (e: React.MouseEvent) => openMenu(e, groupMenu(n));
      return [
        <div key={n.id} className="flex h-8.5 items-center gap-2" style={indent} onContextMenu={onMenu}>
          {joinCell(n, i)}
          {paren("(")}
          <span className="flex-1" />
          <IconButton label={t("filter.removeGroup")} size="sm" onClick={() => remove(n.id)}>
            <X size={14} />
          </IconButton>
          <IconButton label={t("filter.addInside")} size="sm" onClick={() => append(n.id, newCond(first))}>
            <Plus size={14} />
          </IconButton>
        </div>,
        ...renderList(n.children, depth + 1),
        <div key={`${n.id})`} className="flex h-5 items-center gap-2" style={indent} onContextMenu={onMenu}>
          <span className="w-12 shrink-0" />
          {paren(")")}
        </div>,
      ];
    });

  return (
    <div className="flex flex-col gap-1.5" onContextMenu={(e) => openMenu(e, rootMenu)}>
      {nodes.length ? (
        renderList(nodes, 0)
      ) : (
        <div className="flex h-8.5 items-center">
          <Button size="sm" variant="ghost" icon={<Plus size={14} />} disabled={!columns.length} onClick={() => onChange([newCond(first)])}>
            {t("filter.add")}
          </Button>
        </div>
      )}
      <ContextMenu at={menu?.at ?? null} items={menu?.items ?? []} onClose={() => setMenu(null)} />
    </div>
  );
}
