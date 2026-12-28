import { writeText } from "@tauri-apps/plugin-clipboard-manager";
import {
  ArrowRightLeft,
  Braces,
  CalendarClock,
  Copy,
  CopyPlus,
  DatabaseZap,
  Eraser,
  Eye,
  FileCode2,
  FileDown,
  FilePlay,
  FileText,
  FileUp,
  GitCompareArrows,
  Grid2x2Plus,
  Link2,
  ListOrdered,
  Loader2,
  Package,
  Pencil,
  PencilRuler,
  Play,
  Power,
  PowerOff,
  Scissors,
  ShieldAlert,
  SquareFunction,
  Table2,
  Trash2,
  Workflow,
  Wrench,
  Zap,
} from "lucide-react";
import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { dbApi, errorMessage, objectApi } from "../lib/api";
import { useDb } from "../lib/db";
import { cellText, formatDuration } from "../lib/format";
import { useI18n } from "../lib/i18n";
import { isPublicSynonym, isRelation, objLabel } from "../lib/objects";
import { useToast } from "../lib/store";
import type {
  ConnView,
  DatabaseOptions,
  DataSyncConfig,
  Maintain,
  MaintainResult,
  ObjectKind,
  ObjectOp,
  ObjRef,
  Profile,
  SchemaSyncConfig,
  SequenceDef,
  TransferReq,
} from "../lib/types";
import CallDialog from "./CallDialog";
import { DataSyncWizard } from "./DataSyncWizard";
import { SchemaSyncWizard } from "./SchemaSyncWizard";
import { SqlViewer } from "./SqlEditor";
import { DumpDialog, ImportWizard, RunFileDialog, ServerImportDialog } from "./TransferDialogs";
import { TransferWizard } from "./TransferWizard";
import { Button, ComboInput, Dialog, Field, Input, Segmented, Select, SwitchRow, type MenuItem } from "./ui";

/** 在编辑器里编辑完整 CREATE 语句的对象。 */
export type RoutineKind = "function" | "procedure" | "package" | "type" | "trigger" | "event";

/** 新建时编辑器和标签的标题。 */
export const NEW_ROUTINE_TITLE = {
  function: "routine.newFunction",
  procedure: "routine.newProcedure",
  package: "routine.newPackage",
  type: "routine.newType",
  trigger: "routine.newTrigger",
  event: "routine.newEvent",
} as const;

export const isRoutine = (kind: ObjectKind): kind is RoutineKind => kind in NEW_ROUTINE_TITLE;

/** 能填写参数后执行的函数、存储过程，和包里的过程、函数。 */
export const isCallable = (kind: ObjectKind) => kind === "function" || kind === "procedure" || kind === "package";

/** 连接能否编辑这种对象，各种对象分开声明。 */
export const canEditRoutine = ({ caps }: ConnView, kind: RoutineKind) =>
  ({
    function: caps.routineEdit,
    procedure: caps.routineEdit,
    package: caps.packages,
    type: caps.types,
    trigger: caps.triggerEdit,
    event: caps.events,
  })[kind];

const NEW_SEQUENCE: SequenceDef = {
  name: "",
  dataType: "",
  start: "1",
  increment: "1",
  min: "",
  max: "",
  cache: "20",
  cycle: false,
  order: false,
  last: "",
  restartable: false,
};

/** 对象所在的连接、数据库和模式。 */
export interface ObjTarget {
  conn: ConnView;
  database: string;
  schema: string;
}

type Action =
  | { type: "ddl"; target: ObjTarget; obj: ObjRef }
  | { type: "op"; target: ObjTarget; op: ObjectOp }
  | { type: "maintain"; target: ObjTarget; tables: string[] }
  | { type: "call"; target: ObjTarget; obj: ObjRef }
  | { type: "runFile"; target: ObjTarget }
  /** objects 为空时转储整个数据库或模式。 */
  | { type: "dump"; target: ObjTarget; objects?: ObjRef[] }
  | { type: "import"; target: ObjTarget; table?: string }
  | { type: "serverImport"; target: ObjTarget; table: string }
  /** target 是预选的源，为空时源由用户选择。数据传输还会据此预选目标；结构同步和数据同步的目标连接始终由用户选择。objects 为空时全选；profile 是打开后载入的配置。direct 时跳过选择步骤。 */
  | { type: "dataTransfer"; target: ObjTarget | null; objects?: ObjRef[]; profile?: Profile<TransferReq>; direct?: boolean }
  | { type: "schemaSync"; target: ObjTarget | null; profile?: Profile<SchemaSyncConfig>; direct?: boolean }
  | { type: "dataSync"; target: ObjTarget | null; profile?: Profile<DataSyncConfig>; direct?: boolean };

/** op 为 null 表示其他结构修改，例如在表设计器里新建或修改了表。 */
type ChangeListener = (target: ObjTarget, op: ObjectOp | null) => void;

type WizardAction = Extract<Action, { type: "dataTransfer" | "schemaSync" | "dataSync" }>;

/** 传输和同步向导可以收到后台，组件保持挂载，运行不中断。 */
interface WizardSession {
  key: string;
  action: WizardAction;
  hidden: boolean;
}

