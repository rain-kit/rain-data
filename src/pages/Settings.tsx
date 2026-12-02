import { ArrowLeft, ArrowUpCircle, Database, Keyboard, Monitor, Moon, RefreshCw, Settings2, Sun } from "lucide-react";
import { useEffect, useState, type ReactNode } from "react";
import FontSelect from "../components/FontSelect";
import KeymapSettings from "../components/KeymapSettings";
import PageHeader from "../components/PageHeader";
import { Button, Card, cx, Input, Segmented, Select, Switch } from "../components/ui";
import { useI18n, type Language } from "../lib/i18n";
import { useSettings, useToast, useUpdate } from "../lib/store";
import type { DataSettings, EditorSettings, SettingsInput, ThemeMode } from "../lib/types";

/** 与后端 config.rs 的范围一致。 */
const FONT_SIZES = Array.from({ length: 25 }, (_, i) => i + 8);
const PAGE_SIZES = [100, 200, 500, 1000, 2000, 5000, 10000];
const MAX_ROWS = [1000, 10000, 50000, 100000, 500000, 1000000];
const NULL_TEXT_MAX = 20;

/** 输入完成（失焦或回车）后才保存。 */
function TextInput({ value, placeholder, maxLength, mono, onCommit }: { value: string; placeholder?: string; maxLength?: number; mono?: boolean; onCommit: (v: string) => void }) {
  const [v, setV] = useState(value);
  useEffect(() => setV(value), [value]);
  const commit = (raw: string) => raw.trim() !== value && onCommit(raw.trim());
  return (
    <div className="w-56 shrink-0">
      <Input
        mono={mono}
        placeholder={placeholder}
        maxLength={maxLength}
        value={v}
        onChange={(e) => setV(e.target.value)}
        onBlur={(e) => commit(e.currentTarget.value)}
        onKeyDown={(e) => e.key === "Enter" && e.currentTarget.blur()}
      />
    </div>
  );
}

function Group({ title, children }: { title: string; children: ReactNode }) {
  return (
    <section>
      <h2 className="mb-2 px-1 text-xs font-semibold tracking-wide text-muted">{title}</h2>
      <Card className="divide-y divide-line [&>*]:px-4 [&>*]:py-3.5">{children}</Card>
    </section>
  );
}

function Row({ title, desc, children }: { title: string; desc?: ReactNode; children: ReactNode }) {
  return (
    <div className="flex items-center gap-4">
      <div className="min-w-0 flex-1">
        <div className="text-sm">{title}</div>
        {desc && <div className="mt-0.5 truncate text-xs text-muted">{desc}</div>}
      </div>
      {children}
    </div>
  );
}

/** 配置文件里手动改成的值不在预设里时也显示出来。 */
const withValue = (list: number[], v: number) => (list.includes(v) ? list : [...list, v].sort((a, b) => a - b));

type Section = "system" | "data" | "keys";

/** 离开设置页再回来时停在上次看的分类。 */
let lastSection: Section = "system";

/** 打开设置时可以直接进入的分类。 */
export type SettingsSection = Section;

