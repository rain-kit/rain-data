import {
  base64Decode,
  base64Encode,
  hexDecode,
  hexEncode,
  jsonEscape,
  jsonFormat,
  jsonMinify,
  jsonSize,
  jsonUnescape,
  unicodeEscape,
  unicodeUnescape,
} from "../../lib/tools";
import { Converter, type Mode } from "./common";

const jsonInfo: Mode["info"] = (output) => {
  const size = jsonSize(output);
  return size && { label: size.kind === "array" ? "tools.json.items" : "tools.json.fields", count: size.count };
};

const jsonModes: Mode[] = [
  { value: "format", label: "tools.json.format", run: jsonFormat, info: jsonInfo },
  { value: "minify", label: "tools.json.minify", run: jsonMinify, info: jsonInfo },
  { value: "escape", label: "tools.json.escape", run: jsonEscape },
  { value: "unescape", label: "tools.json.unescape", run: jsonUnescape },
];

const base64Modes: Mode[] = [
  { value: "encode", label: "tools.encode", run: base64Encode },
  { value: "decode", label: "tools.decode", run: base64Decode, error: "tools.base64.invalid" },
];

const hexModes: Mode[] = [
  { value: "encode", label: "tools.encode", run: hexEncode },
  { value: "decode", label: "tools.decode", run: hexDecode, error: "tools.hex.invalid" },
];

const urlModes: Mode[] = [
  { value: "encode", label: "tools.encode", run: encodeURIComponent, error: "tools.url.invalidText" },
  { value: "decode", label: "tools.decode", run: decodeURIComponent, error: "tools.url.invalid" },
];

const unicodeModes: Mode[] = [
  { value: "escape", label: "tools.unicode.escape", run: unicodeEscape },
  { value: "unescape", label: "tools.unicode.unescape", run: unicodeUnescape },
];

export const JsonTool = () => <Converter modes={jsonModes} placeholder='{"name": "rain"}' />;
export const Base64Tool = () => <Converter modes={base64Modes} />;
export const HexTool = () => <Converter modes={hexModes} />;
export const UrlTool = () => <Converter modes={urlModes} placeholder="https://example.com/?q=..." />;
export const UnicodeTool = () => <Converter modes={unicodeModes} placeholder="\u4f60\u597d" />;
