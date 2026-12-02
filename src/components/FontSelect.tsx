import { useEffect, useMemo, useState } from "react";
import { settingsApi } from "../lib/api";
import { DEFAULT_FONT, quoteFont, usableFonts } from "../lib/fonts";
import { useI18n } from "../lib/i18n";
import { useToast } from "../lib/store";
import type { FontFamily } from "../lib/types";
import { Select, type SelectOption } from "./ui";

/** 编辑器字体下拉框：列出本机安装、界面里能用的字体，等宽字体排在前面。 */
export default function FontSelect({ value, onChange }: { value: string; onChange: (v: string) => void }) {
  const { t, locale } = useI18n();
  const toast = useToast();
  const [fonts, setFonts] = useState<FontFamily[] | null>(null);

  useEffect(() => {
    let alive = true;
    settingsApi
      .fonts()
      .then((list) => alive && setFonts(usableFonts(list)))
      .catch((e) => {
        if (alive) setFonts([]);
        toast.error(e);
      });
    return () => {
      alive = false;
    };
  }, []);

  const options = useMemo(() => {
    const localName = (f: FontFamily) => (locale === "zh-CN" ? (f.zhCn ?? f.zhTw) : locale === "zh-TW" ? (f.zhTw ?? f.zhCn) : undefined) ?? f.name;
    const item = (f: FontFamily, group: string): SelectOption => {
      const label = localName(f);
      return { value: f.name, label, sub: label === f.name ? undefined : f.name, preview: quoteFont(f.name), group };
    };
    const list: SelectOption[] = [{ value: "", label: t("settings.fontDefault"), preview: DEFAULT_FONT }];
    const v = value.trim();
    // 配置文件里手写的字体列表、已经卸载的字体也显示出来，免得看不出当前用的是什么。
    if (v && !fonts?.some((f) => f.name === v)) list.push({ value: v, label: v, sub: fonts ? t("settings.fontCustom") : undefined });
    if (fonts) {
      list.push(...fonts.filter((f) => f.monospace).map((f) => item(f, t("settings.fontMono"))));
      list.push(...fonts.filter((f) => !f.monospace).map((f) => item(f, t("settings.fontOther"))));
    }
    return list;
  }, [fonts, value, locale, t]);

  return (
    <Select
      className="w-56 shrink-0"
      value={value.trim()}
      onChange={onChange}
      options={options}
      searchPlaceholder={t("settings.fontSearch")}
      emptyText={t(fonts ? "settings.fontEmpty" : "settings.fontLoading")}
    />
  );
}
