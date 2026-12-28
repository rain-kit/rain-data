import { ArrowDown, ArrowUp, ArrowUpDown, Check, Filter, Minimize2, Minus, Plus, RefreshCw, RotateCcw, X } from "lucide-react";
import { useRef, useState, type ReactNode } from "react";
import {
  DATE_RANGES,
  dateKind,
  isDateRange,
  newCond,
  newGroup,
  newSort,
  nextRuleId,
  NO_VALUE_OPS,
  opsFor,
  SEARCH_ONLY_OPS,
  TWO_VALUE_OPS,
  type Condition,
  type DateKind,
  type FilterNode,
  type FilterOp,
  type Join,
  type SortRule,
} from "../lib/filter";
import { sqlDateText } from "../lib/format";
import { useI18n } from "../lib/i18n";
import type { Column, ColumnChoice, DbKind } from "../lib/types";
import { MultiSelect } from "./ChoiceList";
import DatePick from "./DatePick";
import { Button, ContextMenu, cx, IconButton, Input, Select, type MenuItem } from "./ui";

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
  notBetween: "NOT BETWEEN",
  isNull: "IS NULL",
  notNull: "IS NOT NULL",
} satisfies Partial<Record<FilterOp, string>>;
const isSqlOp = (op: FilterOp): op is keyof typeof OP_SQL => op in OP_SQL;
/** 有翻译的 SQL 运算符；搜索引擎才有的运算符由调用方给出名称。 */
type NamedOp = Exclude<FilterOp, keyof typeof OP_SQL | (typeof SEARCH_ONLY_OPS)[number]>;

/** 日期时间列上可以用选择器填值的运算符。 */
const DATE_OPS: FilterOp[] = ["eq", "ne", "gt", "ge", "lt", "le", "between", "notBetween"];
const DATE_FORMAT: Record<DateKind, string> = { date: "YYYY-MM-DD", datetime: "YYYY-MM-DD HH:MM:SS", time: "HH:MM:SS" };
/** 日期范围下拉框里「自定义」的值；选中后 value、value2 换成起止日期。 */
const CUSTOM_RANGE = "custom";

/** 括号加号图标 ()+，对应添加括号条件组。 */
function ParenPlusIcon({ className }: { className?: string }) {
  return (
    <svg width="16" height="13" viewBox="0 0 16 13" fill="none" className={className} aria-hidden>
      <path d="M3.6 1.5C2 3.2 2 9.8 3.6 11.5M7.4 1.5C9 3.2 9 9.8 7.4 11.5" stroke="currentColor" strokeWidth="1.45" strokeLinecap="round" />
      <path d="M12.8 4.2V8.8M10.5 6.5H15.1" stroke="currentColor" strokeWidth="1.45" strokeLinecap="round" />
    </svg>
  );
}

/** 准则启用/停用勾选框。 */
function RuleCheck({ checked, label, onChange }: { checked: boolean; label: string; onChange: (v: boolean) => void }) {
  return (
    <button
      type="button"
      role="checkbox"
      aria-checked={checked}
      title={label}
      aria-label={label}
      onClick={() => onChange(!checked)}
      className={cx(
        "flex size-4 shrink-0 items-center justify-center rounded-[4px] border transition-colors focus-visible:outline-2 focus-visible:outline-accent/60",
        checked ? "border-accent bg-accent text-white" : "border-muted/50 bg-surface hover:border-accent/70",
      )}
    >
      {checked && <Check size={11} strokeWidth={3} />}
    </button>
  );
}

/** 筛选、排序栏标题和空状态里的线框加号按钮。 */
function AddBadgeButton({
  label,
  disabled,
  onClick,
  children,
}: {
  label: string;
  disabled?: boolean;
  onClick: () => void;
  children: ReactNode;
}) {
  return (
    <button
      type="button"
      title={label}
      aria-label={label}
      disabled={disabled}
      onClick={onClick}
      className="inline-flex h-6 min-w-6.5 shrink-0 items-center justify-center rounded-md border border-accent/45 bg-surface px-1.5 text-accent shadow-2xs transition-colors hover:border-accent hover:bg-accent hover:text-white disabled:pointer-events-none disabled:opacity-40"
    >
      {children}
    </button>
  );
}

/** 先处理里层再处理本层，对每一层的列表应用 f。 */
const mapLists = (nodes: FilterNode[], f: (list: FilterNode[]) => FilterNode[]): FilterNode[] =>
  f(nodes.map((n) => (n.type === "group" ? { ...n, children: mapLists(n.children, f) } : n)));

