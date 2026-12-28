import { ArrowDown, ArrowUp, CalendarPlus, Plus, Trash2 } from "lucide-react";
import { useState, type ReactNode } from "react";
import SqlEditor from "../components/SqlEditor";
import { Button, ComboInput, cx, Empty, Field, IconButton, Input, Select, SwitchRow, Tag, TextArea } from "../components/ui";
import { useDb } from "../lib/db";
import { useI18n } from "../lib/i18n";
import { useSettings } from "../lib/store";
import type { AgentAction, AgentDef, AgentSchedule, AgentStep, ConnView, JobDef, JobInfo } from "../lib/types";
import type { MessageKey } from "../locales/zh-CN";

/** 结束日期是这个值时一直有效。 */
const FOREVER = 99991231;
/** 计划按天、周、月重复，可以在一天里重复执行；其他类型没有时间。 */
const REPEATED = [4, 8, 16, 32];

const today = () => {
  const d = new Date();
  return d.getFullYear() * 10000 + (d.getMonth() + 1) * 100 + d.getDate();
};
const pad = (n: number, len = 2) => String(n).padStart(len, "0");
const dateText = (v: number) => (v ? `${pad(Math.trunc(v / 10000), 4)}-${pad(Math.trunc(v / 100) % 100)}-${pad(v % 100)}` : "");
const timeText = (v: number) => `${pad(Math.trunc(v / 10000))}:${pad(Math.trunc(v / 100) % 100)}:${pad(v % 100)}`;
/** `2026-01-02` → 20260102，`08:30` → 83000；清空时为 0。 */
const dateNumber = (s: string) => Number(s.replaceAll("-", "")) || 0;
const timeNumber = (s: string) => Number(s.replaceAll(":", "").padEnd(6, "0")) || 0;
const count = (v: string, min = 0) => Math.max(min, Math.trunc(Number(v) || 0));
const withCurrent = (list: string[], current: string) => (current && !list.includes(current) ? [current, ...list] : list);

const newStep = (name: string, database: string): AgentStep => ({
  name,
  subsystem: "TSQL",
  command: "",
  database,
  databaseUser: "",
  proxy: "",
  onSuccess: 3,
  onSuccessStep: 0,
  onFail: 2,
  onFailStep: 0,
  retries: 0,
  retryInterval: 0,
  outputFile: "",
  flags: 0,
});

/** 换计划类型时各个数字的初始值。 */
const FREQUENCY: Record<string, Partial<AgentSchedule>> = {
  1: { freqInterval: 1, subdayType: 1, subdayInterval: 0, relativeInterval: 0, recurrence: 0 },
  4: { freqInterval: 1, subdayType: 1, subdayInterval: 0, relativeInterval: 0, recurrence: 0 },
  8: { freqInterval: 2, subdayType: 1, subdayInterval: 0, relativeInterval: 0, recurrence: 1 },
  16: { freqInterval: 1, subdayType: 1, subdayInterval: 0, relativeInterval: 0, recurrence: 1 },
  32: { freqInterval: 2, subdayType: 1, subdayInterval: 0, relativeInterval: 1, recurrence: 1 },
  64: { freqInterval: 0, subdayType: 0, subdayInterval: 0, relativeInterval: 0, recurrence: 0 },
  128: { freqInterval: 0, subdayType: 0, subdayInterval: 0, relativeInterval: 0, recurrence: 0 },
};

const newSchedule = (name: string): AgentSchedule => ({
  id: 0,
  name,
  enabled: true,
  freqType: 4,
  freqInterval: 1,
  subdayType: 1,
  subdayInterval: 0,
  relativeInterval: 0,
  recurrence: 0,
  startDate: today(),
  endDate: FOREVER,
  startTime: 20000,
  endTime: 235959,
  shared: 0,
});

