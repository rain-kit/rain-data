import { useEffect, useState } from "react";
import { Select, TextArea } from "../../components/ui";
import { errorMessage } from "../../lib/api";
import { useI18n } from "../../lib/i18n";
import { charCount, type BinaryEncoding } from "../../lib/tools";
import { CopyButton, Pane } from "./common";

/** 停止输入一会后计算，只采用最后一次的结果。req 为 null 表示还没有填完。 */
export function useComputed<Req, Res>(req: Req | null, run: (req: Req) => Promise<Res>) {
  const key = req && JSON.stringify(req);
  const [state, setState] = useState<{ key: string; value?: Res; error?: unknown } | null>(null);

  useEffect(() => {
    if (!req || !key) return setState(null);
    let stale = false;
    const timer = setTimeout(() => {
      run(req).then(
        (value) => !stale && setState({ key, value }),
        (error) => !stale && setState({ key, error }),
      );
    }, 200);
    return () => {
      stale = true;
      clearTimeout(timer);
    };
  }, [key]);

  return {
    value: state?.value,
    error: state?.error === undefined ? undefined : errorMessage(state.error),
    /** 显示的还是上一次的结果。 */
    pending: key !== null && state?.key !== key,
  };
}

const binary: BinaryEncoding[] = ["base64", "hex"];
const all: BinaryEncoding[] = ["text", ...binary];

/** 密文和签名不能用文本表示，用 binaryOnly 去掉这一项。 */
export function EncodingSelect({
  value,
  onChange,
  binaryOnly,
}: {
  value: BinaryEncoding;
  onChange: (v: BinaryEncoding) => void;
  binaryOnly?: boolean;
}) {
  const { t } = useI18n();
  return (
    <Select
      size="xs"
      className="w-22 shrink-0"
      value={value}
      onChange={onChange}
      options={(binaryOnly ? binary : all).map((e) => ({
        value: e,
        label: e === "text" ? t("tools.crypto.text") : e === "hex" ? "Hex" : "Base64",
      }))}
    />
  );
}

/** 可以选择写法的输入区。 */
export function EncodedInput({
  title,
  value,
  onChange,
  encoding,
  onEncoding,
  binaryOnly,
  autoFocus,
}: {
  title: string;
  value: string;
  onChange: (v: string) => void;
  encoding: BinaryEncoding;
  onEncoding: (v: BinaryEncoding) => void;
  binaryOnly?: boolean;
  autoFocus?: boolean;
}) {
  const { t } = useI18n();
  return (
    <Pane
      title={title}
      actions={
        <>
          {value.length > 0 && (
            <span className="mr-1 font-mono text-[11px] text-muted tabular-nums">{t("tools.chars", { count: charCount(value) })}</span>
          )}
          <EncodingSelect value={encoding} onChange={onEncoding} binaryOnly={binaryOnly} />
          <CopyButton text={value} />
        </>
      }
    >
      <TextArea className="flex-1" value={value} autoFocus={autoFocus} onChange={(e) => onChange(e.target.value)} />
    </Pane>
  );
}
