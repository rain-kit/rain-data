import { ArrowLeftRight, Dices, Eraser } from "lucide-react";
import { useState } from "react";
import { Button, Field, IconButton, Input, Segmented, Select } from "../../components/ui";
import { toolApi, type AesMode, type AesPadding } from "../../lib/api";
import { useI18n } from "../../lib/i18n";
import { byteLength, toBase64, toHex, type BinaryEncoding } from "../../lib/tools";
import { CountBadge, OutputPane } from "./common";
import { EncodedInput, EncodingSelect, useComputed } from "./cryptoUi";

const modes: AesMode[] = ["cbc", "ecb", "ctr", "gcm"];
const paddings: AesPadding[] = ["pkcs7", "zero", "none"];
const keySizes = [16, 24, 32];

/** 密钥和 IV：选择写法、显示字节数、随机生成。 */
function BytesField({
  label,
  value,
  onChange,
  encoding,
  onEncoding,
  sizes,
  randomSize,
  describe,
}: {
  label: string;
  value: string;
  onChange: (v: string) => void;
  encoding: BinaryEncoding;
  onEncoding: (v: BinaryEncoding) => void;
  /** 允许的字节数。 */
  sizes: number[];
  randomSize: number;
  describe?: (size: number) => string;
}) {
  const { t } = useI18n();
  const size = value ? byteLength(value, encoding) : null;
  const valid = size !== null && sizes.includes(size);

  const random = () => {
    // 已经填了长度合适的值时保持这个长度，随机字节不能写成文本。
    const bytes = crypto.getRandomValues(new Uint8Array(valid ? size : randomSize));
    if (encoding === "text") onEncoding("hex");
    onChange(encoding === "base64" ? toBase64(bytes) : toHex(bytes));
  };

  return (
    <Field
      label={
        <span className="inline-flex items-center gap-1.5">
          {label}
          {size !== null && <CountBadge>{valid && describe ? describe(size) : t("tools.qr.bytes", { count: size })}</CountBadge>}
        </span>
      }
      extra={
        <div className="flex items-center gap-1">
          <EncodingSelect value={encoding} onChange={onEncoding} />
          <IconButton label={t("tools.crypto.random")} size="sm" onClick={random}>
            <Dices size={14} />
          </IconButton>
        </div>
      }
    >
      <Input
        mono
        value={value}
        invalid={!!value && !valid}
        placeholder={t("tools.crypto.sizes", { sizes: sizes.join(" / ") })}
        onChange={(e) => onChange(e.target.value)}
      />
    </Field>
  );
}

export default function AesTool() {
  const { t } = useI18n();
  const [decrypt, setDecrypt] = useState(false);
  const [mode, setMode] = useState<AesMode>("cbc");
  const [padding, setPadding] = useState<AesPadding>("pkcs7");
  const [key, setKey] = useState("");
  const [keyEncoding, setKeyEncoding] = useState<BinaryEncoding>("text");
  const [iv, setIv] = useState("");
  const [ivEncoding, setIvEncoding] = useState<BinaryEncoding>("text");
  const [aad, setAad] = useState("");
  const [input, setInput] = useState("");
  const [plainEncoding, setPlainEncoding] = useState<BinaryEncoding>("text");
  const [cipherEncoding, setCipherEncoding] = useState<BinaryEncoding>("base64");

  const needIv = mode !== "ecb";
  const ready = !!input && !!key && (!needIv || !!iv);
  const result = useComputed(
    ready ? { decrypt, mode, padding, key, keyEncoding, iv, ivEncoding, aad, input, plainEncoding, cipherEncoding } : null,
    toolApi.aes,
  );
  const output = result.value ?? "";

  const plain = { encoding: plainEncoding, onEncoding: setPlainEncoding };
  const cipher = { encoding: cipherEncoding, onEncoding: setCipherEncoding, binaryOnly: true };
  const outputEncoding = decrypt ? plain : cipher;

  return (
    <div className="flex h-full flex-col gap-3">
      <div className="flex shrink-0 flex-wrap items-center gap-2">
        <Segmented
          value={decrypt ? "decrypt" : "encrypt"}
          onChange={(v) => setDecrypt(v === "decrypt")}
          options={[
            { value: "encrypt", label: t("tools.crypto.encrypt") },
            { value: "decrypt", label: t("tools.crypto.decrypt") },
          ]}
        />
        <Select className="w-24" value={mode} onChange={setMode} options={modes.map((m) => ({ value: m, label: m.toUpperCase() }))} />
        {(mode === "cbc" || mode === "ecb") && (
          <Select
            className="w-36"
            value={padding}
            onChange={setPadding}
            options={paddings.map((p) => ({ value: p, label: t(`tools.aes.padding.${p}`) }))}
          />
        )}
        <div className="flex-1" />
        <Button
          size="sm"
          icon={<ArrowLeftRight size={13} />}
          disabled={!output || result.pending}
          onClick={() => {
            setInput(output);
            setDecrypt(!decrypt);
          }}
        >
          {t(decrypt ? "tools.crypto.toEncrypt" : "tools.crypto.toDecrypt")}
        </Button>
        <Button size="sm" icon={<Eraser size={13} />} disabled={!input} onClick={() => setInput("")}>
          {t("tools.clear")}
        </Button>
      </div>

      <div className="grid shrink-0 grid-cols-2 gap-3.5">
        <BytesField
          label={t("tools.crypto.key")}
          value={key}
          onChange={setKey}
          encoding={keyEncoding}
          onEncoding={setKeyEncoding}
          sizes={keySizes}
          randomSize={32}
          describe={(size) => `AES-${size * 8}`}
        />
        {needIv && (
          <BytesField
            label="IV"
            value={iv}
            onChange={setIv}
            encoding={ivEncoding}
            onEncoding={setIvEncoding}
            sizes={mode === "gcm" ? [12, 16] : [16]}
            randomSize={mode === "gcm" ? 12 : 16}
          />
        )}
      </div>
      {mode === "gcm" && (
        <Field className="shrink-0" label={t("tools.aes.aad")} hint={t("tools.aes.gcmHint")}>
          <Input mono value={aad} placeholder={t("tools.aes.aadPlaceholder")} onChange={(e) => setAad(e.target.value)} />
        </Field>
      )}

      <div className="grid min-h-56 flex-1 grid-cols-2 gap-3.5">
        <EncodedInput
          title={t(decrypt ? "tools.crypto.cipherText" : "tools.crypto.plainText")}
          value={input}
          onChange={setInput}
          autoFocus
          {...(decrypt ? cipher : plain)}
        />
        <OutputPane
          output={output}
          error={result.error}
          empty={!ready}
          hint={t(needIv ? "tools.aes.hintIv" : "tools.aes.hint")}
          actions={
            <EncodingSelect value={outputEncoding.encoding} onChange={outputEncoding.onEncoding} binaryOnly={!decrypt} />
          }
        />
      </div>
    </div>
  );
}
