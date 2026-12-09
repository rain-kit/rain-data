import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { connApi, errorMessage, events, keyApi, settingsApi, sshApi, updateApi } from "./api";
import { DbProvider } from "./db";
import { setLanguage, t } from "./i18n";
import { KvProvider } from "./kvStore";
import type { ConnView, DbGroup, ProxyInput, Settings, SettingsInput, SshKey, SshView, UpdateInfo } from "./types";

// ---------- 提示 ----------

export interface Toast {
  id: number;
  kind: "success" | "error" | "info";
  text: string;
}

interface ToastCtx {
  toasts: Toast[];
  success: (text: string) => void;
  error: (e: unknown) => void;
  info: (text: string) => void;
  dismiss: (id: number) => void;
}

const ToastContext = createContext<ToastCtx>(null!);
export const useToast = () => useContext(ToastContext);

function ToastProvider({ children }: { children: ReactNode }) {
  const [toasts, setToasts] = useState<Toast[]>([]);
  const seq = useRef(0);
  const dismiss = useCallback((id: number) => setToasts((l) => l.filter((t) => t.id !== id)), []);
  const push = useCallback(
    (kind: Toast["kind"], text: string) => {
      const id = ++seq.current;
      setToasts((l) => [...l.slice(-3), { id, kind, text }]);
      setTimeout(() => dismiss(id), kind === "error" ? 6000 : 3000);
    },
    [dismiss],
  );
  const value = useMemo<ToastCtx>(
    () => ({
      toasts,
      dismiss,
      success: (t) => push("success", t),
      info: (t) => push("info", t),
      error: (e) => push("error", errorMessage(e)),
    }),
    [toasts, push, dismiss],
  );
  return <ToastContext.Provider value={value}>{children}</ToastContext.Provider>;
}

// ---------- 设置与主题 ----------

interface SettingsCtx {
  settings: Settings | null;
  dark: boolean;
  save: (patch: Partial<SettingsInput>) => Promise<void>;
  saveProxy: (input: ProxyInput) => Promise<void>;
}

const SettingsContext = createContext<SettingsCtx>(null!);
export const useSettings = () => useContext(SettingsContext);

function useSystemDark() {
  const [dark, setDark] = useState(() => matchMedia("(prefers-color-scheme: dark)").matches);
  useEffect(() => {
    const mq = matchMedia("(prefers-color-scheme: dark)");
    const fn = () => setDark(mq.matches);
    mq.addEventListener("change", fn);
    return () => mq.removeEventListener("change", fn);
  }, []);
  return dark;
}

function SettingsProvider({ children }: { children: ReactNode }) {
  const toast = useToast();
  const [settings, setSettings] = useState<Settings | null>(null);
  const systemDark = useSystemDark();
  const theme = settings?.theme ?? "system";
  const dark = theme === "dark" || (theme === "system" && systemDark);

  useEffect(() => {
    const load = () => settingsApi.get().then(setSettings).catch(toast.error);
    load();
    return events.onSettingsChanged(load);
  }, []);

  useEffect(() => {
    if (settings) setLanguage(settings.language, settings.systemLanguage);
  }, [settings?.language, settings?.systemLanguage]);

  useEffect(() => {
    document.documentElement.classList.toggle("dark", dark);
    document.documentElement.style.colorScheme = dark ? "dark" : "light";
  }, [dark]);

  const save = useCallback(
    async (patch: Partial<SettingsInput>) => {
      if (!settings) return;
      const input: SettingsInput = {
        theme: settings.theme,
        language: settings.language,
        ...patch,
      };
      setSettings({ ...settings, ...patch });
      try {
        setSettings(await settingsApi.save(input));
      } catch (e) {
        setSettings(settings);
        throw e;
      }
    },
    [settings],
  );

  const saveProxy = useCallback(async (input: ProxyInput) => {
    setSettings(await settingsApi.saveProxy(input));
  }, []);

  const value = useMemo(() => ({ settings, dark, save, saveProxy }), [settings, dark, save, saveProxy]);
  return <SettingsContext.Provider value={value}>{children}</SettingsContext.Provider>;
}

// ---------- 连接 ----------