/** 新建代理作业的内容，带一个空的 T-SQL 步骤。 */
export const newAgent = (info: JobInfo, database: string, stepName: string): AgentDef => ({
  category: info.classes.find((c) => c === "[Uncategorized (Local)]") ?? "",
  startStep: 1,
  steps: [newStep(stepName, database)],
  schedules: [],
});

function Section({ title, extra, children }: { title: string; extra?: ReactNode; children: ReactNode }) {
  return (
    <div className="border-b border-line px-4 py-3 last:border-b-0">
      <div className="mb-2.5 flex items-center gap-3 text-xs font-medium text-muted">
        {title}
        {extra}
      </div>
      {children}
    </div>
  );
}

interface FormProps {
  def: JobDef;
  agent: AgentDef;
  set: (patch: Partial<JobDef>) => void;
}

/** 名称、所有者、类别和说明。 */
export function AgentGeneral({ info, def, agent, isNew, set }: FormProps & { info: JobInfo; isNew: boolean }) {
  const { t } = useI18n();
  return (
    <Section title={t("jobs.job")}>
      <div className="grid max-w-3xl grid-cols-2 gap-3">
        <Field label={t("jobs.name")}>
          <Input value={def.name} autoFocus={isNew} onChange={(e) => set({ name: e.target.value })} />
        </Field>
        <Field label={t("jobs.owner")} hint={t("jobs.agent.ownerHint")}>
          <ComboInput value={def.owner} options={withCurrent(info.owners, def.owner)} onChange={(owner) => set({ owner })} />
        </Field>
        <Field label={t("jobs.agent.category")}>
          <Select
            value={agent.category}
            options={withCurrent(info.classes, agent.category).map((v) => ({ value: v, label: v }))}
            onChange={(category) => set({ agent: { ...agent, category } })}
          />
        </Field>
        <Field label={t("users.comment")} className="col-span-2">
          <TextArea className="h-20" value={def.comments} onChange={(e) => set({ comments: e.target.value })} />
        </Field>
      </div>
      <div className="mt-3 max-w-3xl">
        <SwitchRow title={t("jobs.enabled")} desc={t("jobs.enabledDesc")} checked={def.enabled} onChange={(enabled) => set({ enabled })} />
      </div>
    </Section>
  );
}