interface Props {
  /** 不传时按通用的 SQL 类型判断列能用的运算符。 */
  dbKind?: DbKind;
  columns: Column[];
  /** 枚举、SET、布尔列的固定选项，按列名查找；有选项的列用下拉框填值。 */
  choices?: Map<string, ColumnChoice>;
  sqlMode: boolean;
  onSqlModeChange: (sqlMode: boolean) => void;
  nodes: FilterNode[];
  onNodesChange: (nodes: FilterNode[]) => void;
  rawFilter: string;
  onRawFilterChange: (value: string) => void;
  sorts: SortRule[];
  onSortsChange: (sorts: SortRule[]) => void;
  previewOrder: string;
  unapplied: boolean;
  canClear: boolean;
  onApply: () => void;
  onClear: () => void;
  /** 重新加载当前数据；显示在“应用筛选 & 排序”右侧。 */
  onRefresh?: () => void;
  /** 正在加载时禁用刷新并转动图标。 */
  refreshing?: boolean;
  /** 底部操作栏最右边的按钮（例如导出）。 */
  actions?: ReactNode;
  /** 列能用的运算符，第一个是默认的；不传时按 SQL 的列类型。 */
  opsOf?: (column: string) => FilterOp[];
  /** 运算符的名称；不传或返回 undefined 时用 SQL 的写法。 */
  opLabel?: (op: FilterOp) => string | undefined;
  /** 文本模式的名称和编辑器；不传时是 WHERE 后面的 SQL。 */
  textMode?: { label: string; editor: ReactNode };
  /** 第一个条件前面的字样。 */
  lead?: string;
  /** 可以排序的列；不传时和筛选的列相同。 */
  sortColumns?: Column[];
  /** 排序预览前面的字样。 */
  orderLabel?: string;
  /** 列在下拉框里显示的名称；不传或返回 undefined 时显示列名。 */
  columnLabel?: (column: string) => string | undefined;
  /** 值输入框的提示文字；不传或返回 undefined 时按运算符和列类型。 */
  valuePlaceholder?: (column: string) => string | undefined;
}