interface ConnsCtx {
  conns: ConnView[];
  loaded: boolean;
  refresh: () => Promise<void>;
  /** 移到另一个分组并调整顺序，先改本地，拖动时界面不闪动。 */
  move: (id: string, group: string, ids: string[]) => Promise<void>;
  /** 调整顺序（拖动分组时用），先改本地。 */
  reorder: (ids: string[]) => Promise<void>;
  /** 修改一个连接的数据库分组，先改本地。 */
  setDbGroups: (id: string, groups: DbGroup[]) => Promise<void>;
}

const ConnsContext = createContext<ConnsCtx>(null!);
export const useConns = () => useContext(ConnsContext);

/** 关系型数据库的连接：数据传输、结构同步和数据同步只能选择这些。 */
export function useSqlConns() {
  const { conns } = useConns();
  return useMemo(() => conns.filter((c) => c.caps.model === "sql"), [conns]);
}

function ConnsProvider({ children }: { children: ReactNode }) {
  const toast = useToast();
  const [conns, setConns] = useState<ConnView[]>([]);
  const [loaded, setLoaded] = useState(false);

  const refresh = useCallback(async () => {
    try {
      setConns(await connApi.list());
    } catch (e) {
      toast.error(e);
    } finally {
      setLoaded(true);
    }
  }, []);

  useEffect(() => {
    refresh();
    return events.onConnChanged(refresh);
  }, [refresh]);

  const move = useCallback(
    async (id: string, group: string, ids: string[]) => {
      setConns((list) => {
        const rank = new Map(ids.map((id, i) => [id, i]));
        return list
          .map((c) => (c.id === id ? { ...c, group: group || undefined } : c))
          .sort((a, b) => (rank.get(a.id) ?? Infinity) - (rank.get(b.id) ?? Infinity));
      });
      try {
        await connApi.move(id, group, ids);
      } catch (e) {
        toast.error(e);
        refresh();
      }
    },
    [refresh],
  );

  const reorder = useCallback(
    async (ids: string[]) => {
      setConns((list) => {
        const rank = new Map(ids.map((id, i) => [id, i]));
        return [...list].sort((a, b) => (rank.get(a.id) ?? Infinity) - (rank.get(b.id) ?? Infinity));
      });
      try {
        await connApi.reorder(ids);
      } catch (e) {
        toast.error(e);
        refresh();
      }
    },
    [refresh],
  );

  const setDbGroups = useCallback(
    async (id: string, groups: DbGroup[]) => {
      setConns((list) => list.map((c) => (c.id === id ? { ...c, dbGroups: groups } : c)));
      try {
        await connApi.setDbGroups(id, groups);
      } catch (e) {
        toast.error(e);
        refresh();
      }
    },
    [refresh],
  );

  const value = useMemo(() => ({ conns, loaded, refresh, move, reorder, setDbGroups }), [conns, loaded, refresh, move, reorder, setDbGroups]);
  return <ConnsContext.Provider value={value}>{children}</ConnsContext.Provider>;
}

// ---------- SSH 配置 ----------

interface SshCtx {
  profiles: SshView[];
  loaded: boolean;
  refresh: () => Promise<void>;
}

const SshContext = createContext<SshCtx>(null!);
export const useSshProfiles = () => useContext(SshContext);

function SshProvider({ children }: { children: ReactNode }) {
  const toast = useToast();
  const [profiles, setProfiles] = useState<SshView[]>([]);
  const [loaded, setLoaded] = useState(false);

  const refresh = useCallback(async () => {
    try {
      setProfiles(await sshApi.list());
    } catch (e) {
      toast.error(e);
    } finally {
      setLoaded(true);
    }
  }, []);

  useEffect(() => {
    refresh();
    return events.onSshChanged(refresh);
  }, [refresh]);

  const value = useMemo(() => ({ profiles, loaded, refresh }), [profiles, loaded, refresh]);
  return <SshContext.Provider value={value}>{children}</SshContext.Provider>;
}

// ---------- SSH 密钥 ----------

interface KeysCtx {
  keys: SshKey[];
  loaded: boolean;
  refresh: () => Promise<void>;
}

