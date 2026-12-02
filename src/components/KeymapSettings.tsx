import { Plus, RotateCcw, Search, X } from "lucide-react";
import { useEffect, useState } from "react";
import { MOD } from "../lib/format";
import { useI18n } from "../lib/i18n";
import {
  checkKey,
  commandLabel,
  COMMANDS,
  commandScope,
  defaultKeys,
  eventKey,
  keyLabel,
  keymapOverrides,
  SCOPES,
  scopeLabel,
  scopesOverlap,
  useKeymap,
  type CommandId,
  type Keymap,
} from "../lib/keys";
import { useSettings, useToast } from "../lib/store";
import { Button, Card, cx, IconButton, Input } from "./ui";

/** 与后端 config.rs 的 KEYMAP_MAX_KEYS 一致。 */
const MAX_KEYS = 8;

/** 设置页里的快捷键列表：按范围分组，可以搜索、录入新按键、删除、恢复默认。 */
export default function KeymapSettings() {
  const { t, locale } = useI18n();
  const { save } = useSettings();
  const toast = useToast();
  const km = useKeymap();
  const [query, setQuery] = useState("");
  const [recording, setRecording] = useState<CommandId | null>(null);
  const changed = keymapOverrides(km);

  const commit = (next: Keymap) => save({ keymap: keymapOverrides(next) }).catch(toast.error);

  /** 给命令加上按键；范围重叠的其他命令用了这个按键时从它们那里去掉。 */
  const assign = (id: CommandId, key: string) => {
    const bad = checkKey(key);
    if (bad) {
      toast.error(t(bad === "reserved" ? "keys.reserved" : "keys.needModifier", { key: keyLabel(key), mod: MOD }));
      return;
    }
    if (km[id].includes(key)) return;
    const next = { ...km, [id]: [...km[id], key] };
    const moved: string[] = [];
    for (const c of COMMANDS) {
      if (c.id === id || !scopesOverlap(c.scope, commandScope(id)) || !next[c.id].includes(key)) continue;
      next[c.id] = next[c.id].filter((k) => k !== key);
      moved.push(t(commandLabel(c.id)));
    }
    if (moved.length) toast.info(t("keys.moved", { key: keyLabel(key), names: new Intl.ListFormat(locale).format(moved) }));
    commit(next);
  };

  // 录入时拦下所有按键，Esc 取消；点击别处或窗口失去焦点也取消。
  useEffect(() => {
    if (!recording) return;
    const onKey = (e: KeyboardEvent) => {
      e.preventDefault();
      e.stopImmediatePropagation();
      if (e.key === "Escape" && !e.ctrlKey && !e.metaKey && !e.altKey && !e.shiftKey) return setRecording(null);
      const key = eventKey(e);
      if (!key) return;
      setRecording(null);
      assign(recording, key);
    };
    const cancel = () => setRecording(null);
    window.addEventListener("keydown", onKey, true);
    window.addEventListener("mousedown", cancel, true);
    window.addEventListener("blur", cancel);
    return () => {
      window.removeEventListener("keydown", onKey, true);
      window.removeEventListener("mousedown", cancel, true);
      window.removeEventListener("blur", cancel);
    };
  }, [recording, km]);

  const q = query.trim().toLowerCase();
  const shown = COMMANDS.filter(
    (c) => !q || t(commandLabel(c.id)).toLowerCase().includes(q) || km[c.id].some((k) => keyLabel(k).toLowerCase().includes(q)),
  );

  return (
    <section id="settings-keys">
      <div className="mb-2 flex items-center gap-2 px-1">
        <h2 className="flex-1 text-xs font-semibold tracking-wide text-muted">{t("keys.title")}</h2>
        <div className="w-48">
          <Input
            className="h-7 text-xs"
            placeholder={t("keys.search")}
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            suffix={<Search size={13} className="mr-1.5 text-muted" />}
          />
        </div>
        <Button size="sm" variant="ghost" icon={<RotateCcw size={13} />} disabled={!Object.keys(changed).length} onClick={() => save({ keymap: {} }).catch(toast.error)}>
          {t("keys.resetAll")}
        </Button>
      </div>
      <Card className="divide-y divide-line">
        {SCOPES.map((scope) => {
          const list = shown.filter((c) => c.scope === scope);
          if (!list.length) return null;
          return (
            <div key={scope}>
              <div className="bg-subtle/50 px-4 py-1.5 text-xs font-medium text-muted">{t(scopeLabel(scope))}</div>
              {list.map(({ id }) => {
                const keys = km[id];
                const mine = recording === id;
                return (
                  <div key={id} className="flex min-h-11 items-center gap-2 border-t border-line/60 px-4 py-1.5">
                    <div className="flex min-w-0 flex-1 items-center gap-1.5 text-sm">
                      <span className="truncate">{t(commandLabel(id))}</span>
                      {id in changed && <span className="size-1.5 shrink-0 rounded-full bg-accent" title={t("keys.changed")} />}
                    </div>
                    <div className="flex flex-wrap items-center justify-end gap-1.5">
                      {keys.map((k) => (
                        <kbd key={k} className="group inline-flex h-6 items-center gap-1 rounded border border-line bg-surface pr-1 pl-1.5 font-mono text-[11px]">
                          {keyLabel(k)}
                          <button
                            type="button"
                            title={t("keys.remove")}
                            className="rounded text-muted opacity-0 group-hover:opacity-100 hover:text-red-600"
                            onClick={() => commit({ ...km, [id]: keys.filter((x) => x !== k) })}
                          >
                            <X size={11} />
                          </button>
                        </kbd>
                      ))}
                      {mine ? (
                        <span className="inline-flex h-6 items-center rounded border border-accent px-1.5 text-[11px] text-accent">{t("keys.press")}</span>
                      ) : (
                        !keys.length && <span className="text-xs text-muted">{t("keys.none")}</span>
                      )}
                    </div>
                    <IconButton
                      size="sm"
                      label={t("keys.add")}
                      className={cx(mine && "bg-subtle text-ink")}
                      disabled={keys.length >= MAX_KEYS}
                      onClick={() => setRecording(id)}
                    >
                      <Plus size={14} />
                    </IconButton>
                    <IconButton size="sm" label={t("keys.reset")} disabled={!(id in changed)} onClick={() => commit({ ...km, [id]: defaultKeys(id) })}>
                      <RotateCcw size={13} />
                    </IconButton>
                  </div>
                );
              })}
            </div>
          );
        })}
        {!shown.length && <div className="px-4 py-6 text-center text-xs text-muted">{t("keys.noMatch")}</div>}
      </Card>
      <p className="mt-2 px-1 text-xs text-muted">{t("keys.hint", { mod: MOD })}</p>
    </section>
  );
}