interface Ctx {
  /** 查看 DDL、确认并执行对象操作、表维护。 */
  open: (a: Action) => void;
  copyDdl: (target: ObjTarget, obj: ObjRef) => void;
  /** 在表设计器里打开表，table 为空时新建表。 */
  openDesign: (target: ObjTarget, table: string) => void;
  /** 打开视图编辑器，name 为空时新建视图。 */
  openView: (target: ObjTarget, name: string) => void;
  /** 打开函数、存储过程、包、类型、触发器或事件编辑器，obj 为 null 时新建，table 是新触发器所属的表。 */
  openRoutine: (target: ObjTarget, kind: RoutineKind, obj: ObjRef | null, table?: string) => void;
  /** 填写参数后在新的查询标签里执行函数或存储过程；包先选择里面的过程或函数。 */
  callRoutine: (target: ObjTarget, obj: ObjRef) => void;
  /** 新建各种对象的菜单项，指定 kind 时只返回这一种。 */
  newMenu: (target: ObjTarget, kind?: ObjectKind) => MenuItem[];
  /** 结构修改后刷新对象树并通知监听者。 */
  notify: (target: ObjTarget, op: ObjectOp | null) => void;
  /** 对象操作执行成功后通知，用来刷新对象列表。 */
  onChanged: (fn: ChangeListener) => () => void;
  /** 对象的右键菜单，onOpenTable 为空时不显示打开表。disabled 表示触发器已停用。 */
  objectMenu: (target: ObjTarget, obj: ObjRef, onOpenTable?: () => void, disabled?: boolean) => MenuItem[];
  /** 运行 SQL 文件、转储、导入向导。full 为假时只有运行 SQL 文件，用于连接和下面还有模式的数据库。sync 为假时不含数据传输、结构同步和数据同步。 */
  transferMenu: (target: ObjTarget, full: boolean, sync?: boolean) => MenuItem[];
}

const ObjectActionsContext = createContext<Ctx>(null!);
export const useObjectActions = () => useContext(ObjectActionsContext);

/** 对象操作是否会删除数据或对象，执行按钮显示为红色。 */
const destructive = (op: ObjectOp) => ["drop", "truncate", "empty", "dropDatabase", "dropSchema"].includes(op.type);

