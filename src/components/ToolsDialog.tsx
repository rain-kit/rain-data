import {
  ALargeSmall,
  Asterisk,
  Binary,
  Braces,
  Cable,
  Calculator,
  Clock,
  Diff,
  Fingerprint,
  Globe,
  Hash,
  Hexagon,
  KeyRound,
  KeySquare,
  Link,
  LockKeyhole,
  QrCode,
  Type,
  type LucideIcon,
} from "lucide-react";
import { useState, type ComponentType } from "react";
import { useI18n } from "../lib/i18n";
import AesTool from "../pages/tools/AesTool";
import { Base64Tool, HexTool, JsonTool, UnicodeTool, UrlTool } from "../pages/tools/codecs";
import DiffTool from "../pages/tools/DiffTool";
import { PasswordTool, UuidTool } from "../pages/tools/generators";
import HashTool from "../pages/tools/HashTool";
import HttpTool from "../pages/tools/HttpTool";
import JwtTool from "../pages/tools/JwtTool";
import QrTool from "../pages/tools/QrTool";
import RadixTool from "../pages/tools/RadixTool";
import RsaTool from "../pages/tools/RsaTool";
import TextTool from "../pages/tools/TextTool";
import TimestampTool from "../pages/tools/TimestampTool";
import WsTool from "../pages/tools/WsTool";
import { Card, cx, Dialog, Segmented } from "./ui";

type Category = "common" | "codec" | "text" | "crypto" | "generate" | "convert" | "request";
const categories: Category[] = ["common", "codec", "text", "crypto", "generate", "convert", "request"];

const tools = [
  { id: "http", category: "request", icon: Globe, component: HttpTool },
  { id: "ws", category: "request", icon: Cable, component: WsTool },
  { id: "json", category: "codec", icon: Braces, component: JsonTool },
  { id: "base64", category: "codec", icon: Binary, component: Base64Tool },
  { id: "hex", category: "codec", icon: Hexagon, component: HexTool },
  { id: "url", category: "codec", icon: Link, component: UrlTool },
  { id: "unicode", category: "codec", icon: Type, component: UnicodeTool },
  { id: "jwt", category: "codec", icon: KeyRound, component: JwtTool },
  { id: "qrcode", category: "codec", icon: QrCode, component: QrTool },
  { id: "text", category: "text", icon: ALargeSmall, component: TextTool },
  { id: "diff", category: "text", icon: Diff, component: DiffTool },
  { id: "aes", category: "crypto", icon: LockKeyhole, component: AesTool },
  { id: "rsa", category: "crypto", icon: KeySquare, component: RsaTool },
  { id: "hash", category: "generate", icon: Hash, component: HashTool },
  { id: "uuid", category: "generate", icon: Fingerprint, component: UuidTool },
  { id: "password", category: "generate", icon: Asterisk, component: PasswordTool },
  { id: "timestamp", category: "convert", icon: Clock, component: TimestampTool },
  { id: "radix", category: "convert", icon: Calculator, component: RadixTool },
] as const satisfies { id: string; category: Exclude<Category, "common">; icon: LucideIcon; component: ComponentType }[];

type ToolId = (typeof tools)[number]["id"];
/** 常用分类里的工具同时也在各自的分类中。 */
const common: ToolId[] = ["json", "uuid", "password", "timestamp", "qrcode", "text"];
const toolsIn = (c: Category) => (c === "common" ? common.map((id) => tools.find((x) => x.id === id)!) : tools.filter((x) => x.category === c));

const STORAGE_KEY = "tool";
const CATEGORY_KEY = "toolCategory";
/** 每个分类上次打开的工具，切换分类时回到它。 */
const lastInCategory: Partial<Record<Category, ToolId>> = {};

function Tools() {
  const { t } = useI18n();
  const [current, setCurrent] = useState<ToolId>(() => {
    const saved = localStorage.getItem(STORAGE_KEY);
    return tools.find((x) => x.id === saved)?.id ?? "json";
  });
  const [category, setCategory] = useState<Category>(() => {
    const saved = localStorage.getItem(CATEGORY_KEY) as Category | null;
    if (saved && categories.includes(saved) && toolsIn(saved).some((x) => x.id === current)) return saved;
    return common.includes(current) ? "common" : tools.find((x) => x.id === current)!.category;
  });
  const select = (id: ToolId, c = category) => {
    setCurrent(id);
    setCategory(c);
    lastInCategory[c] = id;
    localStorage.setItem(STORAGE_KEY, id);
    localStorage.setItem(CATEGORY_KEY, c);
  };
  const selectCategory = (c: Category) => select(lastInCategory[c] ?? toolsIn(c)[0].id, c);
  const Tool = tools.find((x) => x.id === current)!.component;

  return (
    <>
      <Segmented
        className="shrink-0 self-start"
        value={category}
        onChange={selectCategory}
        options={categories.map((c) => ({ value: c, label: t(`tools.category.${c}`) }))}
      />
      <div className="flex min-h-0 flex-1 gap-4">
        <Card className="flex w-44 shrink-0 flex-col gap-0.5 overflow-y-auto p-1.5">
          {toolsIn(category).map(({ id, icon: Icon }) => {
            const active = current === id;
            return (
              <button
                key={id}
                onClick={() => select(id)}
                className={cx(
                  "flex h-9 w-full shrink-0 items-center gap-2.5 rounded-lg px-2.5 text-left text-[13px] transition-colors",
                  active ? "bg-accent/14 font-medium text-ink dark:bg-accent/32" : "hover:bg-subtle",
                )}
              >
                <Icon size={15} className={cx("shrink-0 transition-colors", active ? "text-accent dark:text-sky-300" : "text-muted")} />
                <span className="truncate">{t(`tools.name.${id}`)}</span>
              </button>
            );
          })}
        </Card>
        <Card className={cx("min-w-0 flex-1 p-4", current === "http" || current === "ws" ? "flex min-h-0 flex-col overflow-hidden" : "overflow-y-auto")}>
          <Tool key={current} />
        </Card>
      </div>
    </>
  );
}

/** 顶栏打开的工具窗口，关闭后输入的内容不保留。 */
export default function ToolsDialog({ open, onClose }: { open: boolean; onClose: () => void }) {
  const { t } = useI18n();
  return (
    <Dialog
      open={open}
      onClose={onClose}
      title={t("nav.tools")}
      width="h-[80vh] max-w-[80vw]"
      divided
      bodyClassName="flex flex-col gap-3 px-5 py-4"
    >
      <Tools />
    </Dialog>
  );
}