export default function Settings({ section, onBack }: { section?: SettingsSection | null; onBack: () => void }) {
  const { t } = useI18n();
  const { settings: s, save } = useSettings();
  const toast = useToast();
  const { info: updateInfo, checking, check, setDialogOpen } = useUpdate();
  const [currentId, setCurrentId] = useState<Section>(section ?? lastSection);
  const newVersion = updateInfo?.hasUpdate ? updateInfo.latest : undefined;
  // 从欢迎页等入口指定分类时，进来就停在那一页，离开后再回来也还在。
  useEffect(() => {
    if (!section) return;
    lastSection = section;
    setCurrentId(section);
  }, [section]);
  const header = (
    <PageHeader
      title={t("nav.settings")}
      actions={
        <Button variant="ghost" icon={<ArrowLeft size={15} />} onClick={onBack}>
          {t("nav.main")}
        </Button>
      }
    />
  );
  if (!s) return header;

  const update = (patch: Partial<SettingsInput>) => save(patch).catch(toast.error);
  const updateEditor = (patch: Partial<EditorSettings>) => update({ editor: { ...s.editor, ...patch } });
  const updateData = (patch: Partial<DataSettings>) => update({ data: { ...s.data, ...patch } });

  const system = (
    <>
      <Group title={t("settings.appearance")}>
        <Row title={t("settings.theme")}>
          <Segmented<ThemeMode>
            value={s.theme}
            onChange={(theme) => update({ theme })}
            options={[
              { value: "system", label: <><Monitor size={14} />{t("settings.theme.system")}</> },
              { value: "light", label: <><Sun size={14} />{t("settings.theme.light")}</> },
              { value: "dark", label: <><Moon size={14} />{t("settings.theme.dark")}</> },
            ]}
          />
        </Row>
        <Row title={t("settings.language")}>
          <Select<Language>
            className="w-36"
            value={s.language}
            onChange={(language) => update({ language })}
            options={[
              { value: "system", label: t("settings.language.system") },
              { value: "zh-CN", label: "简体中文" },
              { value: "zh-TW", label: "繁體中文" },
              { value: "en", label: "English" },
            ]}
          />
        </Row>
      </Group>

      <Group title={t("settings.editor")}>
        <Row title={t("settings.fontFamily")} desc={t("settings.fontFamilyDesc")}>
          <FontSelect value={s.editor.fontFamily} onChange={(fontFamily) => updateEditor({ fontFamily })} />
        </Row>
        <Row title={t("settings.fontSize")} desc={t("settings.fontSizeDesc")}>
          <Select
            className="w-24"
            value={String(s.editor.fontSize)}
            onChange={(v) => updateEditor({ fontSize: Number(v) })}
            options={FONT_SIZES.map((n) => ({ value: String(n), label: String(n) }))}
          />
        </Row>
        <Row title={t("settings.restoreTabs")} desc={t("settings.restoreTabsDesc")}>
          <Switch checked={s.editor.restoreTabs} label={t("settings.restoreTabs")} onChange={(restoreTabs) => updateEditor({ restoreTabs })} />
        </Row>
      </Group>

      <Group title={t("settings.about")}>
        <Row title="Rain Data" desc={newVersion ? t("update.found", { version: newVersion }) : t("settings.aboutDesc")}>
          <div className="flex items-center gap-3">
            <span className="relative font-mono text-xs text-muted">
              v{s.version}
              {newVersion && <span className="absolute -top-1 -right-2 size-2 rounded-full bg-red-500" />}
            </span>
            <Button
              size="sm"
              icon={<RefreshCw size={13} className={checking ? "animate-spin" : undefined} />}
              disabled={checking}
              onClick={check}
              title={updateInfo?.checkedAt && t("update.lastChecked", { time: new Date(updateInfo.checkedAt).toLocaleString() })}
            >
              {t(checking ? "update.checking" : "update.check")}
            </Button>
            {newVersion && (
              <Button size="sm" variant="primary" icon={<ArrowUpCircle size={13} />} onClick={() => setDialogOpen(true)}>
                {t("update.update")}
              </Button>
            )}
          </div>
        </Row>
        <Row title={t("settings.dataDir")} desc={<span className="font-mono">{s.dataDir}</span>}>
          <span />
        </Row>
      </Group>
    </>
  );

  const data = (
    <Group title={t("settings.data")}>
      <Row title={t("settings.pageSize")} desc={t("settings.pageSizeDesc")}>
        <Select
          className="w-32"
          value={String(s.data.pageSize)}
          onChange={(v) => updateData({ pageSize: Number(v) })}
          options={withValue(PAGE_SIZES, s.data.pageSize).map((n) => ({ value: String(n), label: n.toLocaleString() }))}
        />
      </Row>
      <Row title={t("settings.maxRows")} desc={t("settings.maxRowsDesc")}>
        <Select
          className="w-32"
          value={String(s.data.maxRows)}
          onChange={(v) => updateData({ maxRows: Number(v) })}
          options={withValue(MAX_ROWS, s.data.maxRows).map((n) => ({ value: String(n), label: n.toLocaleString() }))}
        />
      </Row>
      <Row title={t("settings.nullText")} desc={t("settings.nullTextDesc")}>
        <TextInput mono value={s.data.nullText} maxLength={NULL_TEXT_MAX} onCommit={(nullText) => updateData({ nullText })} />
      </Row>
    </Group>
  );

  const sections: { id: Section; icon: ReactNode; label: string; badge?: boolean; content: ReactNode }[] = [
    { id: "system", icon: <Settings2 size={15} />, label: t("settings.system"), badge: !!newVersion, content: system },
    { id: "data", icon: <Database size={15} />, label: t("settings.data"), content: data },
    { id: "keys", icon: <Keyboard size={15} />, label: t("keys.title"), content: <KeymapSettings /> },
  ];
  const current = sections.find((x) => x.id === currentId) ?? sections[0];

  return (
    <>
      {header}
      <div className="flex min-h-0 flex-1 gap-6 px-6">
        <nav className="flex w-48 shrink-0 flex-col gap-0.5">
          {sections.map((x) => (
            <button
              key={x.id}
              onClick={() => {
                lastSection = x.id;
                setCurrentId(x.id);
              }}
              className={cx(
                "flex h-8 items-center gap-2 rounded-lg px-2.5 text-left text-sm transition-colors",
                x.id === current.id ? "bg-subtle font-medium text-ink" : "text-muted hover:bg-subtle hover:text-ink",
              )}
            >
              {x.icon}
              <span className="min-w-0 flex-1 truncate">{x.label}</span>
              {x.badge && <span className="size-2 shrink-0 rounded-full bg-red-500" />}
            </button>
          ))}
        </nav>
        <div className="min-h-0 min-w-0 flex-1 overflow-y-auto pb-8">
          <div className="flex max-w-2xl flex-col gap-6">{current.content}</div>
        </div>
      </div>
    </>
  );
}