/** 步骤：上面是列表，下面编辑选中的一步。 */
export function AgentSteps({ conn, info, agent, onSave, set }: Omit<FormProps, "def"> & { conn: ConnView; info: JobInfo; onSave: () => void }) {
  const { t } = useI18n();
  const db = useDb();
  const { settings } = useSettings();
  const [at, setAt] = useState(0);
  /** 选中的步骤或顺序变化后加一，让编辑器用新的内容重建。 */
  const [rev, setRev] = useState(0);
  const { steps } = agent;
  const step = steps[at];
  const select = (i: number) => {
    setAt(i);
    setRev((n) => n + 1);
  };
  const update = (patch: Partial<AgentStep>) => set({ agent: { ...agent, steps: steps.map((s, i) => (i === at ? { ...s, ...patch } : s)) } });

  /** 换成新的顺序，order 是各步原来的位置；转到的步骤跟着换，转到的步骤没有了就改成结束。 */
  const reorder = (order: number[], focus: number) => {
    const place = (n: number) => order.indexOf(n - 1) + 1;
    const fix = (action: AgentAction, target: number, gone: AgentAction): [AgentAction, number] => {
      if (action !== 4) return [action, 0];
      const n = place(target);
      return n ? [4, n] : [gone, 0];
    };
    const next = order.map((i) => {
      const s = steps[i];
      const [onSuccess, onSuccessStep] = fix(i === steps.length - 1 && s.onSuccess === 1 ? 3 : s.onSuccess, s.onSuccessStep, 3);
      const [onFail, onFailStep] = fix(s.onFail, s.onFailStep, 2);
      return { ...s, onSuccess, onSuccessStep, onFail, onFailStep };
    });
    set({ agent: { ...agent, steps: next, startStep: place(agent.startStep) || 1 } });
    select(Math.max(0, focus));
  };
  const move = (i: number, by: number) => {
    const order = steps.map((_, k) => k);
    [order[i], order[i + by]] = [order[i + by], order[i]];
    reorder(order, i + by);
  };
  const add = () => {
    const database = step?.database || db.states[conn.id]?.info?.database || "master";
    // 原来的最后一步读回来是以成功结束，后面有了新的一步就接着执行。
    const last = steps.length - 1;
    set({
      agent: {
        ...agent,
        startStep: agent.startStep || 1,
        steps: [...steps.map((s, i) => (i === last && s.onSuccess === 1 ? { ...s, onSuccess: 3 as const } : s)), newStep(t("jobs.agent.stepName", { n: steps.length + 1 }), database)],
      },
    });
    select(steps.length);
  };

  const actionLabel = (action: AgentAction, target: number, last: boolean) =>
    action === 4 ? t("jobs.agent.goto", { n: target }) : t(action === 1 || (action === 3 && last) ? "jobs.agent.quitSuccess" : action === 2 ? "jobs.agent.quitFail" : "jobs.agent.next");
  const actionField = (label: MessageKey, action: AgentAction, target: number, onChange: (a: AgentAction, n: number) => void) => (
    <Field label={t(label)}>
      <Select
        value={action === 4 ? `4:${target}` : String(action)}
        options={[
          ...([3, 1, 2] as const).map((a) => ({ value: String(a), label: t(a === 3 ? "jobs.agent.next" : a === 1 ? "jobs.agent.quitSuccess" : "jobs.agent.quitFail") })),
          ...steps.map((s, i) => ({ value: `4:${i + 1}`, label: `${t("jobs.agent.goto", { n: i + 1 })} · ${s.name}` })).filter((_, i) => i !== at),
        ]}
        onChange={(v) => {
          const [a, n] = v.split(":");
          onChange(Number(a) as AgentAction, Number(n ?? 0));
        }}
      />
    </Field>
  );
  const tsql = step?.subsystem.toUpperCase() === "TSQL";

  return (
    <>
      <Section
        title={t("jobs.page.steps")}
        extra={
          <Button size="sm" icon={<Plus size={13} />} onClick={add}>
            {t("jobs.agent.addStep")}
          </Button>
        }
      >
        {!steps.length ? (
          <div className="py-3 text-xs text-muted">{t("jobs.agent.noSteps")}</div>
        ) : (
          <div className="rounded-lg border border-line">
            {steps.map((s, i) => (
              <div
                key={i}
                className={cx("flex h-9 cursor-pointer items-center gap-2 border-b border-line px-3 text-[13px] last:border-b-0", i === at ? "bg-accent/10" : "hover:bg-subtle/60")}
                onClick={() => i !== at && select(i)}
              >
                <span className="w-5 shrink-0 text-right text-xs text-muted">{i + 1}</span>
                <span className="min-w-0 truncate">{s.name || "—"}</span>
                <Tag>{s.subsystem}</Tag>
                {agent.startStep === i + 1 && steps.length > 1 && <Tag outline>{t("jobs.agent.start")}</Tag>}
                <span className="flex-1" />
                <span className="hidden shrink-0 truncate text-xs text-muted lg:block">
                  {t("jobs.agent.outcomes", { success: actionLabel(s.onSuccess, s.onSuccessStep, i + 1 === steps.length), fail: actionLabel(s.onFail, s.onFailStep, i + 1 === steps.length) })}
                </span>
                <span className="flex shrink-0" onClick={(e) => e.stopPropagation()}>
                  <IconButton label={t("jobs.agent.moveUp")} size="sm" disabled={i === 0} onClick={() => move(i, -1)}>
                    <ArrowUp size={14} />
                  </IconButton>
                  <IconButton label={t("jobs.agent.moveDown")} size="sm" disabled={i + 1 === steps.length} onClick={() => move(i, 1)}>
                    <ArrowDown size={14} />
                  </IconButton>
                  <IconButton
                    label={t("jobs.agent.removeStep")}
                    size="sm"
                    tone="danger"
                    onClick={() => reorder(steps.map((_, k) => k).filter((k) => k !== i), i < at || at === steps.length - 1 ? at - 1 : at)}
                  >
                    <Trash2 size={14} />
                  </IconButton>
                </span>
              </div>
            ))}
          </div>
        )}
      </Section>
      {step && (
        <Section title={t("jobs.agent.step", { n: at + 1 })}>
          <div className="grid max-w-3xl grid-cols-2 gap-3">
            <Field label={t("jobs.agent.stepLabel")}>
              <Input value={step.name} onChange={(e) => update({ name: e.target.value })} />
            </Field>
            <Field label={t("jobs.type")}>
              <Select
                value={step.subsystem}
                options={withCurrent(info.types, step.subsystem).map((v) => ({ value: v, label: v === "TSQL" ? "T-SQL" : v }))}
                onChange={(subsystem) => {
                  update({ subsystem });
                  setRev((n) => n + 1);
                }}
              />
            </Field>
            {tsql ? (
              <>
                <Field label={t("users.database")}>
                  <ComboInput value={step.database} options={withCurrent(info.databases, step.database)} onChange={(database) => update({ database })} />
                </Field>
                <Field label={t("jobs.agent.runAs")} hint={t("jobs.agent.runAsHint")}>
                  <Input value={step.databaseUser} onChange={(e) => update({ databaseUser: e.target.value })} />
                </Field>
              </>
            ) : (
              <Field label={t("jobs.agent.proxy")} hint={t("jobs.agent.proxyHint")}>
                <ComboInput value={step.proxy} options={info.credentials} emptyLabel={t("jobs.agent.noProxy")} onChange={(proxy) => update({ proxy })} />
              </Field>
            )}
          </div>
          <Field label={t("jobs.agent.command")} className="mt-3">
            {tsql ? (
              <div className="h-72 overflow-hidden rounded-lg border border-line">
                <SqlEditor
                  key={`${rev}:${at}`}
                  kind={conn.kind}
                  initial={step.command}
                  tables={{}}
                  fontSize={settings?.editor.fontSize ?? 13}
                  fontFamily={settings?.editor.fontFamily}
                  onChange={(command) => update({ command })}
                  onRun={() => {}}
                  onRunAll={() => {}}
                  onSave={onSave}
                />
              </div>
            ) : (
              <TextArea className="h-48 font-mono" value={step.command} onChange={(e) => update({ command: e.target.value })} />
            )}
          </Field>
          <div className="mt-3 grid max-w-3xl grid-cols-2 gap-3">
            {actionField("jobs.agent.onSuccess", step.onSuccess, step.onSuccessStep, (onSuccess, onSuccessStep) => update({ onSuccess, onSuccessStep }))}
            {actionField("jobs.agent.onFail", step.onFail, step.onFailStep, (onFail, onFailStep) => update({ onFail, onFailStep }))}
            <Field label={t("jobs.agent.retries")}>
              <Input type="number" min={0} value={step.retries} onChange={(e) => update({ retries: count(e.target.value) })} />
            </Field>
            <Field label={t("jobs.agent.retryInterval")}>
              <Input type="number" min={0} value={step.retryInterval} onChange={(e) => update({ retryInterval: count(e.target.value) })} />
            </Field>
            <Field label={t("jobs.agent.outputFile")} hint={t("jobs.agent.outputFileHint")} className="col-span-2">
              <Input mono value={step.outputFile} onChange={(e) => update({ outputFile: e.target.value })} />
            </Field>
          </div>
          {steps.length > 1 && (
            <div className="mt-3 max-w-3xl">
              <SwitchRow
                title={t("jobs.agent.startHere")}
                desc={t("jobs.agent.startHereDesc")}
                checked={agent.startStep === at + 1}
                disabled={agent.startStep === at + 1}
                onChange={() => set({ agent: { ...agent, startStep: at + 1 } })}
              />
            </div>
          )}
        </Section>
      )}
    </>
  );
}