export function ObjectActionsProvider({
  children,
  onOpenQuery,
  onOpenDesign,
  onOpenView,
  onOpenRoutine,
  onChanged,
}: {
  children: ReactNode;
  /** 在新的查询标签里打开 SQL，run 为真时打开后立即执行。 */
  onOpenQuery: (conn: ConnView, database: string, sql: string, run?: boolean) => void;
  onOpenDesign: (conn: ConnView, database: string, schema: string, table: string) => void;
  onOpenView: (conn: ConnView, database: string, schema: string, name: string) => void;
  onOpenRoutine: (conn: ConnView, database: string, schema: string, kind: RoutineKind, obj: ObjRef | null, table?: string) => void;
  /** 执行成功后调用，用来关掉已经删除的表或数据库的标签。 */
  onChanged: ChangeListener;
}) {
  const { t } = useI18n();
  const toast = useToast();
  const db = useDb();
  const [action, setAction] = useState<Action | null>(null);
  const [wizards, setWizards] = useState<WizardSession[]>([]);
  const open = useCallback((a: Action) => {
    if (a.type === "dataTransfer" || a.type === "schemaSync" || a.type === "dataSync") {
      setWizards((w) => [...w, { key: crypto.randomUUID(), action: a, hidden: false }]);
      return;
    }
    setAction(a);
  }, []);
  const listeners = useRef(new Set<ChangeListener>());
  const changedRef = useRef(onChanged);
  changedRef.current = onChanged;
  const designRef = useRef(onOpenDesign);
  designRef.current = onOpenDesign;
  const openDesign = useCallback((target: ObjTarget, table: string) => designRef.current(target.conn, target.database, target.schema, table), []);
  const viewRef = useRef(onOpenView);
  viewRef.current = onOpenView;
  const openView = useCallback((target: ObjTarget, name: string) => viewRef.current(target.conn, target.database, target.schema, name), []);
  const routineRef = useRef(onOpenRoutine);
  routineRef.current = onOpenRoutine;
  const openRoutine = useCallback(
    (target: ObjTarget, kind: RoutineKind, obj: ObjRef | null, table?: string) => routineRef.current(target.conn, target.database, target.schema, kind, obj, table),
    [],
  );
  const callRoutine = useCallback((target: ObjTarget, obj: ObjRef) => setAction({ type: "call", target, obj }), []);

  const newMenu = useCallback(
    (target: ObjTarget, kind?: ObjectKind): MenuItem[] => {
      const disabled = !!target.conn.readOnly;
      const items: [ObjectKind, MenuItem][] = [
        ...(target.conn.caps.tableDesign
          ? [["table", { label: t("obj.newTable"), icon: <Grid2x2Plus size={14} />, disabled, onClick: () => openDesign(target, "") }] as [ObjectKind, MenuItem]]
          : []),
        ["view", { label: t("obj.newView"), icon: <Eye size={14} />, disabled, onClick: () => openView(target, "") }],
      ];
      if (target.conn.caps.routineEdit)
        items.push(
          ["function", { label: t("obj.newFunction"), icon: <SquareFunction size={14} />, disabled, onClick: () => openRoutine(target, "function", null) }],
          ["procedure", { label: t("obj.newProcedure"), icon: <Workflow size={14} />, disabled, onClick: () => openRoutine(target, "procedure", null) }],
        );
      const { caps } = target.conn;
      if (caps.packages) items.push(["package", { label: t("obj.newPackage"), icon: <Package size={14} />, disabled, onClick: () => openRoutine(target, "package", null) }]);
      if (caps.types) items.push(["type", { label: t("obj.newType"), icon: <Braces size={14} />, disabled, onClick: () => openRoutine(target, "type", null) }]);
      if (caps.triggerEdit) items.push(["trigger", { label: t("obj.newTrigger"), icon: <Zap size={14} />, disabled, onClick: () => openRoutine(target, "trigger", null) }]);
      if (caps.events) items.push(["event", { label: t("obj.newEvent"), icon: <CalendarClock size={14} />, disabled, onClick: () => openRoutine(target, "event", null) }]);
      const op = (o: ObjectOp) => () => setAction({ type: "op", target, op: o });
      if (caps.sequenceEdit)
        items.push(["sequence", { label: t("obj.newSequence"), icon: <ListOrdered size={14} />, disabled, onClick: op({ type: "createSequence", def: target.conn.kind === "mssql" ? { ...NEW_SEQUENCE, dataType: "bigint" } : NEW_SEQUENCE }) }]);
      if (caps.synonyms)
        items.push([
          "synonym",
          {
            label: t("obj.newSynonym"),
            icon: <Link2 size={14} />,
            disabled,
            onClick: op({ type: "createSynonym", name: "", public: false, owner: target.schema || target.database, target: "", link: "" }),
          },
        ]);
      return items.filter(([k]) => !kind || k === kind).map(([, item]) => item);
    },
    [openDesign, openView, openRoutine],
  );

  const copyDdl = useCallback(async (target: ObjTarget, obj: ObjRef) => {
    try {
      await writeText(await dbApi.ddl(target.conn.id, target.database, target.schema, obj));
      toast.success(t("common.copied"));
    } catch (e) {
      toast.error(e);
    }
  }, []);

  const done = (target: ObjTarget, op: ObjectOp | null) => {
    const id = target.conn.id;
    if (op?.type === "createDatabase" || op?.type === "dropDatabase") db.refresh(id);
    else if (op?.type === "createSchema" || op?.type === "dropSchema") db.loadSchemas(id, target.database, true);
    else db.reloadObjects(id);
    changedRef.current(target, op);
    listeners.current.forEach((f) => f(target, op));
  };
  const doneRef = useRef(done);
  doneRef.current = done;
  const notify = useCallback((target: ObjTarget, op: ObjectOp | null) => doneRef.current(target, op), []);

  const objectMenu = useCallback(
    (target: ObjTarget, obj: ObjRef, onOpenTable?: () => void, disabled?: boolean): MenuItem[] => {
      const { conn } = target;
      const ro = !!conn.readOnly;
      const op = (o: ObjectOp) => () => setAction({ type: "op", target, op: o });
      const items: MenuItem[] = [];
      if (onOpenTable && isRelation(obj.kind)) items.push({ label: t("table.open"), icon: <Table2 size={14} />, onClick: onOpenTable });
      if (obj.kind === "table" && conn.caps.tableDesign) items.push({ label: t("obj.design"), icon: <PencilRuler size={14} />, onClick: () => openDesign(target, obj.name) });
      if (obj.kind === "view") items.push({ label: t("obj.editView"), icon: <PencilRuler size={14} />, onClick: () => openView(target, obj.name) });
      if (isRoutine(obj.kind) && canEditRoutine(conn, obj.kind)) {
        const kind = obj.kind;
        items.push({ label: t("obj.editRoutine"), icon: <PencilRuler size={14} />, onClick: () => openRoutine(target, kind, obj) });
        if (isCallable(kind)) items.push({ label: t("obj.callRoutine"), icon: <Play size={14} />, onClick: () => callRoutine(target, obj) });
        if (kind === "trigger")
          items.push({
            label: t(disabled ? "obj.enableTrigger" : "obj.disableTrigger"),
            icon: disabled ? <Power size={14} /> : <PowerOff size={14} />,
            disabled: ro,
            onClick: op({ type: "setTrigger", name: obj.name, enable: !!disabled, table: obj.table }),
          });
      }
      if (obj.kind === "sequence" && conn.caps.sequenceEdit)
        items.push({
          label: t("obj.editSequence"),
          icon: <PencilRuler size={14} />,
          disabled: ro,
          onClick: () =>
            objectApi.sequence(conn.id, target.database, target.schema, obj.name).then((def) => setAction({ type: "op", target, op: { type: "alterSequence", name: obj.name, def } }), toast.error),
        });
      items.push(
        { label: t("obj.viewDdl"), icon: <FileText size={14} />, onClick: () => setAction({ type: "ddl", target, obj }) },
        { label: t("obj.copyDdl"), icon: <FileCode2 size={14} />, onClick: () => copyDdl(target, obj) },
      );
      if (obj.kind === "table") {
        items.push(
          { label: t("obj.rename"), icon: <Pencil size={14} />, divider: true, disabled: ro, onClick: op({ type: "rename", name: obj.name, to: obj.name }) },
          { label: t("obj.copyTable"), icon: <CopyPlus size={14} />, disabled: ro, onClick: op({ type: "copy", name: obj.name, to: `${obj.name}_copy`, data: true }) },
          { label: t("obj.empty"), icon: <Eraser size={14} />, disabled: ro, onClick: op({ type: "empty", name: obj.name }) },
        );
        if (conn.caps.truncate) items.push({ label: t("obj.truncate"), icon: <Scissors size={14} />, disabled: ro, onClick: op({ type: "truncate", name: obj.name }) });
        if (conn.caps.maintenance)
          items.push({ label: t("obj.maintain"), icon: <Wrench size={14} />, onClick: () => setAction({ type: "maintain", target, tables: [obj.name] }) });
        if (conn.caps.triggerEdit) items.push({ label: t("obj.newTrigger"), icon: <Zap size={14} />, disabled: ro, onClick: () => openRoutine(target, "trigger", null, obj.name) });
        if (conn.caps.serverFormats)
          items.push({
            label: t("transfer.serverImport"),
            icon: <FileDown size={14} />,
            divider: true,
            disabled: ro,
            onClick: () => setAction({ type: "serverImport", target, table: obj.name }),
          });
        items.push({ label: t("transfer.import"), icon: <FileDown size={14} />, divider: !conn.caps.serverFormats, disabled: ro, onClick: () => setAction({ type: "import", target, table: obj.name }) });
      }
      items.push({ label: t("transfer.dump"), icon: <FileUp size={14} />, divider: obj.kind !== "table", onClick: () => setAction({ type: "dump", target, objects: [obj] }) });
      if (obj.kind === "table" && conn.caps.transfer)
        items.push({ label: t("transfer.dataTransfer"), icon: <ArrowRightLeft size={14} />, onClick: () => open({ type: "dataTransfer", target, objects: [obj] }) });
      items.push(
        { label: t("table.copyName"), icon: <Copy size={14} />, divider: true, onClick: () => writeText(obj.name).then(() => toast.success(t("common.copied")), toast.error) },
        {
          label: t("obj.drop", { kind: t(`obj.kind.${obj.kind}`) }),
          icon: <Trash2 size={14} />,
          danger: true,
          disabled: ro,
          onClick: op({ type: "drop", obj }),
        },
      );
      return items;
    },
    [copyDdl, openDesign, openView, openRoutine, callRoutine, open],
  );

  const transferMenu = useCallback((target: ObjTarget, full: boolean, sync = true): MenuItem[] => {
    const ro = !!target.conn.readOnly;
    const items: MenuItem[] = [{ label: t("transfer.runFile"), icon: <FilePlay size={14} />, disabled: ro, onClick: () => setAction({ type: "runFile", target }) }];
    if (full) {
      items.push(
        { label: t("transfer.import"), icon: <FileDown size={14} />, disabled: ro, onClick: () => setAction({ type: "import", target }) },
        { label: t("transfer.dump"), icon: <FileUp size={14} />, onClick: () => setAction({ type: "dump", target }) },
      );
      if (sync && target.conn.caps.transfer)
        items.push(
          { label: t("transfer.dataTransfer"), icon: <ArrowRightLeft size={14} />, onClick: () => open({ type: "dataTransfer", target }) },
          { label: t("sync.title"), icon: <GitCompareArrows size={14} />, onClick: () => open({ type: "schemaSync", target }) },
          { label: t("dataSync.title"), icon: <DatabaseZap size={14} />, onClick: () => open({ type: "dataSync", target }) },
        );
    }
    return items;
  }, [open]);

  const onChangedSub = useCallback((fn: ChangeListener) => {
    listeners.current.add(fn);
    return () => {
      listeners.current.delete(fn);
    };
  }, []);

  const value = useMemo(
    () => ({ open, copyDdl, openDesign, openView, openRoutine, callRoutine, newMenu, notify, onChanged: onChangedSub, objectMenu, transferMenu }),
    [open, copyDdl, openDesign, openView, openRoutine, callRoutine, newMenu, notify, onChangedSub, objectMenu, transferMenu],
  );
  const close = () => setAction(null);

  return (
    <ObjectActionsContext.Provider value={value}>
      {children}
      {action?.type === "ddl" && (
        <DdlDialog
          target={action.target}
          obj={action.obj}
          onClose={close}
          onOpenQuery={(sql) => {
            close();
            onOpenQuery(action.target.conn, action.target.database, sql);
          }}
        />
      )}
      {action?.type === "op" && <OpDialog target={action.target} initial={action.op} onClose={close} onDone={done} />}
      {action?.type === "maintain" && <MaintainDialog target={action.target} tables={action.tables} onClose={close} />}
      {action?.type === "call" && (
        <CallDialog
          target={action.target}
          obj={action.obj}
          onClose={close}
          onRun={(sql) => {
            close();
            onOpenQuery(action.target.conn, action.target.database, sql, true);
          }}
        />
      )}
      {action?.type === "runFile" && (
        <RunFileDialog
          target={action.target}
          onClose={close}
          onDone={() => {
            // 在连接上运行的文件可能新建或删除了数据库。
            if (!action.target.database) db.refresh(action.target.conn.id);
            done(action.target, null);
          }}
        />
      )}
      {action?.type === "dump" && <DumpDialog target={action.target} selected={action.objects} onClose={close} />}
      {action?.type === "serverImport" && (
        <ServerImportDialog target={action.target} table={action.table} onClose={close} onDone={() => done(action.target, null)} />
      )}
      {action?.type === "import" && <ImportWizard target={action.target} table={action.table} onClose={close} onDone={() => done(action.target, null)} />}
      {wizards.map((w) => {
        const hide = () => setWizards((list) => list.map((x) => (x.key === w.key ? { ...x, hidden: true } : x)));
        const show = () => setWizards((list) => list.map((x) => (x.key === w.key ? { ...x, hidden: false } : x)));
        const dismiss = () => setWizards((list) => list.filter((x) => x.key !== w.key));
        if (w.action.type === "dataTransfer")
          return (
            <TransferWizard
              key={w.key}
              sessionId={w.key}
              hidden={w.hidden}
              onMinimize={hide}
              onRestore={show}
              target={w.action.target}
              objects={w.action.objects}
              profile={w.action.profile}
              direct={w.action.direct}
              onClose={dismiss}
              onDone={(tg) => done(tg, null)}
            />
          );
        if (w.action.type === "schemaSync")
          return (
            <SchemaSyncWizard
              key={w.key}
              sessionId={w.key}
              hidden={w.hidden}
              onMinimize={hide}
              onRestore={show}
              target={w.action.target}
              profile={w.action.profile}
              direct={w.action.direct}
              onClose={dismiss}
              onDone={(tg) => done(tg, null)}
            />
          );
        return (
          <DataSyncWizard
            key={w.key}
            sessionId={w.key}
            hidden={w.hidden}
            onMinimize={hide}
            onRestore={show}
            target={w.action.target}
            profile={w.action.profile}
            direct={w.action.direct}
            onClose={dismiss}
            onDone={(tg) => done(tg, null)}
          />
        );
      })}
    </ObjectActionsContext.Provider>
  );
}