const KeysContext = createContext<KeysCtx>(null!);
export const useKeys = () => useContext(KeysContext);

function KeysProvider({ children }: { children: ReactNode }) {
  const toast = useToast();
  const [keys, setKeys] = useState<SshKey[]>([]);
  const [loaded, setLoaded] = useState(false);

  const refresh = useCallback(async () => {
    try {
      setKeys(await keyApi.list());
    } catch (e) {
      toast.error(e);
    } finally {
      setLoaded(true);
    }
  }, []);

  useEffect(() => {
    refresh();
    return events.onKeysChanged(refresh);
  }, [refresh]);

  const value = useMemo(() => ({ keys, loaded, refresh }), [keys, loaded, refresh]);
  return <KeysContext.Provider value={value}>{children}</KeysContext.Provider>;
}

// ---------- 版本更新 ----------

interface UpdateCtx {
  info: UpdateInfo | null;
  checking: boolean;
  /** 主动检查，结果用提示告知。proxy 为 true 时经设置里的默认代理访问 GitHub。 */
  check: (proxy?: boolean) => Promise<void>;
  installing: boolean;
  /** 下载进度百分比，大小未知时为 null。 */
  progress: number | null;
  install: (proxy?: boolean) => Promise<void>;
  /** 更新窗口（新版本的更新内容和更新按钮） */
  dialogOpen: boolean;
  setDialogOpen: (open: boolean) => void;
}

const UpdateContext = createContext<UpdateCtx>(null!);
export const useUpdate = () => useContext(UpdateContext);

function UpdateProvider({ children }: { children: ReactNode }) {
  const toast = useToast();
  const [info, setInfo] = useState<UpdateInfo | null>(null);
  const [checking, setChecking] = useState(false);
  const [dialogOpen, setDialogOpen] = useState(false);
  const seen = useRef<string | undefined>(undefined);
  const manual = useRef(false);

  useEffect(() => {
    updateApi
      .status()
      .then((u) => {
        seen.current = u.latest;
        setInfo(u);
      })
      .catch(() => {});
    // 后台定时检查发现新版本时提示一次，主动检查的结果由 check 自己提示。
    return events.onUpdate((u) => {
      if (!manual.current && u.hasUpdate && u.latest !== seen.current) toast.info(t("update.found", { version: u.latest ?? "" }));
      seen.current = u.latest;
      setInfo(u);
    });
  }, []);

  const check = useCallback(async (proxy?: boolean) => {
    manual.current = true;
    setChecking(true);
    try {
      const u = await updateApi.check(proxy);
      setInfo(u);
      if (u.hasUpdate) setDialogOpen(true);
      else toast.success(t("update.upToDate"));
    } catch (e) {
      toast.error(e);
    } finally {
      manual.current = false;
      setChecking(false);
    }
  }, []);

  const [installing, setInstalling] = useState(false);
  const [progress, setProgress] = useState<number | null>(null);
  useEffect(() => events.onUpdateProgress((p) => setProgress(p.total ? Math.floor((p.downloaded / p.total) * 100) : null)), []);

  const install = useCallback(async (proxy?: boolean) => {
    setInstalling(true);
    setProgress(0);
    try {
      await updateApi.install(proxy);
    } catch (e) {
      toast.error(e);
    } finally {
      setInstalling(false);
      setProgress(null);
    }
  }, []);

  const value = useMemo(
    () => ({ info, checking, check, installing, progress, install, dialogOpen, setDialogOpen }),
    [info, checking, check, installing, progress, install, dialogOpen],
  );
  return <UpdateContext.Provider value={value}>{children}</UpdateContext.Provider>;
}

export function AppProvider({ children }: { children: ReactNode }) {
  return (
    <ToastProvider>
      <SettingsProvider>
        <ConnsProvider>
          <SshProvider>
            <KeysProvider>
              <UpdateProvider>
                <DbProvider>
                  <KvProvider>{children}</KvProvider>
                </DbProvider>
              </UpdateProvider>
            </KeysProvider>
          </SshProvider>
        </ConnsProvider>
      </SettingsProvider>
    </ToastProvider>
  );
}