const FREQ_TYPES = [1, 4, 8, 16, 32, 64, 128] as const;
const SUBDAY_TYPES = [1, 2, 4, 8] as const;
const WEEKDAYS = [2, 3, 4, 5, 6, 7, 1] as const;
const RELATIVES = [1, 2, 4, 8, 16] as const;

/** 计划：一个作业可以有几个，各自按天、周、月重复，或只执行一次。 */
export function AgentSchedules({ agent, set }: Omit<FormProps, "def">) {
  const { t } = useI18n();
  const { schedules } = agent;
  const change = (list: AgentSchedule[]) => set({ agent: { ...agent, schedules: list } });
  const add = () => {
    // 同一个作业里计划不重名。
    let n = schedules.length + 1;
    while (schedules.some((s) => s.name === t("jobs.agent.scheduleName", { n }))) n++;
    change([...schedules, newSchedule(t("jobs.agent.scheduleName", { n }))]);
  };
  return (
    <Section
      title={t("jobs.when")}
      extra={
        <Button size="sm" icon={<Plus size={13} />} onClick={add}>
          {t("jobs.agent.addSchedule")}
        </Button>
      }
    >
      {!schedules.length ? (
        <Empty icon={<CalendarPlus size={22} />} title={t("jobs.agent.noSchedules")} compact />
      ) : (
        <div className="grid max-w-3xl gap-3">
          {schedules.map((s, i) => (
            <Schedule
              key={s.id || `new${i}`}
              value={s}
              onChange={(patch) => change(schedules.map((x, k) => (k === i ? { ...x, ...patch } : x)))}
              onRemove={() => change(schedules.filter((_, k) => k !== i))}
            />
          ))}
        </div>
      )}
    </Section>
  );
}