function DdlDialog({ target, obj, onClose, onOpenQuery }: { target: ObjTarget; obj: ObjRef; onClose: () => void; onOpenQuery: (sql: string) => void }) {
  const { t } = useI18n();
  const toast = useToast();
  const [ddl, setDdl] = useState<{ sql: string } | { error: string } | null>(null);
  useEffect(() => {
    dbApi.ddl(target.conn.id, target.database, target.schema, obj).then(
      (sql) => setDdl({ sql }),
      (e) => setDdl({ error: errorMessage(e) }),
    );
  }, []);
  const sql = ddl && "sql" in ddl ? ddl.sql : null;
  return (
    <Dialog
      open
      onClose={onClose}
      title={t("obj.ddlTitle", { name: objLabel(obj) })}
      width="max-w-3xl"
      divided
      bodyClassName="p-0"
      footer={
        <>
          <Button disabled={sql === null} icon={<Copy size={14} />} onClick={() => sql && writeText(sql).then(() => toast.success(t("common.copied")), toast.error)}>
            {t("common.copy")}
          </Button>
          <Button disabled={sql === null} icon={<FileCode2 size={14} />} onClick={() => sql && onOpenQuery(sql)}>
            {t("obj.openInQuery")}
          </Button>
          <Button variant="primary" onClick={onClose}>
            {t("common.close")}
          </Button>
        </>
      }
    >
      {!ddl ? (
        <div className="flex h-40 items-center justify-center gap-2 text-sm text-muted">
          <Loader2 size={14} className="animate-spin" />
          {t("common.loading")}
        </div>
      ) : "error" in ddl ? (
        <div className="px-5 py-6 text-sm text-red-600 dark:text-red-400">{ddl.error}</div>
      ) : (
        <SqlViewer kind={target.conn.kind} value={ddl.sql} className="max-h-[60vh] min-h-40" onOpenQuery={() => onOpenQuery(ddl.sql)} />
      )}
    </Dialog>
  );
}

