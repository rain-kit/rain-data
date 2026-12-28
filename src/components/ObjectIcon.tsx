import { BookOpen, Braces, CalendarClock, Eye, Layers, Link2, ListOrdered, Package, SquareFunction, Table2, Workflow, Zap, type LucideIcon } from "lucide-react";
import type { ObjectKind } from "../lib/types";
import { cx } from "./ui";

const ICONS: Record<ObjectKind, [LucideIcon, string]> = {
  table: [Table2, "text-sky-600 dark:text-sky-400"],
  view: [Eye, "text-violet-600 dark:text-violet-400"],
  materializedView: [Layers, "text-violet-600 dark:text-violet-400"],
  dictionary: [BookOpen, "text-orange-600 dark:text-orange-400"],
  function: [SquareFunction, "text-emerald-600 dark:text-emerald-400"],
  procedure: [Workflow, "text-emerald-600 dark:text-emerald-400"],
  package: [Package, "text-indigo-600 dark:text-indigo-400"],
  type: [Braces, "text-fuchsia-600 dark:text-fuchsia-400"],
  trigger: [Zap, "text-amber-600 dark:text-amber-400"],
  event: [CalendarClock, "text-rose-600 dark:text-rose-400"],
  sequence: [ListOrdered, "text-teal-600 dark:text-teal-400"],
  synonym: [Link2, "text-cyan-600 dark:text-cyan-400"],
};

/** 对象类型的图标，muted 时用灰色（分类节点）。 */
export default function ObjectIcon({ kind, muted, size = 14 }: { kind: ObjectKind; muted?: boolean; size?: number }) {
  const [Icon, color] = ICONS[kind];
  return <Icon size={size} className={cx("shrink-0", muted ? "text-muted" : color)} />;
}