function Schedule({ value: s, onChange, onRemove }: { value: AgentSchedule; onChange: (patch: Partial<AgentSchedule>) => void; onRemove: () => void }) {
  const { t } = useI18n();
  const repeated = REPEATED.includes(s.freqType);
  const number = (label: MessageKey, key: "freqInterval" | "recurrence" | "subdayInterval", max?: number) => (
    <Field label={t(label)}>
      <Input type="number" min={1} max={max} value={s[key]} onChange={(e) => onChange({ [key]: Math.min(max ?? Number.MAX_SAFE_INTEGER, count(e.target.value, 1)) })} />
    </Field>
  );
  const time = (label: MessageKey, key: "startTime" | "endTime") => (
    <Field label={t(label)}>
      <Input type="time" step={1} value={timeText(s[key])} onChange={(e) => onChange({ [key]: timeNumber(e.target.value) })} />
    </Field>
  );
  return (
    <div className="rounded-lg border border-line">
      <div className="flex items-center gap-2 border-b border-line bg-subtle/40 px-3 py-1.5">
        <Input className="h-7.5 max-w-72 text-[13px]" value={s.name} placeholder={t("jobs.agent.scheduleLabel")} onChange={(e) => onChange({ name: e.target.value })} />
        {s.shared > 0 && (
          <span title={t("jobs.agent.sharedHint")}>
            <Tag outline>{t("jobs.agent.shared", { count: s.shared })}</Tag>
          </span>
        )}
        <span className="flex-1" />
        <label className="flex cursor-pointer items-center gap-1.5 text-[13px]">
          <input type="checkbox" className="accent-[var(--color-accent)]" checked={s.enabled} onChange={(e) => onChange({ enabled: e.target.checked })} />
          {t("jobs.enabled")}
        </label>
        <IconButton label={t("jobs.agent.removeSchedule")} size="sm" tone="danger" onClick={onRemove}>
          <Trash2 size={14} />
        </IconButton>
      </div>
      <div className="grid grid-cols-2 gap-3 px-3 py-3">
        <Field label={t("jobs.repeat")} className="col-span-2">
          <Select
            className="max-w-72"
            value={String(s.freqType)}
            options={FREQ_TYPES.map((v) => ({ value: String(v), label: t(`jobs.agent.freq.${v}`) }))}
            onChange={(v) => onChange({ freqType: Number(v), ...FREQUENCY[v] })}
          />
        </Field>
        {s.freqType === 1 && (
          <>
            <Field label={t("jobs.agent.date")}>
              <Input type="date" value={dateText(s.startDate)} onChange={(e) => onChange({ startDate: dateNumber(e.target.value) })} />
            </Field>
            {time("jobs.agent.time", "startTime")}
          </>
        )}
        {s.freqType === 4 && number("jobs.agent.everyDays", "freqInterval", 365)}
        {s.freqType === 8 && (
          <>
            {number("jobs.agent.everyWeeks", "recurrence", 100)}
            <Field label={t("jobs.agent.weekdays")} error={s.freqInterval ? undefined : t("jobs.agent.weekdaysEmpty")}>
              <div className="flex h-8.5 flex-wrap items-center gap-x-3">
                {WEEKDAYS.map((d) => {
                  const bit = 1 << (d - 1);
                  return (
                    <label key={d} className="flex cursor-pointer items-center gap-1 text-[13px]">
                      <input type="checkbox" className="accent-[var(--color-accent)]" checked={(s.freqInterval & bit) !== 0} onChange={() => onChange({ freqInterval: s.freqInterval ^ bit })} />
                      {t(`jobs.agent.day.${d}`)}
                    </label>
                  );
                })}
              </div>
            </Field>
          </>
        )}
        {s.freqType === 16 && (
          <>
            {number("jobs.agent.everyMonths", "recurrence", 60)}
            {number("jobs.agent.monthDay", "freqInterval", 31)}
          </>
        )}
        {s.freqType === 32 && (
          <>
            {number("jobs.agent.everyMonths", "recurrence", 60)}
            <Field label={t("jobs.agent.monthWeekday")}>
              <div className="grid grid-cols-2 gap-2">
                <Select value={String(s.relativeInterval)} options={RELATIVES.map((v) => ({ value: String(v), label: t(`jobs.agent.relative.${v}`) }))} onChange={(v) => onChange({ relativeInterval: Number(v) })} />
                <Select
                  value={String(s.freqInterval)}
                  options={([...WEEKDAYS, 8, 9, 10] as const).map((v) => ({ value: String(v), label: t(`jobs.agent.day.${v}`) }))}
                  onChange={(v) => onChange({ freqInterval: Number(v) })}
                />
              </div>
            </Field>
          </>
        )}
        {repeated && (
          <>
            <Field label={t("jobs.agent.inDay")}>
              <Select
                value={String(s.subdayType)}
                options={SUBDAY_TYPES.map((v) => ({ value: String(v), label: t(`jobs.agent.subday.${v}`) }))}
                onChange={(v) => onChange({ subdayType: Number(v), subdayInterval: v === "1" ? 0 : s.subdayInterval || (v === "2" ? 30 : v === "4" ? 10 : 1) })}
              />
            </Field>
            {s.subdayType === 1 ? (
              time("jobs.agent.time", "startTime")
            ) : (
              <>
                {number("jobs.agent.interval", "subdayInterval")}
                {time("jobs.agent.from", "startTime")}
                {time("jobs.agent.to", "endTime")}
              </>
            )}
            <Field label={t("jobs.agent.startDate")}>
              <Input type="date" value={dateText(s.startDate)} onChange={(e) => onChange({ startDate: dateNumber(e.target.value) || today() })} />
            </Field>
            <Field label={t("jobs.agent.endDate")} hint={t("jobs.endHint")}>
              <Input type="date" value={s.endDate === FOREVER ? "" : dateText(s.endDate)} onChange={(e) => onChange({ endDate: dateNumber(e.target.value) || FOREVER })} />
            </Field>
          </>
        )}
      </div>
    </div>
  );
}