/** 对象操作：填写名称等选项，预览要执行的语句，确认后执行。 */
function OpDialog({ target, initial, onClose, onDone }: { target: ObjTarget; initial: ObjectOp; onClose: () => void; onDone: (target: ObjTarget, op: ObjectOp) => void }) {
  const { t, tx } = useI18n();
  const toast = useToast();
  const [op, setOp] = useState(initial);
  const [preview, setPreview] = useState<{ sql: string[] } | { error: string } | null>(null);
  const [running, setRunning] = useState(false);
  const { conn, database, schema } = target;
  /** 有没有要执行的语句：修改序列时可能什么都没改。 */
  const nothing = !!preview && "sql" in preview && preview.sql.length === 0;
  /** 新建数据库时可选的字符集和排序规则；读取失败或没有可选项时改成手动输入。 */
  const [dbOpts, setDbOpts] = useState<DatabaseOptions | "input" | null>(null);

  useEffect(() => {
    if (initial.type !== "createDatabase") return;
    objectApi.databaseOptions(conn.id).then(
      (o) => setDbOpts(o.charsets.length || o.collations.length ? o : "input"),
      () => setDbOpts("input"),
    );
  }, []);
  const req = { database, schema, op };
  const reqKey = JSON.stringify(req);

  useEffect(() => {
    let stale = false;
    const timer = setTimeout(() => {
      objectApi.sql(conn.id, req).then(
        (sql) => !stale && setPreview({ sql }),
        (e) => !stale && setPreview({ error: errorMessage(e) }),
      );
    }, 150);
    return () => {
      stale = true;
      clearTimeout(timer);
    };
  }, [reqKey]);

  const ready = !!preview && "sql" in preview && !nothing && !running;
  const execute = async () => {
    if (!ready) return;
    setRunning(true);
    try {
      const r = await objectApi.run(conn.id, req);
      toast.success(t("obj.done", { time: formatDuration(r.elapsedMs) }));
      onClose();
      onDone(target, op);
    } catch (e) {
      toast.error(e);
    } finally {
      setRunning(false);
    }
  };

  const name = (n: string) => <span className="font-medium text-ink">{n}</span>;
  const nameInput = (value: string, set: (v: string) => void, label = t("obj.newName")) => (
    <Field label={label}>
      <Input autoFocus value={value} onChange={(e) => set(e.target.value)} onKeyDown={(e) => e.key === "Enter" && execute()} onFocus={(e) => e.target.select()} />
    </Field>
  );

  const textField = (label: string, value: string, set: (v: string) => void, placeholder = t("obj.default")) => (
    <Field label={label}>
      <Input mono placeholder={placeholder} value={value} onChange={(e) => set(e.target.value)} onKeyDown={(e) => e.key === "Enter" && execute()} />
    </Field>
  );
  const sequenceFields = (def: SequenceDef, set: (d: SequenceDef) => void, start: ReactNode) => (
    <>
      <div className="grid grid-cols-2 gap-3">
        {start}
        {textField(t("sequence.increment"), def.increment, (increment) => set({ ...def, increment }))}
        {textField(t("sequence.min"), def.min, (min) => set({ ...def, min }))}
        {textField(t("sequence.max"), def.max, (max) => set({ ...def, max }))}
        <Field label={t("sequence.cache")} hint={t("sequence.cacheHint")}>
          <Input mono placeholder={t("obj.default")} value={def.cache} onChange={(e) => set({ ...def, cache: e.target.value })} />
        </Field>
      </div>
      <SwitchRow title={t("sequence.cycle")} desc={t("sequence.cycleDesc")} checked={def.cycle} onChange={(cycle) => set({ ...def, cycle })} />
      {/* SQL Server 的序列有类型，没有 ORDER。 */}
      {!def.dataType && <SwitchRow title={t("sequence.order")} desc={t("sequence.orderDesc")} checked={def.order} onChange={(order) => set({ ...def, order })} />}
    </>
  );

  let title: string;
  let body: ReactNode = null;
  switch (op.type) {
    case "drop": {
      const kind = t(`obj.kind.${op.obj.kind}`);
      title = t("obj.drop", { kind });
      body = (
        <>
          <p>{tx("obj.dropMessage", { kind, name: name(objLabel(op.obj)) })}</p>
          {isPublicSynonym(op.obj) && <p className="text-xs">{t("synonym.publicDrop")}</p>}
        </>
      );
      break;
    }
    case "setTrigger":
      title = t(op.enable ? "obj.enableTrigger" : "obj.disableTrigger");
      body = <p>{tx(op.enable ? "obj.enableTriggerMessage" : "obj.disableTriggerMessage", { name: name(op.name) })}</p>;
      break;
    case "createSequence": {
      const { def } = op;
      const set = (d: SequenceDef) => setOp({ ...op, def: d });
      title = t("obj.newSequence");
      body = (
        <div className="flex flex-col gap-4">
          {nameInput(def.name, (n) => set({ ...def, name: n }), t("obj.name"))}
          {conn.kind === "mssql" && (
            <Field label={t("sequence.dataType")} hint={t("sequence.dataTypeHint")}>
              <ComboInput options={["bigint", "int", "smallint", "tinyint", "decimal(38, 0)"]} value={def.dataType} onChange={(dataType) => set({ ...def, dataType })} />
            </Field>
          )}
          {sequenceFields(def, set, textField(t("sequence.start"), def.start, (start) => set({ ...def, start })))}
        </div>
      );
      break;
    }
    case "alterSequence": {
      const { def } = op;
      const set = (d: SequenceDef) => setOp({ ...op, def: d });
      title = t("sequence.editTitle", { name: op.name });
      body = (
        <div className="flex flex-col gap-4">
          <p className="text-xs">{t(Number(def.cache) > 0 ? "sequence.lastCached" : "sequence.last", { value: def.last })}</p>
          {sequenceFields(
            def,
            set,
            def.restartable && textField(t("sequence.restart"), def.start, (start) => set({ ...def, start }), t("sequence.restartKeep")),
          )}
        </div>
      );
      break;
    }
    case "createSynonym":
      title = t("obj.newSynonym");
      body = (
        <div className="flex flex-col gap-4">
          {nameInput(op.name, (n) => setOp({ ...op, name: n }), t("obj.name"))}
          <div className="grid grid-cols-2 gap-3">
            {textField(t("synonym.owner"), op.owner, (owner) => setOp({ ...op, owner }), "")}
            {textField(t("synonym.target"), op.target, (v) => setOp({ ...op, target: v }), "")}
          </div>
          {conn.kind === "mssql" ? (
            textField(t("synonym.location"), op.link, (link) => setOp({ ...op, link }), t("synonym.locationPlaceholder"))
          ) : (
            <>
              {textField(t("synonym.link"), op.link, (link) => setOp({ ...op, link }), t("synonym.linkPlaceholder"))}
              <SwitchRow title={t("synonym.public")} desc={t("synonym.publicDesc")} checked={op.public} onChange={(v) => setOp({ ...op, public: v })} />
            </>
          )}
        </div>
      );
      break;
    case "truncate":
      title = t("obj.truncate");
      body = <p>{tx("obj.truncateMessage", { name: name(op.name) })}</p>;
      break;
    case "empty":
      title = t("obj.empty");
      body = <p>{tx("obj.emptyMessage", { name: name(op.name) })}</p>;
      break;
    case "rename":
      title = t("obj.renameTitle", { name: op.name });
      body = nameInput(op.to, (to) => setOp({ ...op, to }));
      break;
    case "copy":
      title = t("obj.copyTitle", { name: op.name });
      body = (
        <div className="flex flex-col gap-4">
          {nameInput(op.to, (to) => setOp({ ...op, to }))}
          <SwitchRow title={t("obj.copyData")} desc={t("obj.copyDataDesc")} checked={op.data} onChange={(data) => setOp({ ...op, data })} />
        </div>
      );
      break;
    case "createDatabase": {
      title = t("obj.createDatabase");
      const charset = op.charset ?? "";
      const collation = op.collation ?? "";
      let fields: ReactNode;
      if (dbOpts === "input") {
        fields = (
          <>
            <Field label={t("obj.charset")}>
              <Input mono placeholder={t("obj.default")} value={charset} onChange={(e) => setOp({ ...op, charset: e.target.value })} />
            </Field>
            <Field label={t("obj.collation")}>
              <Input mono placeholder={t("obj.default")} value={collation} onChange={(e) => setOp({ ...op, collation: e.target.value })} />
            </Field>
          </>
        );
      } else {
        const o = dbOpts ?? { charsets: [], collations: [], charset: "", collation: "" };
        const forCharset = (cs: string) => o.collations.filter((c) => !c.charset || !cs || c.charset === cs);
        const collations = forCharset(charset || o.charset);
        const defaultLabel = (value: string) => (value ? t("obj.defaultValue", { value }) : t("obj.default"));
        const defaultCollation = charset ? (o.charsets.find((c) => c.name === charset)?.collation ?? "") : o.collation;
        const list = (values: string[], def: string) => [{ value: "", label: defaultLabel(def) }, ...values.map((v) => ({ value: v, label: v }))];
        const search = (n: number) => (n > 8 ? t("choice.search") : undefined);
        fields = (
          <>
            <Field label={t("obj.charset")}>
              <Select
                value={charset}
                disabled={!dbOpts}
                options={list(
                  o.charsets.map((c) => c.name),
                  o.charset,
                )}
                searchPlaceholder={search(o.charsets.length)}
                emptyText={t("choice.none")}
                onChange={(cs) => setOp({ ...op, charset: cs, collation: forCharset(cs || o.charset).some((c) => c.name === collation) ? collation : "" })}
              />
            </Field>
            <Field label={t("obj.collation")}>
              <Select
                value={collation}
                disabled={!dbOpts}
                options={list(
                  collations.map((c) => c.name),
                  defaultCollation,
                )}
                searchPlaceholder={search(collations.length)}
                emptyText={t("choice.none")}
                onChange={(c) => setOp({ ...op, collation: c })}
              />
            </Field>
          </>
        );
      }
      body = (
        <div className="flex flex-col gap-4">
          {nameInput(op.name, (n) => setOp({ ...op, name: n }), t("obj.name"))}
          <div className="grid grid-cols-2 gap-3">{fields}</div>
        </div>
      );
      break;
    }
    case "dropDatabase":
      title = t("obj.dropDatabase");
      body = <p>{tx("obj.dropDatabaseMessage", { name: name(op.name) })}</p>;
      break;
    case "createSchema":
      title = t("obj.createSchema");
      body = nameInput(op.name, (n) => setOp({ ...op, name: n }), t("obj.name"));
      break;
    case "dropSchema":
      title = t("obj.dropSchema");
      body = (
        <div className="flex flex-col gap-4">
          <p>{tx("obj.dropSchemaMessage", { name: name(op.name) })}</p>
          <SwitchRow title={t("obj.cascade")} desc={t("obj.cascadeDesc")} checked={op.cascade} onChange={(cascade) => setOp({ ...op, cascade })} />
        </div>
      );
      break;
  }

  return (
    <Dialog
      open
      onClose={onClose}
      title={title}
      width="max-w-lg"
      divided
      footer={
        <>
          <Button onClick={onClose}>{t("common.cancel")}</Button>
          <Button variant={destructive(op) ? "danger" : "primary"} disabled={!ready} icon={running ? <Loader2 size={14} className="animate-spin" /> : undefined} onClick={execute}>
            {t("obj.execute")}
          </Button>
        </>
      }
    >
      <div className="flex flex-col gap-4 text-sm text-muted">
        {body}
        {conn.production && (
          <div className="flex items-start gap-2 rounded-lg border border-red-500/30 bg-red-500/5 px-3 py-2 text-xs text-red-600 dark:text-red-400">
            <ShieldAlert size={14} className="mt-px shrink-0" />
            {t("obj.productionWarning", { name: conn.name })}
          </div>
        )}
        <Field label={t("obj.sqlPreview")}>
          {preview && "error" in preview ? (
            <div className="text-xs text-red-600 dark:text-red-400">{preview.error}</div>
          ) : nothing ? (
            <div className="text-xs text-muted">{t("design.noChanges")}</div>
          ) : (
            <pre className="max-h-48 min-h-10 overflow-auto rounded-lg border border-line bg-subtle/40 px-3 py-2 font-mono text-xs leading-relaxed whitespace-pre-wrap text-ink select-text">
              {preview?.sql.map((s) => (s.trimEnd().endsWith(";") ? s : `${s};`)).join("\n")}
            </pre>
          )}
        </Field>
      </div>
    </Dialog>
  );
}