/** 筛选与排序面板（表数据和搜索引擎的文档共用）：支持可视化 / 文本切换、条件与括号组勾选、多列排序及排序预览。 */
export default function FilterBuilder({
  dbKind,
  columns,
  choices,
  sqlMode,
  onSqlModeChange,
  nodes,
  onNodesChange,
  rawFilter,
  onRawFilterChange,
  sorts,
  onSortsChange,
  previewOrder,
  unapplied,
  canClear,
  onApply,
  onClear,
  onRefresh,
  refreshing,
  actions,
  opsOf: customOps,
  opLabel,
  textMode,
  lead = "WHERE",
  sortColumns = columns,
  orderLabel = "ORDER BY",
  columnLabel,
  valuePlaceholder,
}: Props) {
  const { t } = useI18n();
  const [menu, setMenu] = useState<{ at: { x: number; y: number }; items: MenuItem[] } | null>(null);
  /** 新添加的条件 ID，渲染时自动把焦点放到它的值输入框上。 */
  const focusId = useRef<number | null>(null);

  const first = columns[0]?.name ?? "";
  const colOptions = columns.map((c) => ({ value: c.name, label: columnLabel?.(c.name) ?? c.name }));
  const colSearch = columns.length > 8 ? t("grid.columnsSearch") : undefined;
  const sortOptions = sortColumns.map((c) => ({ value: c.name, label: c.name }));
  const sortSearch = sortColumns.length > 8 ? t("grid.columnsSearch") : undefined;
  const colOf = (column: string) => columns.find((c) => c.name === column);
  const typeOf = (column: string) => colOf(column)?.typeName ?? "";
  const opsOf = (column: string) => {
    if (customOps) return customOps(column);
    const col = colOf(column);
    return col ? opsFor(col.typeName, col.numeric, choices?.get(column), dbKind) : opsFor("", false, undefined, dbKind);
  };
  const labelOf = (op: FilterOp) => opLabel?.(op) ?? (isSqlOp(op) ? OP_SQL[op] : t(`filter.op.${op as NamedOp}`));
  const opOptions = (column: string) => opsOf(column).map((op) => ({ value: op, label: labelOf(op) }));
  /** 新条件默认用“等于”，这一列没有时用它的第一个运算符。 */
  const defaultOp = (column: string): FilterOp => {
    const ops = opsOf(column);
    return ops.includes("eq") || !ops.length ? "eq" : ops[0];
  };

  // ---------- 筛选准则编辑 ----------

  const edit = (f: (list: FilterNode[]) => FilterNode[]) => onNodesChange(mapLists(nodes, f));
  const update = (id: number, patch: Partial<Condition> | { join?: Join; enabled?: boolean }) =>
    edit((list) => list.map((n) => (n.id === id ? ({ ...n, ...patch } as FilterNode) : n)));
  /** 换列后当前运算符不能用时改成这一列的第一个运算符。 */
  const changeColumn = (n: FilterNode & { type: "cond" }, column: string) => {
    const ops = opsOf(column);
    if (ops.includes(n.op)) update(n.id, { column });
    else changeOp({ ...n, column }, ops[0]);
  };
  /** 切换到日期范围时默认选今天；从日期范围切走时清掉预设名。 */
  const changeOp = (n: FilterNode & { type: "cond" }, op: FilterOp) => {
    if (op === "dateRange" && n.op !== "dateRange") update(n.id, { column: n.column, op, value: "today", value2: "" });
    else if (op !== "dateRange" && n.op === "dateRange") update(n.id, { column: n.column, op, value: isDateRange(n.value) ? "" : n.value, value2: isDateRange(n.value) ? "" : n.value2 });
    else update(n.id, { column: n.column, op });
  };
  const remove = (id: number) => edit((list) => list.filter((n) => n.id !== id));

  const createCond = (column = first) => {
    const c = newCond(column, "and", defaultOp(column));
    focusId.current = c.id;
    return c;
  };
  const createGroup = (column = first) => {
    const g = newGroup(column, "and", defaultOp(column));
    if (g.type === "group" && g.children[0]) focusId.current = g.children[0].id;
    return g;
  };

  const appendRoot = (node: FilterNode) => onNodesChange([...nodes, node]);
  const insertAfter = (id: number, node: FilterNode) => edit((list) => list.flatMap((n) => (n.id === id ? [n, node] : [n])));
  const appendInside = (id: number, node: FilterNode) =>
    edit((list) => list.map((n) => (n.id === id && n.type === "group" ? { ...n, children: [...n.children, node] } : n)));
  const wrap = (id: number) =>
    edit((list) =>
      list.map((n) =>
        n.id === id ? { id: nextRuleId(), type: "group", enabled: true, join: n.join, children: [{ ...n, join: "and" }] } : n,
      ),
    );
  const unwrap = (id: number) =>
    edit((list) =>
      list.flatMap((n) =>
        n.id === id && n.type === "group" ? n.children.map((c, i) => (i === 0 ? { ...c, join: n.join } : c)) : [n],
      ),
    );

  // ---------- 排序准则编辑 ----------

  /** 新增排序时优先挑一个还没在排序列表里的列。 */
  const nextSortCol = () => {
    const used = new Set(sorts.map((s) => s.column));
    return sortColumns.find((c) => !used.has(c.name))?.name ?? sortColumns[0]?.name ?? "";
  };
  const appendSort = () => sortColumns.length && onSortsChange([...sorts, newSort(nextSortCol())]);
  const insertSortAfter = (id: number) =>
    sortColumns.length && onSortsChange(sorts.flatMap((s) => (s.id === id ? [s, newSort(nextSortCol())] : [s])));
  const updateSort = (id: number, patch: Partial<SortRule>) =>
    onSortsChange(sorts.map((s) => (s.id === id ? { ...s, ...patch } : s)));
  const removeSort = (id: number) => onSortsChange(sorts.filter((s) => s.id !== id));
  const moveSort = (index: number, delta: -1 | 1) => {
    const target = index + delta;
    if (target < 0 || target >= sorts.length) return;
    const next = [...sorts];
    [next[index], next[target]] = [next[target], next[index]];
    onSortsChange(next);
  };

  // ---------- 右键菜单 ----------

  /** 每个右键菜单最后都有“清空全部”。 */
  const openMenu = (e: React.MouseEvent, items: MenuItem[]) => {
    // 菜单通过 portal 渲染，右键菜单本身时事件也会冒泡到这里。
    if (!e.currentTarget.contains(e.target as Node)) return;
    e.preventDefault();
    e.stopPropagation();
    const clear: MenuItem = { label: t("filter.clearEverything"), icon: <RotateCcw size={14} />, danger: true, disabled: !canClear, onClick: onClear };
    setMenu({ at: { x: e.clientX, y: e.clientY }, items: items.length ? [...items, { ...clear, divider: true }] : [clear] });
  };
  const condMenu = (n: FilterNode & { type: "cond" }): MenuItem[] => [
    { label: t("filter.add"), icon: <Plus size={14} />, onClick: () => insertAfter(n.id, createCond(n.column)) },
    { label: t("filter.addGroup"), icon: <ParenPlusIcon />, onClick: () => insertAfter(n.id, createGroup(n.column)) },
    { label: t("filter.wrap"), onClick: () => wrap(n.id) },
    { label: t("filter.remove"), icon: <X size={14} />, danger: true, divider: true, onClick: () => remove(n.id) },
  ];
  const groupMenu = (n: FilterNode & { type: "group" }): MenuItem[] => [
    { label: t("filter.addInside"), icon: <Plus size={14} />, onClick: () => appendInside(n.id, createCond(first)) },
    { label: t("filter.addGroupInside"), icon: <ParenPlusIcon />, onClick: () => appendInside(n.id, createGroup(first)) },
    { label: t("filter.addGroup"), divider: true, onClick: () => insertAfter(n.id, createGroup(first)) },
    { label: t("filter.unwrap"), disabled: !n.children.length, onClick: () => unwrap(n.id) },
    { label: t("filter.removeGroup"), icon: <X size={14} />, danger: true, divider: true, onClick: () => remove(n.id) },
  ];
  const rootMenu: MenuItem[] = [
    { label: t("filter.add"), icon: <Plus size={14} />, disabled: !columns.length, onClick: () => appendRoot(createCond()) },
    { label: t("filter.addGroup"), icon: <ParenPlusIcon />, disabled: !columns.length, onClick: () => appendRoot(createGroup()) },
  ];

  const onValueKey = (e: React.KeyboardEvent) => {
    if (e.key === "Enter") {
      e.preventDefault();
      onApply();
    }
  };

  const joinSlot = (n: FilterNode, i: number, depth: number) => {
    const width = depth > 0 ? "w-11" : "w-12";
    if (i === 0) {
      return depth === 0 ? (
        <span className={cx(width, "flex shrink-0 justify-center font-mono text-[11px] font-semibold text-muted/75")}>{lead}</span>
      ) : (
        <span className={cx(width, "shrink-0")} />
      );
    }
    const isOr = n.join === "or";
    return (
      <button
        type="button"
        title={t("filter.toggleJoin")}
        onClick={() => update(n.id, { join: isOr ? "and" : "or" })}
        className={cx(
          width,
          "inline-flex h-6 shrink-0 items-center justify-center rounded-md font-mono text-[11px] font-semibold transition-colors",
          isOr
            ? "bg-amber-500/14 text-amber-600 hover:bg-amber-500/24 dark:text-amber-400"
            : "bg-accent/10 text-accent hover:bg-accent/20",
        )}
      >
        {n.join.toUpperCase()}
      </button>
    );
  };

  /** 自定义日期范围的一端：文本框加日历按钮。 */
  const dateInput = (value: string, set: (v: string) => void) => (
    <Input
      mono
      className="h-7.5 rounded-md text-[13px]"
      value={value}
      placeholder={DATE_FORMAT.date}
      onChange={(e) => set(e.target.value)}
      onKeyDown={onValueKey}
      suffix={<DatePick kind="date" label={t("filter.pickDate")} onPick={set} />}
    />
  );

  /** 日期范围：预设下拉框，选「自定义」时再显示起止日期。 */
  const rangeInput = (n: FilterNode & { type: "cond" }) => {
    const preset = isDateRange(n.value) ? n.value : CUSTOM_RANGE;
    const today = sqlDateText(new Date(), "date");
    return (
      <div className="flex min-w-0 items-center gap-1.5">
        <span className="w-36 shrink-0" title={t("filter.rangeTzHint")}>
          <Select
            size="sm"
            value={preset}
            options={[...DATE_RANGES.map((r) => ({ value: r, label: t(`filter.range.${r}`) })), { value: CUSTOM_RANGE, label: t("filter.range.custom") }]}
            onChange={(v) => {
              if (v !== CUSTOM_RANGE) update(n.id, { value: v, value2: "" });
              else if (preset !== CUSTOM_RANGE) update(n.id, { value: today, value2: today });
            }}
          />
        </span>
        {preset === CUSTOM_RANGE && (
          <>
            <div className="min-w-24 flex-1">{dateInput(n.value, (value) => update(n.id, { value }))}</div>
            <span className="shrink-0 text-muted">~</span>
            <div className="min-w-24 flex-1">{dateInput(n.value2, (value2) => update(n.id, { value2 }))}</div>
          </>
        )}
      </div>
    );
  };

  /** 枚举、布尔、SET 列的值：单选或多选下拉框；返回 null 时用文本框。 */
  const choiceInput = (n: FilterNode & { type: "cond" }, value: string, set: (v: string) => void): ReactNode => {
    const choice = choices?.get(n.column);
    if (!choice) return null;
    const isSet = choice.kind === "set";
    // SET 的等于、不等于是一组成员；枚举、布尔的在列表中、不在列表中是几个值。
    const multi = isSet ? n.op === "eq" || n.op === "ne" : n.op === "in" || n.op === "notIn";
    if (multi) {
      const picked = value.split(",").map((s) => s.trim()).filter(Boolean);
      return <MultiSelect options={choice.options} value={picked} placeholder={t("filter.pickValues")} onChange={(v) => set(v.join(isSet ? "," : ", "))} />;
    }
    if (!["eq", "ne", "contains", "notContains"].includes(n.op)) return null;
    const known = value === "" || choice.options.includes(value);
    return (
      <Select
        size="sm"
        value={value}
        searchPlaceholder={choice.options.length > 8 ? t("choice.search") : undefined}
        emptyText={t("choice.none")}
        options={[
          { value: "", label: t("filter.pickValue") },
          ...(known ? [] : [{ value, label: value }]),
          ...choice.options.map((o, i) => ({ value: o, label: o, sub: choice.kind === "bool" ? (i === 0 ? "true" : "false") : undefined })),
        ]}
        onChange={set}
      />
    );
  };

  /** 日期时间列比较大小时值旁边显示选择器；second 是 BETWEEN / NOT BETWEEN 的上限。 */
  const valueInput = (n: FilterNode & { type: "cond" }, second: boolean) => {
    if (n.op === "dateRange") return rangeInput(n);
    const set = (v: string) => update(n.id, second ? { value2: v } : { value: v });
    const choice = choiceInput(n, second ? n.value2 : n.value, set);
    if (choice) return choice;
    const kind = DATE_OPS.includes(n.op) ? dateKind(typeOf(n.column), dbKind) : null;
    return (
      <Input
        ref={
          second
            ? undefined
            : (el) => {
                if (el && focusId.current === n.id) {
                  focusId.current = null;
                  el.focus();
                }
              }
        }
        mono
        className="h-7.5 rounded-md text-[13px]"
        value={second ? n.value2 : n.value}
        placeholder={
          valuePlaceholder?.(n.column) ??
          (kind ? DATE_FORMAT[kind] : n.op === "in" || n.op === "notIn" ? t("filter.listPlaceholder") : t("filter.value"))
        }
        onChange={(e) => set(e.target.value)}
        onKeyDown={onValueKey}
        suffix={
          kind && (
            <DatePick
              kind={kind}
              label={t(kind === "time" ? "filter.pickTime" : "filter.pickDate")}
              onPick={set}
            />
          )
        }
      />
    );
  };

  const renderList = (list: FilterNode[], depth: number): ReactNode[] =>
    list.map((n, i) => {
      if (n.type === "cond") {
        const noValue = NO_VALUE_OPS.includes(n.op);
        const twoValues = TWO_VALUE_OPS.includes(n.op);
        return (
          <div
            key={n.id}
            onContextMenu={(e) => openMenu(e, condMenu(n))}
            className={cx(
              "flex items-center gap-1.5 rounded-md px-1 py-0.5 transition-colors hover:bg-subtle/60",
              !n.enabled && "opacity-55",
            )}
          >
            <RuleCheck checked={n.enabled} label={t("filter.toggleRule")} onChange={(enabled) => update(n.id, { enabled })} />
            {joinSlot(n, i, depth)}
            <Select
              size="sm"
              className="w-44 shrink-0"
              value={n.column}
              options={colOptions}
              searchPlaceholder={colSearch}
              emptyText={t("grid.columnsNone")}
              onChange={(column) => changeColumn(n, column)}
            />
            <Select<FilterOp>
              size="sm"
              className="w-34 shrink-0"
              value={n.op}
              options={opOptions(n.column)}
              onChange={(op) => changeOp(n, op)}
            />
            {!noValue && <div className="min-w-24 flex-1">{valueInput(n, false)}</div>}
            {twoValues && (
              <>
                <span className="shrink-0 font-mono text-[11px] font-semibold text-muted">AND</span>
                <div className="min-w-24 flex-1">{valueInput(n, true)}</div>
              </>
            )}
            {noValue && <span className="flex-1" />}
            <div className="flex shrink-0 items-center gap-0.5">
              <IconButton label={t("filter.add")} size="sm" className="size-6.5" onClick={() => insertAfter(n.id, createCond(n.column))}>
                <Plus size={13.5} />
              </IconButton>
              <IconButton label={t("filter.addGroup")} size="sm" className="size-6.5" onClick={() => insertAfter(n.id, createGroup(n.column))}>
                <ParenPlusIcon />
              </IconButton>
              <IconButton label={t("filter.remove")} size="sm" tone="danger" className="size-6.5" onClick={() => remove(n.id)}>
                <Minus size={13.5} />
              </IconButton>
            </div>
          </div>
        );
      }

      return (
        <div
          key={n.id}
          onContextMenu={(e) => openMenu(e, groupMenu(n))}
          className={cx("flex items-start gap-1.5 px-1 py-0.5", !n.enabled && "opacity-55")}
        >
          <div className="flex h-7.5 shrink-0 items-center gap-1.5">
            <RuleCheck checked={n.enabled} label={t("filter.toggleRule")} onChange={(enabled) => update(n.id, { enabled })} />
            {joinSlot(n, i, depth)}
          </div>
          <div className="min-w-0 flex-1 rounded-lg border border-accent/25 bg-accent/[0.03] px-2.5 py-1.5 dark:border-accent/30 dark:bg-accent/[0.05]">
            <div className="flex items-center gap-1.5">
              <span className="inline-flex h-5 items-center rounded bg-accent/12 px-1.5 font-mono text-xs font-bold text-accent">(</span>
              {!n.children.length && (
                <button
                  type="button"
                  disabled={!columns.length}
                  onClick={() => appendInside(n.id, createCond())}
                  className="text-xs text-muted transition-colors hover:text-ink disabled:pointer-events-none"
                >
                  {t("filter.emptyHint")}
                </button>
              )}
              <span className="flex-1" />
              <IconButton
                label={t("filter.addInside")}
                size="sm"
                className="size-6"
                disabled={!columns.length}
                onClick={() => appendInside(n.id, createCond())}
              >
                <Plus size={13} />
              </IconButton>
              <IconButton
                label={t("filter.addGroupInside")}
                size="sm"
                className="size-6"
                disabled={!columns.length}
                onClick={() => appendInside(n.id, createGroup())}
              >
                <ParenPlusIcon />
              </IconButton>
              {n.children.length > 0 && (
                <IconButton label={t("filter.unwrap")} size="sm" className="size-6" onClick={() => unwrap(n.id)}>
                  <Minimize2 size={12.5} />
                </IconButton>
              )}
              <IconButton label={t("filter.removeGroup")} size="sm" tone="danger" className="size-6" onClick={() => remove(n.id)}>
                <Minus size={13} />
              </IconButton>
            </div>
            {n.children.length > 0 && (
              <div className="my-1 flex flex-col gap-1 border-l-2 border-accent/25 pl-2">{renderList(n.children, depth + 1)}</div>
            )}
            <div className="flex items-center">
              <span className="inline-flex h-4.5 items-center rounded bg-accent/12 px-1.5 font-mono text-xs font-bold text-accent">)</span>
            </div>
          </div>
        </div>
      );
    });

  return (
    <div
      className="flex shrink-0 flex-col border-b border-line bg-canvas/65 dark:bg-subtle/20"
      onKeyDown={(e) => {
        if ((e.ctrlKey || e.metaKey) && e.key === "Enter") {
          e.preventDefault();
          onApply();
        }
      }}
    >
      <div className="max-h-[42vh] overflow-y-auto" onContextMenu={(e) => !(e.target as HTMLElement).closest("input, textarea") && openMenu(e, [])}>
        {/* 筛选区 */}
        <div className="px-3 pt-2 pb-2" onContextMenu={!sqlMode ? (e) => openMenu(e, rootMenu) : undefined}>
          <div className="mb-1.5 flex items-center justify-between gap-3">
            <div className="flex items-center gap-1.5">
              <Filter size={13} className="text-accent" />
              <span className="text-xs font-semibold text-ink">{t("filter.title")}</span>
              {!sqlMode && nodes.length > 0 && (
                <div className="ml-1 flex items-center gap-1">
                  <AddBadgeButton label={t("filter.add")} disabled={!columns.length} onClick={() => appendRoot(createCond())}>
                    <Plus size={13} strokeWidth={2.2} />
                  </AddBadgeButton>
                  <AddBadgeButton label={t("filter.addGroup")} disabled={!columns.length} onClick={() => appendRoot(createGroup())}>
                    <ParenPlusIcon />
                  </AddBadgeButton>
                </div>
              )}
            </div>
            <div className="flex items-center gap-1" role="radiogroup" aria-label={t("filter.title")}>
              {(["builder", "sql"] as const).map((m) => {
                const active = (m === "sql") === sqlMode;
                return (
                  <button
                    key={m}
                    type="button"
                    role="radio"
                    aria-checked={active}
                    onClick={() => onSqlModeChange(m === "sql")}
                    className={cx(
                      "group inline-flex items-center gap-1.5 rounded-md px-2 py-0.5 text-xs transition-colors",
                      active ? "font-medium text-ink" : "text-muted hover:bg-subtle hover:text-ink",
                    )}
                  >
                    <span
                      className={cx(
                        "size-3.5 rounded-full transition-colors",
                        active ? "border-[4.5px] border-accent bg-white" : "border border-muted/60 bg-surface group-hover:border-ink/60",
                      )}
                    />
                    {m === "builder" ? t("filter.modeBuilder") : (textMode?.label ?? t("filter.modeText"))}
                  </button>
                );
              })}
            </div>
          </div>

          {sqlMode && textMode ? (
            textMode.editor
          ) : sqlMode ? (
            <div className="relative flex items-center">
              <span className="pointer-events-none absolute left-2.5 z-10 font-mono text-[11px] font-semibold text-accent">WHERE</span>
              <div className="min-w-0 flex-1">
                <Input
                  mono
                  className="h-8 rounded-lg pl-15 text-[13px]"
                  value={rawFilter}
                  placeholder={t("table.filterPlaceholder")}
                  onChange={(e) => onRawFilterChange(e.target.value)}
                  onKeyDown={onValueKey}
                  suffix={
                    rawFilter ? (
                      <IconButton label={t("filter.clearAll")} size="sm" className="size-6" onClick={() => onRawFilterChange("")}>
                        <X size={13} />
                      </IconButton>
                    ) : undefined
                  }
                />
              </div>
            </div>
          ) : nodes.length ? (
            <div className="flex flex-col gap-1">{renderList(nodes, 0)}</div>
          ) : (
            <div className="flex items-center gap-2 rounded-lg border border-accent/18 bg-accent/[0.05] px-2.5 py-1.5 dark:border-accent/25 dark:bg-accent/[0.08]">
              <AddBadgeButton label={t("filter.add")} disabled={!columns.length} onClick={() => appendRoot(createCond())}>
                <Plus size={13} strokeWidth={2.2} />
              </AddBadgeButton>
              <AddBadgeButton label={t("filter.addGroup")} disabled={!columns.length} onClick={() => appendRoot(createGroup())}>
                <ParenPlusIcon />
              </AddBadgeButton>
              <button
                type="button"
                disabled={!columns.length}
                onClick={() => appendRoot(createCond())}
                className="text-xs text-muted transition-colors hover:text-ink disabled:pointer-events-none"
              >
                {t("filter.emptyHint")}
              </button>
            </div>
          )}
        </div>

        {/* 排序方式区 */}
        {sorts.length === 0 ? (
          <div className="flex items-center gap-2 border-t border-line/80 px-3 py-1.75">
            <ArrowUpDown size={13} className="text-accent" />
            <span className="text-xs font-semibold text-ink">{t("filter.sortTitle")}</span>
            <AddBadgeButton label={t("filter.sortAdd")} disabled={!sortColumns.length} onClick={appendSort}>
              <Plus size={13} strokeWidth={2.2} />
            </AddBadgeButton>
            <button
              type="button"
              disabled={!sortColumns.length}
              onClick={appendSort}
              className="text-xs text-muted transition-colors hover:text-ink disabled:pointer-events-none"
            >
              {t("filter.sortEmptyHint")}
            </button>
          </div>
        ) : (
          <div className="border-t border-line/80 px-3 py-2">
            <div className="mb-1.5 flex min-w-0 items-center gap-2">
              <ArrowUpDown size={13} className="shrink-0 text-accent" />
              <span className="shrink-0 text-xs font-semibold text-ink">{t("filter.sortTitle")}</span>
              <AddBadgeButton label={t("filter.sortAdd")} disabled={!sortColumns.length} onClick={appendSort}>
                <Plus size={13} strokeWidth={2.2} />
              </AddBadgeButton>
              {previewOrder && (
                <code
                  className="min-w-0 truncate rounded-md border border-line/70 bg-subtle/50 px-2 py-0.5 font-mono text-[11px] text-muted selectable"
                  title={`${orderLabel} ${previewOrder}`}
                >
                  <span className="font-semibold text-accent">{orderLabel}</span> {previewOrder}
                </code>
              )}
            </div>
            <div className="flex flex-col gap-1">
              {sorts.map((s, i) => (
                <div
                  key={s.id}
                  className={cx(
                    "flex items-center gap-1.5 rounded-md px-1 py-0.5 transition-colors hover:bg-subtle/60",
                    !s.enabled && "opacity-55",
                  )}
                >
                  <RuleCheck checked={s.enabled} label={t("filter.toggleRule")} onChange={(enabled) => updateSort(s.id, { enabled })} />
                  {sorts.length > 1 && <span className="w-5 shrink-0 text-center font-mono text-[11px] text-muted tabular-nums">{i + 1}.</span>}
                  <Select
                    size="sm"
                    className="w-52 shrink-0"
                    value={s.column}
                    options={sortOptions}
                    searchPlaceholder={sortSearch}
                    emptyText={t("grid.columnsNone")}
                    onChange={(column) => updateSort(s.id, { column })}
                  />
                  <div className="inline-flex h-7.5 shrink-0 rounded-md border border-line bg-surface p-0.5 text-xs">
                    <button
                      type="button"
                      onClick={() => updateSort(s.id, { desc: false })}
                      className={cx(
                        "inline-flex items-center gap-1 rounded px-2 transition-colors",
                        !s.desc ? "bg-accent/12 font-medium text-accent" : "text-muted hover:text-ink",
                      )}
                    >
                      <ArrowUp size={12} />
                      {t("filter.sortAsc")}
                    </button>
                    <button
                      type="button"
                      onClick={() => updateSort(s.id, { desc: true })}
                      className={cx(
                        "inline-flex items-center gap-1 rounded px-2 transition-colors",
                        s.desc ? "bg-accent/12 font-medium text-accent" : "text-muted hover:text-ink",
                      )}
                    >
                      <ArrowDown size={12} />
                      {t("filter.sortDesc")}
                    </button>
                  </div>
                  <div className="flex shrink-0 items-center gap-0.5">
                    {sorts.length > 1 && (
                      <>
                        <IconButton label={t("filter.moveUp")} size="sm" className="size-6.5" disabled={i === 0} onClick={() => moveSort(i, -1)}>
                          <ArrowUp size={13} />
                        </IconButton>
                        <IconButton
                          label={t("filter.moveDown")}
                          size="sm"
                          className="size-6.5"
                          disabled={i === sorts.length - 1}
                          onClick={() => moveSort(i, 1)}
                        >
                          <ArrowDown size={13} />
                        </IconButton>
                      </>
                    )}
                    <IconButton label={t("filter.sortAdd")} size="sm" className="size-6.5" disabled={!sortColumns.length} onClick={() => insertSortAfter(s.id)}>
                      <Plus size={13.5} />
                    </IconButton>
                    <IconButton label={t("filter.sortRemove")} size="sm" tone="danger" className="size-6.5" onClick={() => removeSort(s.id)}>
                      <Minus size={13.5} />
                    </IconButton>
                  </div>
                </div>
              ))}
            </div>
          </div>
        )}
      </div>

      {/* 底部操作栏 */}
      <div className="flex items-center gap-2 border-t border-line/80 bg-surface/80 px-3 py-1.5">
        <Button size="sm" variant="primary" onClick={onApply}>
          {t("filter.applyAll")}
        </Button>
        {onRefresh && (
          <Button
            size="sm"
            variant="ghost"
            icon={<RefreshCw size={13} className={refreshing ? "animate-spin" : undefined} />}
            disabled={refreshing}
            onClick={onRefresh}
          >
            {t("common.refresh")}
          </Button>
        )}
        {unapplied && (
          <span className="inline-flex shrink-0 items-center gap-1 text-[11px] text-amber-600 dark:text-amber-400">
            <span className="size-1.5 rounded-full bg-current" />
            {t("filter.unapplied")}
          </span>
        )}
        <span className="flex-1" />
        {actions}
      </div>

      <ContextMenu at={menu?.at ?? null} items={menu?.items ?? []} onClose={() => setMenu(null)} />
    </div>
  );
}
