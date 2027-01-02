import { ArrowLeftRight, CircleAlert, CircleCheck, Eraser, ShieldCheck } from "lucide-react";
import { useState } from "react";
import { Button, cx, Segmented, Select, TextArea } from "../../components/ui";
import { toolApi, type RsaHash, type RsaOp, type RsaPadding } from "../../lib/api";
import { useI18n } from "../../lib/i18n";
import type { BinaryEncoding } from "../../lib/tools";
import { CopyButton, OutputPane, Pane } from "./common";
import { EncodedInput, EncodingSelect, useComputed } from "./cryptoUi";

const ops: RsaOp[] = ["encrypt", "decrypt", "sign", "verify"];
const hashes: { value: RsaHash; label: string }[] = [
  { value: "sha1", label: "SHA-1" },
  { value: "sha256", label: "SHA-256" },
  { value: "sha384", label: "SHA-384" },
  { value: "sha512", label: "SHA-512" },
];
const paddingLabel: Record<RsaPadding, string> = { oaep: "OAEP", pss: "PSS", pkcs1: "PKCS#1 v1.5" };
const cryptPaddings: RsaPadding[] = ["oaep", "pkcs1"];
const signPaddings: RsaPadding[] = ["pkcs1", "pss"];

export default function RsaTool() {
  const { t } = useI18n();
  const [op, setOp] = useState<RsaOp>("encrypt");
  const [publicKey, setPublicKey] = useState("");
  const [privateKey, setPrivateKey] = useState("");
  const [cryptPadding, setCryptPadding] = useState<RsaPadding>("oaep");
  const [signPadding, setSignPadding] = useState<RsaPadding>("pkcs1");
  const [oaepHash, setOaepHash] = useState<RsaHash>("sha256");
  const [mgf, setMgf] = useState<RsaHash | "same">("same");
  const [signHash, setSignHash] = useState<RsaHash>("sha256");
  const [input, setInput] = useState("");
  const [signature, setSignature] = useState("");
  const [plainEncoding, setPlainEncoding] = useState<BinaryEncoding>("text");
  const [cipherEncoding, setCipherEncoding] = useState<BinaryEncoding>("base64");

  const signing = op === "sign" || op === "verify";
  const usePublic = op === "encrypt" || op === "verify";
  const key = usePublic ? publicKey : privateKey;
  const setKey = usePublic ? setPublicKey : setPrivateKey;
  const padding = signing ? signPadding : cryptPadding;
  const hash = signing ? signHash : oaepHash;

  const ready = !!key.trim() && !!input && (op !== "verify" || !!signature.trim());
  const result = useComputed(
    ready
      ? {
          op,
          key,
          padding,
          hash,
          mgfHash: mgf === "same" ? hash : mgf,
          input,
          signature: op === "verify" ? signature : "",
          plainEncoding,
          cipherEncoding,
        }
      : null,
    toolApi.rsa,
  );
  const output = result.value?.output ?? "";
  const valid = result.pending ? null : (result.value?.valid ?? null);

  const plain = { encoding: plainEncoding, onEncoding: setPlainEncoding };
  const cipher = { encoding: cipherEncoding, onEncoding: setCipherEncoding, binaryOnly: true };
  const outputEncoding = op === "decrypt" ? plain : cipher;

  const useOutput = () => {
    if (op === "sign") {
      setSignature(output);
      setOp("verify");
    } else {
      setInput(output);
      setOp(op === "encrypt" ? "decrypt" : "encrypt");
    }
  };

  return (
    <div className="flex h-full flex-col gap-3">
      <div className="flex shrink-0 flex-wrap items-center gap-2">
        <Segmented value={op} onChange={setOp} options={ops.map((o) => ({ value: o, label: t(`tools.crypto.${o}`) }))} />
        <div className="flex-1" />
        {op !== "verify" && (
          <Button
            size="sm"
            icon={op === "sign" ? <ShieldCheck size={13} /> : <ArrowLeftRight size={13} />}
            disabled={!output || result.pending}
            onClick={useOutput}
          >
            {t(op === "sign" ? "tools.rsa.toVerify" : op === "encrypt" ? "tools.crypto.toDecrypt" : "tools.crypto.toEncrypt")}
          </Button>
        )}
        <Button
          size="sm"
          icon={<Eraser size={13} />}
          disabled={!input && !(op === "verify" && signature)}
          onClick={() => {
            setInput("");
            setSignature("");
          }}
        >
          {t("tools.clear")}
        </Button>
      </div>

      <div className="flex shrink-0 flex-wrap items-center gap-2">
        <span className="text-xs text-muted">{t("tools.rsa.padding")}</span>
        <Select
          size="sm"
          className="w-32"
          value={padding}
          onChange={signing ? setSignPadding : setCryptPadding}
          options={(signing ? signPaddings : cryptPaddings).map((p) => ({ value: p, label: paddingLabel[p] }))}
        />
        {(signing || padding === "oaep") && (
          <>
            <span className="text-xs text-muted">{t("tools.rsa.hash")}</span>
            <Select size="sm" className="w-28" value={hash} onChange={signing ? setSignHash : setOaepHash} options={hashes} />
          </>
        )}
        {padding === "oaep" && (
          <>
            <span className="text-xs text-muted">{t("tools.rsa.mgf")}</span>
            <Select<RsaHash | "same">
              size="sm"
              className="w-36"
              value={mgf}
              onChange={setMgf}
              options={[{ value: "same", label: t("tools.rsa.mgfSame") }, ...hashes]}
            />
          </>
        )}
        {op === "decrypt" && padding === "pkcs1" && <span className="text-xs text-muted">{t("tools.rsa.pkcs1Hint")}</span>}
      </div>

      <Pane
        className="shrink-0"
        title={t(usePublic ? "tools.rsa.publicKey" : "tools.rsa.privateKey")}
        actions={<CopyButton text={key} />}
      >
        <TextArea
          key={usePublic ? "public" : "private"}
          className="h-28"
          value={key}
          autoFocus
          placeholder={t(usePublic ? "tools.rsa.publicKeyPlaceholder" : "tools.rsa.privateKeyPlaceholder")}
          onChange={(e) => setKey(e.target.value)}
        />
      </Pane>

      <div className="grid min-h-48 flex-1 grid-cols-2 gap-3.5">
        <EncodedInput
          title={t(op === "decrypt" ? "tools.crypto.cipherText" : signing ? "tools.rsa.content" : "tools.crypto.plainText")}
          value={input}
          onChange={setInput}
          {...(op === "decrypt" ? cipher : plain)}
        />
        {op === "verify" ? (
          <EncodedInput title={t("tools.rsa.signature")} value={signature} onChange={setSignature} {...cipher} />
        ) : (
          <OutputPane
            output={output}
            error={result.error}
            empty={!ready}
            hint={t(usePublic ? "tools.rsa.hintPublic" : "tools.rsa.hintPrivate")}
            actions={
              <EncodingSelect value={outputEncoding.encoding} onChange={outputEncoding.onEncoding} binaryOnly={op !== "decrypt"} />
            }
          />
        )}
      </div>

      {op === "verify" && (
        <div
          className={cx(
            "flex min-h-10 shrink-0 items-center gap-2 rounded-xl border px-3.5 py-2 text-xs",
            valid
              ? "border-emerald-500/25 bg-emerald-500/[0.08] text-emerald-600 dark:text-emerald-400"
              : valid === false || result.error
                ? "border-red-500/25 bg-red-500/[0.04] text-red-600 dark:text-red-400"
                : "border-dashed border-line bg-subtle/25 text-muted",
          )}
        >
          {valid ? <CircleCheck size={15} className="shrink-0" /> : (valid === false || result.error) && <CircleAlert size={15} className="shrink-0" />}
          <span>{result.error ?? t(valid ? "tools.rsa.valid" : valid === false ? "tools.rsa.invalid" : "tools.rsa.hintVerify")}</span>
        </div>
      )}
    </div>
  );
}