const MAINTAIN: Maintain[] = ["analyze", "check", "optimize", "repair"];

/** MySQL 表维护：选择操作后执行，显示数据库返回的每张表的结果。 */
function MaintainDialog({ target, tables, onClose }: { target: ObjTarget; tables: string[]; onClose: () => void }) {
  const { t } = useI18n();
  const toast = useToast();
  const ro = !!target.conn.readOnly;
  const [op, setOp] = useState<Maintain>("analyze");
  const [running, setRunning] = useState(false);
  const [result, setResult] = useState<MaintainResult | null>(null);
  const writes = op === "optimize" || op === "repair";

  const run = async () => {
    setRunning(true);
    setResult(null);
    try {
      setResult(await objectApi.maintain(target.conn.id, target.database, tables, op));
    } catch (e) {
      toast.error(e);
    } finally {
      setRunning(false);
    }
  };

  return (
    <Dialog
      open
      onClose={onClose}
      title={t("obj.maintainTitle", { name: tables.join(", ") })}
      width="max-w-2xl"
      divided
      footer={
        <>
          <Button onClick={onClose}>{t("common.close")}</Button>
          <Button
            variant={writes && target.conn.production ? "danger" : "primary"}
            disabled={running || (writes && ro)}
            icon={running ? <Loader2 size={14} className="animate-spin" /> : undefined}
            onClick={run}
          >
            {t("obj.execute")}
          </Button>
        </>
      }
    >
      <div className="flex flex-col gap-4 text-sm">
        <Segmented
          value={op}
          onChange={(v) => {
            setOp(v);
            setResult(null);
          }}
          options={MAINTAIN.map((m) => ({ value: m, label: t(`obj.maintain.${m}`) }))}
        />
        <p className="text-xs text-muted">{t(`obj.maintain.${op}Desc`)}</p>
        {writes && target.conn.production && (
          <div className="flex items-start gap-2 rounded-lg border border-red-500/30 bg-red-500/5 px-3 py-2 text-xs text-red-600 dark:text-red-400">
            <ShieldAlert size={14} className="mt-px shrink-0" />
            {t("obj.productionWarning", { name: target.conn.name })}
          </div>
        )}
        {result && (
          <div className="max-h-72 overflow-auto rounded-lg border border-line">
            <table className="w-full text-xs">
              <thead className="sticky top-0 bg-subtle">
                <tr>
                  {result.columns.map((c) => (
                    <th key={c.name} className="px-2.5 py-1.5 text-left font-medium text-muted">
                      {c.name}
                    </th>
                  ))}
                </tr>
              </thead>
              <tbody>
                {result.rows.map((r, i) => (
                  <tr key={i} className="border-t border-line">
                    {r.map((v, j) => (
                      <td key={j} className="px-2.5 py-1.5 font-mono select-text">
                        {cellText(v, "NULL")}
                      </td>
                    ))}
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </div>
    </Dialog>
  );
}
