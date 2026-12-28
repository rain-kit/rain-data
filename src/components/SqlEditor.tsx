import {
  autocompletion,
  closeBrackets,
  closeBracketsKeymap,
  closeCompletion,
  completionKeymap,
  startCompletion,
  type CompletionContext,
} from "@codemirror/autocomplete";
import { defaultKeymap, history, historyKeymap, indentWithTab, selectAll, toggleComment } from "@codemirror/commands";
import { keywordCompletionSource, MSSQL as TSQL, MySQL, PLSQL, PostgreSQL, schemaCompletionSource, SQLDialect, SQLite, type SQLNamespace } from "@codemirror/lang-sql";
import { bracketMatching, HighlightStyle, indentOnInput, LanguageSupport, StreamLanguage, syntaxHighlighting, type StringStream } from "@codemirror/language";
import { forceLinting, linter, type Diagnostic } from "@codemirror/lint";
import { highlightSelectionMatches, openSearchPanel, searchKeymap } from "@codemirror/search";
import { type ChangeSet, Compartment, EditorSelection, EditorState, Prec, StateEffect, StateField } from "@codemirror/state";
import {
  crosshairCursor,
  Decoration,
  drawSelection,
  dropCursor,
  EditorView,
  highlightActiveLineGutter,
  highlightSpecialChars,
  keymap,
  lineNumbers,
  placeholder,
  rectangularSelection,
  type Command,
  type DecorationSet,
  type KeyBinding,
} from "@codemirror/view";
import { highlightCode, tagHighlighter, tags, type Tag } from "@lezer/highlight";
import { readText, writeText } from "@tauri-apps/plugin-clipboard-manager";
import { forwardRef, useEffect, useImperativeHandle, useMemo, useRef, useState, type ReactNode } from "react";
import { editorFont } from "../lib/fonts";
import { MOD } from "../lib/format";
import { t, useI18n } from "../lib/i18n";
import { hotkey, useKeymap, type CommandId, type Keymap } from "../lib/keys";
import { redisCompletion, type RedisCompleter } from "../lib/redisComplete";
import { useSettings } from "../lib/store";
import type { DbKind } from "../lib/types";
import type { MessageKey } from "../locales/zh-CN";
import { ContextMenu, cx, type MenuItem } from "./ui";

/** CodeMirror 自带的界面文字（查找替换面板、跳转到行、读屏提示），键是 CodeMirror 里的英文原文，`$` 是它填入的参数。 */
const PHRASES: Record<string, MessageKey> = {
  Find: "sqlEditor.find",
  Replace: "sqlEditor.searchReplace",
  next: "sqlEditor.searchNext",
  previous: "sqlEditor.searchPrev",
  all: "sqlEditor.searchAll",
  "match case": "sqlEditor.matchCase",
  regexp: "sqlEditor.regexp",
  "by word": "sqlEditor.byWord",
  replace: "sqlEditor.replaceOne",
  "replace all": "sqlEditor.replaceAll",
  close: "sqlEditor.close",
  "Go to line": "sqlEditor.gotoLine",
  go: "sqlEditor.gotoGo",
  "current match": "sqlEditor.currentMatch",
  "on line": "sqlEditor.onLine",
  "replaced $ matches": "sqlEditor.replacedMatches",
  "replaced match on line $": "sqlEditor.replacedLine",
  "Control character": "sqlEditor.controlChar",
  Completions: "sqlEditor.completions",
};
const phrasesExt = () => EditorState.phrases.of(Object.fromEntries(Object.entries(PHRASES).map(([en, key]) => [en, t(key)])));

const MYSQL = SQLDialect.define({
  ...MySQL.spec,
  backslashEscapes: true,
  keywords:
    `${MySQL.spec.keywords ?? ""} charset character always generated virtual stored visible invisible enforced srid delimiter definer undefined temptable merge compact compressed redundant fixed myisam memory archive blackhole secondary_engine stats_persistent stats_auto_recalc stats_sample_pages key_block_size compression encryption autoextend_size less than subpartition subpartitions`,
  types: `${(MySQL.spec.types ?? "").replace(/\bcharacter\b/, "")} json enum geometry point linestring polygon multipoint multilinestring multipolygon geometrycollection serial year boolean`,
  builtin:
    "now curdate curtime unix_timestamp from_unixtime date_format str_to_date timestampdiff timestampadd datediff ifnull uuid uuid_to_bin bin_to_uuid json_extract json_unquote json_object json_array json_valid concat concat_ws md5 sha1 sha2",
});

const POSTGRES = SQLDialect.define({
  ...PostgreSQL.spec,
  keywords: `${PostgreSQL.spec.keywords ?? ""} btree hash gist spgist gin brin nocycle`,
  types: `${PostgreSQL.spec.types ?? ""} bpchar oid regclass regtype regproc tsrange tstzrange daterange int4range int8range numrange citext hstore vector`,
  builtin:
    "now clock_timestamp statement_timestamp transaction_timestamp date_trunc date_part to_char to_date to_timestamp to_number age justify_interval nextval currval setval lastval gen_random_uuid uuid_generate_v4 md5 encode decode regexp_replace regexp_matches regexp_split_to_array string_agg json_build_object jsonb_build_object json_agg jsonb_agg jsonb_set to_json to_jsonb array_length array_to_string string_to_array",
});

const SQLITE = SQLDialect.define({
  ...SQLite.spec,
  keywords: `${SQLite.spec.keywords ?? ""} strict rowid nocase rtrim always generated stored virtual`,
  types: `${SQLite.spec.types ?? ""} any json datetime nvarchar boolean`,
  builtin:
    "strftime julianday unixepoch last_insert_rowid typeof ifnull iif instr printf unicode hex unhex zeroblob random randomblob substr json_extract json_object json_array json_valid",
});

/** 去掉方言里的 SQL*Plus 命令；双引号里是标识符，没加引号的名称不区分大小写。 */
const ORACLE = SQLDialect.define({
  ...PLSQL.spec,
  doubleQuotedStrings: false,
  caseInsensitiveIdentifiers: true,
  keywords: `${PLSQL.spec.keywords ?? ""} accessible always apply body bulk byte cascade char_cs collate connect_by_root continue cross cube cycle editionable errors execute explain fetch first flashback following force full generated grouping identity indextype inner invisible join keep last lateral left listagg log materialized matched merge minvalue maxvalue natural nocache nocycle nolog nomaxvalue nominvalue noneditionable nulls offset out over partition percent pipelined pivot plan preceding prebuilt purge query recursive reject respect right rollup sample scn sequence sets siblings skip storage subpartition sysdate systimestamp temporary ties timestamp trigger unbounded unpivot using versions virtual visible within xmltable json_table exception elsif loop raise returning rowtype type`,
  types: `${PLSQL.spec.types ?? ""} binary_float binary_double bfile blob clob nclob interval json long nchar number nvarchar2 raw rowid timestamp urowid varchar2 vector xmltype zone boolean`,
  builtin:
    "abs add_months ascii asciistr bitand cast ceil chr coalesce concat convert count cume_dist current_date current_timestamp dbms_lob dbms_metadata dbms_output dbms_random dbms_scheduler dbms_session dbms_sql dbms_stats decode dense_rank dump empty_blob empty_clob extract first_value floor from_tz greatest hextoraw initcap instr json_arrayagg json_object json_objectagg json_query json_value lag last_day last_value lead least length lengthb listagg ln localtimestamp lower lpad ltrim max min mod months_between nchr new_time next_day ntile nullif numtodsinterval numtoyminterval nvl nvl2 ora_hash power put_line rank ratio_to_report rawtohex regexp_count regexp_instr regexp_like regexp_replace regexp_substr replace round row_number rpad rtrim sign soundex sqlcode sqlerrm sqrt standard_hash substr substrb sum sys_connect_by_path sys_context sys_extract_utc sys_guid to_binary_double to_char to_clob to_date to_dsinterval to_lob to_nclob to_number to_timestamp to_timestamp_tz to_yminterval translate treat trim trunc uid upper user userenv utl_raw vsize xmlagg xmlelement xmlforest xmlserialize",
});

/** 达梦：在 Oracle 的写法上加上 // 注释和自己的关键字、类型、函数。 */
const DAMENG = SQLDialect.define({
  ...ORACLE.spec,
  slashComments: true,
  keywords: `${ORACLE.spec.keywords ?? ""} class cluster clustered print identity identity_insert limit top nonclustered bitmap branch refresh schema auto_increment`,
  types: `${ORACLE.spec.types ?? ""} bigint binary bit byte datetime double image int longvarbinary longvarchar text time tinyint varbinary`,
  builtin: `${ORACLE.spec.builtin ?? ""} curdate curtime date_format datediff dateadd datepart getdate ident_current ident_incr ident_seed ifnull isnull left len now right sf_get_schema_name_by_id sp_tab_index_stat_init sp_table_stat_init`,
});

const MSSQL = SQLDialect.define({
  ...TSQL.spec,
  keywords: `${TSQL.spec.keywords ?? ""} apply clustered columnstore data_compression filegroup filestream go hash heap include masked memory_optimized nonclustered offset openjson output partition period persisted recompile rowguidcol schemabinding sparse system_time system_versioning throw try catch tran`,
  types: `${TSQL.spec.types ?? ""} bit date datetime datetime2 datetimeoffset geography geometry hierarchyid image json money ntext nvarchar rowversion smalldatetime smallmoney sql_variant sysname time tinyint uniqueidentifier varbinary vector xml`,
});

/** ClickHouse 的类型和函数名区分大小写，补全时要写对；方言里的词按小写匹配。 */
const CH_TYPES =
  "UInt8 UInt16 UInt32 UInt64 UInt128 UInt256 Int8 Int16 Int32 Int64 Int128 Int256 Float32 Float64 BFloat16 Decimal Decimal32 Decimal64 Decimal128 Decimal256 Bool String FixedString Date Date32 DateTime DateTime64 Time Time64 Enum Enum8 Enum16 UUID IPv4 IPv6 Array Tuple Map Nested Nullable LowCardinality AggregateFunction SimpleAggregateFunction Variant Dynamic JSON Point Ring Polygon MultiPolygon LineString MultiLineString";
const CH_FUNCTIONS =
  "count countIf sum sumIf avg avgIf min max any anyLast argMin argMax uniq uniqExact uniqCombined uniqHLL12 quantile quantiles quantileExact quantileTDigest median topK groupArray groupArrayArray groupUniqArray groupArrayInsertAt groupBitmap stddevPop stddevSamp varPop varSamp corr rowNumberInAllBlocks row_number rank dense_rank lagInFrame leadInFrame first_value last_value now now64 today yesterday toDate toDate32 toDateTime toDateTime64 toYear toMonth toDayOfMonth toDayOfWeek toHour toMinute toSecond toYYYYMM toYYYYMMDD toStartOfYear toStartOfMonth toStartOfWeek toStartOfDay toStartOfHour toStartOfMinute toStartOfFiveMinutes toStartOfInterval toUnixTimestamp fromUnixTimestamp formatDateTime parseDateTime parseDateTimeBestEffort parseDateTimeBestEffortOrNull dateDiff dateAdd dateSub dateTrunc addDays addHours addMonths subtractDays toIntervalDay toTimeZone toString toInt32 toInt64 toUInt32 toUInt64 toFloat64 toDecimal64 toDecimal128 toTypeName cast accurateCast if multiIf ifNull nullIf coalesce isNull isNotNull assumeNotNull toNullable length empty notEmpty lower upper trim concat substring position positionCaseInsensitive match extract extractAll replaceAll replaceOne replaceRegexpAll replaceRegexpOne splitByChar splitByString arrayStringConcat startsWith endsWith format hex unhex base64Encode base64Decode arrayJoin arrayMap arrayFilter arraySort arrayReverseSort arrayDistinct arrayConcat arraySlice arrayElement arrayExists arrayAll arrayCount arraySum arrayZip arrayEnumerate has hasAny hasAll indexOf range tuple tupleElement map mapKeys mapValues mapContains JSONExtract JSONExtractString JSONExtractInt JSONExtractFloat JSONExtractBool JSONExtractRaw JSONExtractArrayRaw JSONHas JSONLength JSON_VALUE simpleJSONExtractString dictGet dictGetOrDefault dictHas cityHash64 sipHash64 xxHash64 murmurHash3_64 MD5 SHA256 halfMD5 rand rand64 generateUUIDv4 generateUUIDv7 round floor ceil intDiv modulo abs sqrt pow log exp greatest least bitAnd bitOr bitXor formatReadableSize formatReadableQuantity formatReadableTimeDelta numbers zeros remote remoteSecure cluster clusterAllReplicas url file s3 hdfs mysql postgresql merge values generateRandom sumMerge countMerge uniqMerge sumState countState uniqState runningDifference neighbor hostName version currentDatabase currentUser throwIf sleep";
const CH_CASE = new Map(`${CH_TYPES} ${CH_FUNCTIONS}`.split(" ").map((w) => [w.toLowerCase(), w]));

const CLICKHOUSE = SQLDialect.define({
  backslashEscapes: true,
  hashComments: true,
  doubleDollarQuotedStrings: true,
  operatorChars: "*+-%<>!=&|~^/?:",
  identifierQuotes: "`\"",
  // 只影响补全：带大写字母的名称不用加引号。
  caseInsensitiveIdentifiers: true,
  keywords:
    "add after alias all alter and anti any array as asc asof attach backup between both by case check clear cluster codec column columns comment constraint create cross cube current database databases deduplicate default delete desc describe detach dictionary dictionaries disk distinct distributed drop else end engine ephemeral estimate except exchange exists explain expression fetch fill final first following for format freeze from full function global grant granularity group grouping having hierarchical ilike in index inner insert interpolate intersect interval into is join key kill last layout leading left lifetime like limit live local materialize materialized merges modify move mutation natural not null nulls offset on optimize or order outer outfile over overlay part partition pipeline plan populate preceding prewhere primary procedure processlist projection qualify query range recompress reload remove rename replace replica reset restore revoke right role rollup row rows sample select semi set setting settings show source start step stop substring sync syntax system table tables temporary test then ties to top totals trailing truncate ttl type unbounded undrop union update use user using values view volume watch when where window with",
  types: CH_TYPES.toLowerCase(),
  builtin: CH_FUNCTIONS.toLowerCase(),
});

const DIALECT: Record<DbKind, SQLDialect> = { mysql: MYSQL, postgres: POSTGRES, sqlite: SQLITE, oracle: ORACLE, dameng: DAMENG, mssql: MSSQL, clickhouse: CLICKHOUSE, redis: SQLITE, elasticsearch: SQLITE, opensearch: SQLITE };

/** Redis 命令行：每行第一个词是命令名，引号里是字符串，# 开头的行是注释。 */
const redisLanguage = StreamLanguage.define<{ first: boolean }>({
  name: "redis",
  startState: () => ({ first: true }),
  token(stream, state) {
    if (stream.sol()) state.first = true;
    if (stream.eatSpace()) return null;
    const ch = stream.peek();
    if (state.first && ch === "#") {
      stream.skipToEnd();
      return "comment";
    }
    const first = state.first;
    state.first = false;
    if (ch === '"' || ch === "'") {
      stream.next();
      for (let c = stream.next(); c != null; c = stream.next()) {
        if (c === "\\") stream.next();
        else if (c === ch) break;
      }
      return "string";
    }
    stream.eatWhile(/[^\s"']/);
    if (first) return "keyword";
    return /^-?\d+(\.\d+)?$/.test(stream.current()) ? "number" : null;
  },
  languageData: { commentTokens: { line: "#" } },
});

const LUA_KEYWORDS = new Set(
  "and break do else elseif end for function goto if in local not or repeat return then until while".split(" "),
);
const LUA_ATOMS = new Set(["true", "false", "nil"]);
const LUA_GLOBALS = new Set(
  "redis KEYS ARGV cjson cmsgpack bit struct string table math tonumber tostring type pairs ipairs unpack select next pcall error assert".split(" "),
);

type LuaState = { long: string | null; comment: boolean };

/** 长括号 `[==[ ... ]==]` 里的内容，可以跨行。 */
function luaLong(stream: StringStream, state: LuaState): string {
  const style = state.comment ? "comment" : "string";
  const end = `]${state.long}]`;
  if (stream.skipTo(end)) {
    stream.pos += end.length;
    state.long = null;
  } else stream.skipToEnd();
  return style;
}

/** Redis 的 Lua 脚本：关键字、字符串（含长括号）、注释、数字，以及 redis、KEYS、ARGV 等全局名。 */
const luaLanguage = StreamLanguage.define<LuaState>({
  name: "lua",
  startState: () => ({ long: null, comment: false }),
  token(stream, state) {
    if (state.long !== null) return luaLong(stream, state);
    if (stream.eatSpace()) return null;
    if (stream.match("--")) {
      const m = stream.match(/^\[(=*)\[/) as RegExpMatchArray | null;
      if (!m) {
        stream.skipToEnd();
        return "comment";
      }
      state.long = m[1];
      state.comment = true;
      return luaLong(stream, state);
    }
    const open = stream.match(/^\[(=*)\[/) as RegExpMatchArray | null;
    if (open) {
      state.long = open[1];
      state.comment = false;
      return luaLong(stream, state);
    }
    const ch = stream.peek();
    if (ch === '"' || ch === "'") {
      stream.next();
      for (let c = stream.next(); c != null; c = stream.next()) {
        if (c === "\\") stream.next();
        else if (c === ch) break;
      }
      return "string";
    }
    if (stream.match(/^0x[\da-f]+/i) || stream.match(/^(\d+\.?\d*|\.\d+)(e[+-]?\d+)?/i)) return "number";
    if (stream.match(/^[A-Za-z_]\w*/)) {
      const w = stream.current();
      if (LUA_KEYWORDS.has(w)) return "keyword";
      if (LUA_ATOMS.has(w)) return "bool";
      if (LUA_GLOBALS.has(w)) return "typeName";
      return null;
    }
    stream.next();
    return /[{}()[\]]/.test(stream.current()) ? "bracket" : /[,;.]/.test(stream.current()) ? "punctuation" : "operator";
  },
  languageData: { commentTokens: { line: "--" } },
});

type SearchLangState = { path: boolean; triple: boolean };

/** 搜索引擎控制台：`METHOD path` 请求行、# 或 // 开头的注释行，下面是 JSON 请求体（可以用 """ 包住多行字符串）。也用来显示 JSON 响应。 */
const searchLanguage = StreamLanguage.define<SearchLangState>({
  name: "search",
  startState: () => ({ path: false, triple: false }),
  token(stream, state) {
    if (state.triple) {
      if (stream.skipTo('"""')) {
        stream.pos += 3;
        state.triple = false;
      } else stream.skipToEnd();
      return "string";
    }
    if (stream.sol()) {
      state.path = false;
      if (stream.match(/^(GET|POST|PUT|DELETE|HEAD|PATCH)(?=\s|$)/i)) {
        state.path = true;
        return "keyword";
      }
      if (stream.match(/^\s*(#|\/\/)/)) {
        stream.skipToEnd();
        return "comment";
      }
    }
    if (stream.eatSpace()) return null;
    if (state.path) {
      stream.match(/^\S+/);
      state.path = false;
      return "string.special";
    }
    if (stream.match('"""')) {
      state.triple = true;
      return "string";
    }
    const ch = stream.peek();
    if (ch === '"') {
      stream.next();
      for (let c = stream.next(); c != null; c = stream.next()) {
        if (c === "\\") stream.next();
        else if (c === '"') break;
      }
      return stream.match(/^\s*:/, false) ? "typeName" : "string";
    }
    if (stream.match(/^-?\d+(\.\d+)?([eE][+-]?\d+)?/)) return "number";
    if (stream.match(/^(true|false)\b/)) return "bool";
    if (stream.match(/^null\b/)) return "null";
    stream.next();
    const cur = stream.current();
    return /[{}[\]]/.test(cur) ? "bracket" : /[,:]/.test(cur) ? "punctuation" : null;
  },
  languageData: { commentTokens: { line: "#" }, closeBrackets: { brackets: ["(", "[", "{", '"'] } },
});

const SEARCH_METHODS = ["GET", "POST", "PUT", "DELETE", "HEAD"];
const SEARCH_ENDPOINTS = [
  "_search",
  "_count",
  "_doc",
  "_bulk",
  "_mapping",
  "_settings",
  "_aliases",
  "_alias",
  "_refresh",
  "_flush",
  "_forcemerge",
  "_open",
  "_close",
  "_stats",
  "_analyze",
  "_update_by_query",
  "_delete_by_query",
  "_reindex",
  "_msearch",
  "_mget",
  "_field_caps",
  "_validate/query",
  "_cat/indices?v",
  "_cat/aliases?v",
  "_cat/shards?v",
  "_cat/nodes?v",
  "_cat/health?v",
  "_cat/allocation?v",
  "_cat/thread_pool?v",
  "_cluster/health",
  "_cluster/state",
  "_cluster/settings",
  "_cluster/allocation/explain",
  "_nodes",
  "_nodes/stats",
  "_tasks",
  "_data_stream",
  "_index_template",
  "_component_template",
  "_ingest/pipeline",
  "_snapshot",
  "_security/_authenticate",
];
const SEARCH_KEYS = [
  "query",
  "bool",
  "must",
  "must_not",
  "filter",
  "should",
  "minimum_should_match",
  "match",
  "match_all",
  "match_phrase",
  "multi_match",
  "query_string",
  "simple_query_string",
  "term",
  "terms",
  "range",
  "gt",
  "gte",
  "lt",
  "lte",
  "exists",
  "prefix",
  "wildcard",
  "regexp",
  "fuzzy",
  "ids",
  "nested",
  "path",
  "field",
  "fields",
  "size",
  "from",
  "sort",
  "order",
  "_source",
  "includes",
  "excludes",
  "aggs",
  "aggregations",
  "date_histogram",
  "histogram",
  "calendar_interval",
  "fixed_interval",
  "avg",
  "sum",
  "min",
  "max",
  "cardinality",
  "value_count",
  "top_hits",
  "highlight",
  "track_total_hits",
  "search_after",
  "pit",
  "keep_alive",
  "script",
  "source",
  "params",
  "settings",
  "mappings",
  "properties",
  "type",
  "number_of_shards",
  "number_of_replicas",
  "analyzer",
  "doc",
  "doc_as_upsert",
  "upsert",
  "actions",
  "add",
  "remove",
  "index",
  "alias",
];

/** 搜索引擎控制台补全字段名用：索引的字段路径和类型。 */
export type SearchFieldsOf = (index: string) => Promise<{ path: string; type: string }[]>;

/** 值是字段名的键（"field": "..."、"_source": [...] 等）。 */
const FIELD_VALUE = /"(field|fields|path|_source|includes|excludes|sort|default_field|docvalue_fields|stored_fields)"\s*:\s*(\[\s*("[^"]*"\s*,\s*)*)?$/;

/** 光标所在请求的索引：往上找到请求行，取路径的第一段（不是 _ 开头的接口名时）。 */
function requestIndex(ctx: CompletionContext): string | null {
  for (let n = ctx.state.doc.lineAt(ctx.pos).number; n >= 1; n--) {
    const m = /^\s*(GET|POST|PUT|DELETE|HEAD|PATCH)\s+\/?([^/?\s]*)/i.exec(ctx.state.doc.line(n).text);
    if (m) return m[2] && !m[2].startsWith("_") ? decodeURIComponent(m[2]) : null;
  }
  return null;
}

function searchCompletion(indices: () => string[] | undefined, fieldsOf: () => SearchFieldsOf | undefined) {
  return async (ctx: CompletionContext) => {
    const line = ctx.state.doc.lineAt(ctx.pos);
    const before = line.text.slice(0, ctx.pos - line.from);
    if (/^\s*[A-Za-z]*$/.test(before)) {
      const w = ctx.matchBefore(/[A-Za-z]*$/);
      if (!w || (w.from === w.to && !ctx.explicit)) return null;
      return { from: w.from, options: SEARCH_METHODS.map((label) => ({ label, type: "keyword", apply: `${label} ` })), validFor: /^[A-Za-z]*$/ };
    }
    const req = /^\s*(GET|POST|PUT|DELETE|HEAD|PATCH)\s+(\S*)$/i.exec(before);
    if (req) {
      const path = req[2];
      const seg = /[^/]*$/.exec(path)![0];
      const from = ctx.pos - seg.length;
      const top = !path.replace(/^\//, "").includes("/");
      const options = [
        ...SEARCH_ENDPOINTS.map((label) => ({ label, type: "function" })),
        ...(top ? (indices() ?? []).map((label) => ({ label, type: "type" })) : []),
      ];
      return { from, options, validFor: /^[^/\s]*$/ };
    }
    const w = ctx.matchBefore(/"?[\w.@-]*$/);
    if (!w || (w.from === w.to && !ctx.explicit)) return null;
    const quoted = w.text.startsWith('"');
    const pre = ctx.state.sliceDoc(Math.max(0, w.from - 300), w.from);
    const fieldValue = FIELD_VALUE.test(pre);
    const keyPos = !fieldValue && !/(:|\[)\s*$/.test(pre) && !/\[\s*("[^"]*"\s*,\s*)+$/.test(pre);
    const index = fieldValue || keyPos ? requestIndex(ctx) : null;
    const fetch = index ? fieldsOf() : undefined;
    const fields = fetch ? await fetch(index!).catch(() => []) : [];
    const quote = (label: string) => (quoted ? label : `"${label}"`);
    return {
      from: quoted ? w.from + 1 : w.from,
      options: [
        ...fields.map((f) => ({ label: f.path, type: "variable", detail: f.type, apply: quote(f.path), boost: 1 })),
        ...(fieldValue ? [] : SEARCH_KEYS.map((label) => ({ label, type: "property", apply: quote(label) }))),
      ],
      validFor: /^[\w.@-]*$/,
    };
  };
}

const LUA_COMPLETIONS = [
  ...[...LUA_KEYWORDS, ...LUA_ATOMS].map((label) => ({ label, type: "keyword" })),
  ...[
    "redis.call",
    "redis.pcall",
    "redis.status_reply",
    "redis.error_reply",
    "redis.log",
    "redis.LOG_DEBUG",
    "redis.LOG_VERBOSE",
    "redis.LOG_NOTICE",
    "redis.LOG_WARNING",
    "redis.sha1hex",
    "redis.setresp",
    "redis.set_repl",
    "redis.replicate_commands",
    "redis.breakpoint",
    "cjson.encode",
    "cjson.decode",
    "cmsgpack.pack",
    "cmsgpack.unpack",
    "string.format",
    "string.sub",
    "string.len",
    "string.find",
    "string.match",
    "string.gsub",
    "string.rep",
    "string.upper",
    "string.lower",
    "table.insert",
    "table.remove",
    "table.concat",
    "table.sort",
    "math.floor",
    "math.ceil",
    "math.max",
    "math.min",
    "math.abs",
    "math.random",
  ].map((label) => ({ label, type: "function" })),
  ...[...LUA_GLOBALS].map((label) => ({ label, type: "variable" })),
];

function luaCompletion(ctx: CompletionContext) {
  const w = ctx.matchBefore(/[\w.]+$/);
  if (!w && !ctx.explicit) return null;
  return { from: w ? w.from : ctx.pos, options: LUA_COMPLETIONS, validFor: /^[\w.]*$/ };
}

const SQL_STYLES: { tag: Tag | Tag[]; color: string; fontWeight?: string; fontStyle?: string }[] = [
  { tag: [tags.keyword, tags.operatorKeyword, tags.modifier, tags.null], color: "var(--sql-keyword)", fontWeight: "500" },
  { tag: tags.typeName, color: "var(--sql-type)" },
  { tag: tags.standard(tags.name), color: "var(--sql-func)" },
  { tag: tags.string, color: "var(--sql-string)" },
  { tag: [tags.number, tags.bool], color: "var(--sql-number)" },
  { tag: [tags.lineComment, tags.blockComment], color: "var(--sql-comment)", fontStyle: "italic" },
  { tag: [tags.special(tags.string), tags.special(tags.name), tags.quote], color: "var(--sql-ident)" },
  { tag: [tags.operator, tags.punctuation, tags.bracket], color: "var(--sql-punct)" },
];
const highlight = HighlightStyle.define(SQL_STYLES);
/** 不在编辑器里时用：class 是 SQL_STYLES 的下标。 */
const indexHighlighter = tagHighlighter(SQL_STYLES.map((s, i) => ({ tag: s.tag, class: String(i) })));

/** 只读的一段 SQL，配色和编辑器相同，不创建编辑器，适合状态栏、对话框里的短语句。 */
export function SqlText({ kind, sql, language, className }: { kind: DbKind; sql: string; language?: "sql" | "json"; className?: string }) {
  const parts = useMemo(() => {
    const out: ReactNode[] = [];
    highlightCode(
      sql,
      (language === "json" ? searchLanguage : DIALECT[kind].language).parser.parse(sql),
      indexHighlighter,
      (text, cls) => {
        const s = cls ? SQL_STYLES[Number(cls.split(" ").pop())] : undefined;
        out.push(
          s ? (
            <span key={out.length} style={{ color: s.color, fontWeight: s.fontWeight, fontStyle: s.fontStyle }}>
              {text}
            </span>
          ) : (
            text
          ),
        );
      },
      () => out.push("\n"),
    );
    return out;
  }, [kind, sql, language]);
  return <span className={className}>{parts}</span>;
}

const theme = EditorView.theme({
  "&": { height: "100%", backgroundColor: "var(--color-surface)", color: "var(--color-ink)" },
  "&.cm-focused": { outline: "none" },
  ".cm-scroller": { lineHeight: "1.6", overflowX: "auto" },
  ".cm-content": { caretColor: "var(--color-accent)", padding: "6px 0", whiteSpace: "pre", overflowWrap: "normal", wordBreak: "normal" },
  ".cm-line": { whiteSpace: "pre" },
  ".cm-cursor, .cm-dropCursor": { borderLeftColor: "var(--color-accent)", borderLeftWidth: "2px" },
  ".cm-gutters": { backgroundColor: "var(--color-surface)", color: "var(--color-muted)", border: "none", paddingLeft: "4px" },
  ".cm-lineNumbers .cm-gutterElement": { minWidth: "28px", paddingRight: "10px", opacity: "0.7" },
  ".cm-activeLineGutter": { backgroundColor: "transparent", color: "var(--color-ink)" },
  "&.cm-focused > .cm-scroller > .cm-selectionLayer .cm-selectionBackground, .cm-selectionBackground, .cm-content ::selection": {
    backgroundColor: "color-mix(in srgb, var(--color-accent) 22%, transparent) !important",
  },
  ".cm-selectionMatch": { backgroundColor: "color-mix(in srgb, var(--color-accent) 12%, transparent)" },
  "&.cm-focused .cm-matchingBracket": { backgroundColor: "color-mix(in srgb, var(--color-accent) 18%, transparent)", outline: "none" },
  ".cm-placeholder": { color: "var(--color-muted)", opacity: "0.6" },
  ".cm-tooltip": {
    backgroundColor: "var(--color-surface)",
    border: "1px solid var(--color-line)",
    borderRadius: "8px",
    boxShadow: "0 8px 24px rgb(0 0 0 / 0.12)",
    overflow: "hidden",
  },
  ".cm-tooltip.cm-tooltip-autocomplete > ul": { fontFamily: "inherit", maxHeight: "16em" },
  ".cm-tooltip.cm-tooltip-autocomplete > ul > li": { padding: "2px 10px 2px 6px" },
  ".cm-tooltip-autocomplete ul li[aria-selected]": { backgroundColor: "var(--color-accent)", color: "white" },
  ".cm-completionDetail": { opacity: "0.6", fontStyle: "normal", marginLeft: "8px" },
  ".cm-panels": { backgroundColor: "var(--color-subtle)", color: "var(--color-ink)", borderColor: "var(--color-line)" },
  ".cm-panels input, .cm-panels button": { fontSize: "12px" },
  ".cm-searchMatch": { backgroundColor: "color-mix(in srgb, #f59e0b 30%, transparent)" },
  ".cm-searchMatch-selected": { backgroundColor: "color-mix(in srgb, #f59e0b 55%, transparent)" },
  ".cm-sql-error": { textDecoration: "underline wavy #ef4444", textUnderlineOffset: "3px", backgroundColor: "rgb(239 68 68 / 0.08)" },
  ".cm-sql-running": { backgroundColor: "color-mix(in srgb, var(--color-accent) 7%, transparent)" },
  ".cm-sql-focus": { backgroundColor: "color-mix(in srgb, var(--color-accent) 12%, transparent)" },
  ".cm-lintRange": { backgroundImage: "none", paddingBottom: "0", textUnderlineOffset: "3px" },
  ".cm-lintRange-error": { textDecoration: "underline wavy #ef4444" },
  ".cm-lintRange-warning": { textDecoration: "underline wavy #f59e0b" },
  ".cm-tooltip.cm-tooltip-lint": { maxWidth: "560px" },
  ".cm-diagnostic": { padding: "4px 10px", fontSize: "12px", whiteSpace: "pre-wrap" },
  ".cm-diagnostic-error": { borderLeft: "3px solid #ef4444" },
  ".cm-diagnostic-warning": { borderLeft: "3px solid #f59e0b" },
  ".cm-diagnostic-cause": { display: "block", marginTop: "2px", color: "var(--color-muted)", fontFamily: "var(--font-mono, monospace)" },
});

/** 实时检查的一条结果，位置是 UTF-16 偏移，message 已经翻译。 */
export interface LintItem {
  from: number;
  to: number;
  severity: "error" | "warning";
  message: string;
  /** 解析器给出的原文，显示在第二行。 */
  cause?: string;
}

type LintRun = (doc: string) => Promise<LintItem[]>;

const lintExt = (get: () => LintRun | undefined) =>
  get()
    ? linter(
        async (v) => {
          const run = get();
          if (!run) return [];
          const len = v.state.doc.length;
          const items = await run(v.state.doc.toString()).catch(() => [] as LintItem[]);
          return items.map((d): Diagnostic => {
            const from = Math.min(d.from, len);
            return {
              from,
              to: Math.min(Math.max(d.to, from), len),
              severity: d.severity,
              message: d.message,
              renderMessage: () => {
                const el = document.createElement("span");
                el.textContent = d.message;
                if (d.cause) {
                  const c = document.createElement("span");
                  c.className = "cm-diagnostic-cause";
                  c.textContent = d.cause;
                  el.append(c);
                }
                return el;
              },
            };
          });
        },
        { delay: 400 },
      )
    : [];

type Span = { from: number; to: number } | null;
const setMarks = StateEffect.define<{ error?: Span; running?: Span; focus?: Span }>();

/** 出错位置的波浪线（编辑文本时清除）、正在执行的语句底色和外部指定的高亮范围。 */
const marks = StateField.define<{ error: DecorationSet; running: DecorationSet; focus: DecorationSet }>({
  create: () => ({ error: Decoration.none, running: Decoration.none, focus: Decoration.none }),
  update(value, tr) {
    let { error, running, focus } = value;
    if (tr.docChanged) {
      error = Decoration.none;
      running = running.map(tr.changes);
      focus = focus.map(tr.changes);
    }
    for (const e of tr.effects) {
      if (!e.is(setMarks)) continue;
      const len = tr.state.doc.length;
      const range = (r: { from: number; to: number }, cls: string) => {
        const from = Math.min(r.from, len);
        const to = Math.min(Math.max(r.to, from + 1), len);
        return to > from ? Decoration.set([Decoration.mark({ class: cls }).range(from, to)]) : Decoration.none;
      };
      if (e.value.error !== undefined) error = e.value.error ? range(e.value.error, "cm-sql-error") : Decoration.none;
      if (e.value.running !== undefined) running = e.value.running ? range(e.value.running, "cm-sql-running") : Decoration.none;
      if (e.value.focus !== undefined) focus = e.value.focus ? range(e.value.focus, "cm-sql-focus") : Decoration.none;
    }
    return { error, running, focus };
  },
  provide: (f) => [
    EditorView.decorations.from(f, (v) => v.focus),
    EditorView.decorations.from(f, (v) => v.running),
    EditorView.decorations.from(f, (v) => v.error),
  ],
});

/** 选中的文本转为大写或小写，没有选中时转换光标所在的单词。 */
const changeCase = (upper: boolean) => (v: EditorView) => {
  const { state } = v;
  if (state.readOnly) return false;
  const tr = state.changeByRange((r) => {
    const target = r.empty ? (state.wordAt(r.head) ?? r) : r;
    if (target.empty) return { range: r };
    const text = state.sliceDoc(target.from, target.to);
    const insert = upper ? text.toUpperCase() : text.toLowerCase();
    const end = target.from + insert.length;
    return {
      changes: { from: target.from, to: target.to, insert },
      range: r.empty ? EditorSelection.cursor(Math.min(r.head, end)) : EditorSelection.range(r.anchor < r.head ? target.from : end, r.anchor < r.head ? end : target.from),
    };
  });
  v.dispatch(state.update(tr, { scrollIntoView: true, userEvent: "input" }));
  return true;
};

/**
 * 没有焦点时点击编辑器，先自己获得焦点再还原滚动位置。WebKit 26 的 focus({ preventScroll }) 不起作用，
 * 会滚回失去焦点前光标所在的位置，拖动选择时就从点击处一直选到那里；Tauri 在 macOS 上的 UA 不带 Safari 版本号，
 * CodeMirror 认不出来，不会自己绕开。
 */
const focusKeepScroll = EditorView.domEventHandlers({
  mousedown(e, v) {
    if (e.button !== 0 || v.hasFocus) return false;
    const stack: [Element, number, number][] = [];
    for (let el: Element | null = v.scrollDOM; el; el = el.parentElement) stack.push([el, el.scrollLeft, el.scrollTop]);
    const restore = () => {
      for (const [el, left, top] of stack) {
        if (el.scrollLeft !== left) el.scrollLeft = left;
        if (el.scrollTop !== top) el.scrollTop = top;
      }
    };
    v.contentDOM.focus();
    restore();
    requestAnimationFrame(restore);
    return false;
  },
});

/** 去掉 CodeMirror 自带的、已经改成可自定义的按键，改了快捷键后原来的按键不再生效。 */
const without = (list: readonly KeyBinding[], ...runs: Command[]) => list.filter((b) => !b.run || !runs.includes(b.run));
const builtinKeys = [
  ...closeBracketsKeymap,
  ...without(defaultKeymap, toggleComment),
  ...without(searchKeymap, openSearchPanel),
  ...historyKeymap,
  ...without(completionKeymap, startCompletion),
  indentWithTab,
];

export interface SqlEditorHandle {
  view: () => EditorView | null;
  focus: () => void;
  /** 标出出错位置（UTF-16 偏移），null 清除。 */
  markError: (at: { from: number; to: number } | null) => void;
  markRunning: (at: { from: number; to: number } | null) => void;
  /** 高亮一段范围并滚动到那里，null 清除。 */
  markFocus: (at: { from: number; to: number } | null) => void;
}

interface Props {
  kind: DbKind;
  /** 编辑的内容：SQL（默认）、Redis 命令、Lua 脚本或搜索引擎的 REST 请求。 */
  language?: "sql" | "redis" | "lua" | "search";
  /** 搜索引擎控制台补全用的索引名。 */
  searchIndices?: string[];
  /** 搜索引擎控制台补全用的字段名。 */
  searchFields?: SearchFieldsOf;
  initial: string;
  /** 补全用的表名和它们的列；也可以是「库或模式 → 表 → 列」三层，配合 defaultSchema。 */
  tables: SQLNamespace;
  /** 不带前缀时可以直接补全这个库或模式里的表。 */
  defaultSchema?: string;
  defaultTable?: string;
  fontSize: number;
  fontFamily?: string;
  placeholder?: string;
  /** 只能查看和复制，创建后不能切换。 */
  readOnly?: boolean;
  onChange: (doc: string) => void;
  /** 内容改变时的改动，用来跟着移动外部记下的位置。 */
  onChanges?: (changes: ChangeSet) => void;
  onRun: () => void;
  onRunAll: () => void;
  onSave?: () => void;
  onFormat?: () => void;
  onExplain?: () => void;
  onStop?: () => void;
  /** Redis 命令行的补全数据。 */
  redis?: RedisCompleter;
  /** 光标移动或内容改变时，回报光标所在行光标之前的文本。 */
  onCursor?: (before: string) => void;
  /** 有没有选中内容，变化时调用。 */
  onSelect?: (selected: boolean) => void;
  /** 实时检查，停止输入一会儿后调用；不传时不检查。 */
  lint?: LintRun;
  /** 检查用的上下文（数据库、已加载的列等）变化时改变它，立即重新检查。 */
  lintKey?: string;
}

/** SQL 编辑器：语法高亮、关键字和表名补全、Ctrl+Enter 执行。 */
const SqlEditor = forwardRef<SqlEditorHandle, Props>(function SqlEditor(props, ref) {
  const host = useRef<HTMLDivElement>(null);
  const view = useRef<EditorView | null>(null);
  const latest = useRef(props);
  latest.current = props;
  const km = useKeymap();
  const kmRef = useRef(km);
  kmRef.current = km;
  const lang = useRef(new Compartment());
  const font = useRef(new Compartment());
  const keys = useRef(new Compartment());
  const lintC = useRef(new Compartment());
  const phrases = useRef(new Compartment());
  const getLint = () => latest.current.lint;

  const langExt = (p: Props) => {
    if (p.language === "redis")
      return new LanguageSupport(redisLanguage, [redisLanguage.data.of({ autocomplete: redisCompletion(() => latest.current.redis) })]);
    if (p.language === "lua") return new LanguageSupport(luaLanguage, [luaLanguage.data.of({ autocomplete: luaCompletion })]);
    if (p.language === "search")
      return new LanguageSupport(searchLanguage, [
        searchLanguage.data.of({ autocomplete: searchCompletion(() => latest.current.searchIndices, () => latest.current.searchFields) }),
      ]);
    const dialect = DIALECT[p.kind];
    const keywords = keywordCompletionSource(dialect, true, p.kind === "clickhouse" ? (label, type) => ({ label: type === "keyword" ? label : (CH_CASE.get(label.toLowerCase()) ?? label), type, boost: -1 }) : undefined);
    return new LanguageSupport(dialect.language, [
      dialect.language.data.of({
        autocomplete: schemaCompletionSource({ dialect, schema: p.tables, defaultSchema: p.defaultSchema, defaultTable: p.defaultTable }),
      }),
      // 点号后面只补全列名或表名，不出关键字。
      dialect.language.data.of({ autocomplete: (ctx: CompletionContext) => (ctx.matchBefore(/\.\w*$/) ? null : keywords(ctx)) }),
    ]);
  };
  const fontExt = (p: Props) =>
    EditorView.theme({ "&": { fontSize: `${p.fontSize}px` }, ".cm-scroller": { fontFamily: editorFont(p.fontFamily ?? "") } });

  /** 可自定义的快捷键。执行、保存、格式化总是拦下按键，没有对应功能的执行计划和停止交给外层处理。 */
  const keysExt = (m: Keymap) => {
    const call = (pick: (p: Props) => (() => void) | undefined, always: boolean) => (v: EditorView) => {
      const fn = pick(latest.current);
      if (!fn) return always;
      closeCompletion(v);
      fn();
      return true;
    };
    const bind = (id: CommandId, run: Command, scope?: string): KeyBinding[] => m[id].map((key) => ({ key, run, scope }));
    return Prec.highest(
      keymap.of([
        ...bind("run", call((p) => p.onRun, true)),
        ...bind("runAll", call((p) => p.onRunAll, true)),
        ...bind("explain", call((p) => p.onExplain, false)),
        ...bind("stop", call((p) => p.onStop, false)),
        ...bind("save", call((p) => p.onSave, true)),
        ...bind("format", call((p) => p.onFormat, true)),
        ...bind("toggleComment", toggleComment),
        ...bind("upperCase", changeCase(true)),
        ...bind("lowerCase", changeCase(false)),
        ...bind("find", openSearchPanel, "editor search-panel"),
        ...bind("complete", startCompletion),
      ]),
    );
  };

  useEffect(() => {
    const p = latest.current;
    const v = new EditorView({
      parent: host.current!,
      state: EditorState.create({
        doc: p.initial,
        extensions: [
          keys.current.of(keysExt(kmRef.current)),
          lineNumbers(),
          highlightActiveLineGutter(),
          highlightSpecialChars(),
          history(),
          drawSelection(),
          dropCursor(),
          EditorState.allowMultipleSelections.of(true),
          indentOnInput(),
          syntaxHighlighting(highlight),
          bracketMatching(),
          closeBrackets(),
          autocompletion({ icons: false }),
          rectangularSelection(),
          crosshairCursor(),
          highlightSelectionMatches(),
          keymap.of(builtinKeys),
          placeholder(p.placeholder ?? ""),
          EditorState.readOnly.of(!!p.readOnly),
          theme,
          focusKeepScroll,
          marks,
          lang.current.of(langExt(p)),
          font.current.of(fontExt(p)),
          lintC.current.of(lintExt(getLint)),
          phrases.current.of(phrasesExt()),
          EditorView.updateListener.of((u) => {
            if (u.docChanged) {
              latest.current.onChanges?.(u.changes);
              latest.current.onChange(u.state.doc.toString());
            }
            if ((u.docChanged || u.selectionSet) && latest.current.onCursor) {
              const head = u.state.selection.main.head;
              const line = u.state.doc.lineAt(head);
              latest.current.onCursor(line.text.slice(0, head - line.from));
            }
            const selected = !u.state.selection.main.empty;
            if (selected !== !u.startState.selection.main.empty) latest.current.onSelect?.(selected);
          }),
        ],
      }),
    });
    view.current = v;
    return () => {
      v.destroy();
      view.current = null;
    };
  }, []);

  useEffect(() => {
    view.current?.dispatch({ effects: lang.current.reconfigure(langExt(props)) });
  }, [props.kind, props.tables, props.defaultSchema, props.defaultTable]);

  useEffect(() => {
    view.current?.dispatch({ effects: font.current.reconfigure(fontExt(props)) });
  }, [props.fontSize, props.fontFamily]);

  useEffect(() => {
    view.current?.dispatch({ effects: keys.current.reconfigure(keysExt(km)) });
  }, [km]);

  const linting = !!props.lint;
  useEffect(() => {
    view.current?.dispatch({ effects: lintC.current.reconfigure(lintExt(getLint)) });
  }, [linting]);

  useEffect(() => {
    const v = view.current;
    if (v && linting) forceLinting(v);
  }, [props.lintKey]);

  useImperativeHandle(
    ref,
    () => ({
      view: () => view.current,
      focus: () => view.current?.focus(),
      markError: (at) => {
        const v = view.current;
        if (!v) return;
        v.dispatch({
          effects: setMarks.of({ error: at }),
          ...(at ? { selection: { anchor: Math.min(at.from, v.state.doc.length) }, scrollIntoView: true } : {}),
        });
      },
      markRunning: (at) => view.current?.dispatch({ effects: setMarks.of({ running: at }) }),
      markFocus: (at) => {
        const v = view.current;
        if (!v) return;
        const effects: StateEffect<unknown>[] = [setMarks.of({ focus: at })];
        if (at) effects.push(EditorView.scrollIntoView(Math.min(at.from, v.state.doc.length), { y: "nearest" }));
        v.dispatch({ effects });
      },
    }),
    [],
  );

  const { t, locale } = useI18n();
  useEffect(() => {
    view.current?.dispatch({ effects: phrases.current.reconfigure(phrasesExt()) });
  }, [locale]);
  const [menuAt, setMenuAt] = useState<{ x: number; y: number } | null>(null);

  const menuItems = (): MenuItem[] => {
    const v = view.current;
    if (!v) return [];
    const editable = !props.readOnly;
    const selected = () =>
      v.state.selection.ranges
        .filter((r) => !r.empty)
        .map((r) => v.state.sliceDoc(r.from, r.to))
        .join(v.state.lineBreak);
    const hasSel = v.state.selection.ranges.some((r) => !r.empty);
    const act = (f: () => void) => () => {
      f();
      v.focus();
    };
    return [
      {
        label: t("sqlEditor.cut"),
        hint: `${MOD}+X`,
        disabled: !editable || !hasSel,
        onClick: act(() => {
          writeText(selected()).catch(() => {});
          v.dispatch(v.state.replaceSelection(""), { userEvent: "delete.cut" });
        }),
      },
      { label: t("common.copy"), hint: `${MOD}+C`, disabled: !hasSel, onClick: act(() => writeText(selected()).catch(() => {})) },
      {
        label: t("sqlEditor.paste"),
        hint: `${MOD}+V`,
        disabled: !editable,
        onClick: () => {
          readText()
            .then((s) => s && v.dispatch(v.state.replaceSelection(s), { userEvent: "input.paste", scrollIntoView: true }))
            .catch(() => {})
            .finally(() => v.focus());
        },
      },
      { label: t("sqlEditor.selectAll"), hint: `${MOD}+A`, onClick: act(() => selectAll(v)) },
      { label: t("sqlEditor.upperCase"), hint: hotkey(km, "upperCase"), divider: true, disabled: !editable, onClick: act(() => changeCase(true)(v)) },
      { label: t("sqlEditor.lowerCase"), hint: hotkey(km, "lowerCase"), disabled: !editable, onClick: act(() => changeCase(false)(v)) },
      { label: t("sqlEditor.toggleComment"), hint: hotkey(km, "toggleComment"), disabled: !editable, onClick: act(() => toggleComment(v)) },
      ...(props.onFormat
        ? [{ label: t("query.format"), hint: hotkey(km, "format"), disabled: !editable, onClick: act(() => latest.current.onFormat?.()) }]
        : []),
      { label: t(editable ? "keys.cmd.find" : "sqlEditor.find"), hint: hotkey(km, "find"), divider: true, onClick: act(() => openSearchPanel(v)) },
    ];
  };

  return (
    <>
      <div
        ref={host}
        className="h-full min-h-0 overflow-hidden selectable"
        onContextMenu={(e) => {
          e.preventDefault();
          setMenuAt({ x: e.clientX, y: e.clientY });
        }}
      />
      <ContextMenu at={menuAt} items={menuAt ? menuItems() : []} onClose={() => setMenuAt(null)} />
    </>
  );
});

const viewerKeys = [...without(defaultKeymap, toggleComment), ...without(searchKeymap, openSearchPanel)];

const viewerTheme = EditorView.theme({
  "&": { minHeight: "0", maxHeight: "inherit", flex: "1 1 auto", backgroundColor: "var(--color-surface)", color: "var(--color-ink)" },
  "&.cm-focused": { outline: "none" },
  ".cm-scroller": { lineHeight: "1.6", overflow: "auto", minHeight: "0", flex: "1 1 auto" },
  ".cm-content": { whiteSpace: "pre", overflowWrap: "normal", wordBreak: "normal" },
  ".cm-line": { whiteSpace: "pre" },
  ".cm-cursorLayer": { display: "none !important" },
  "&.cm-focused > .cm-scroller > .cm-selectionLayer .cm-selectionBackground, .cm-selectionBackground, .cm-content ::selection": {
    backgroundColor: "color-mix(in srgb, var(--color-accent) 22%, transparent) !important",
  },
  ".cm-selectionMatch": { backgroundColor: "color-mix(in srgb, var(--color-accent) 12%, transparent)" },
  "&.cm-focused .cm-matchingBracket": { backgroundColor: "color-mix(in srgb, var(--color-accent) 18%, transparent)", outline: "none" },
  ".cm-panels": { backgroundColor: "var(--color-subtle)", color: "var(--color-ink)", borderColor: "var(--color-line)" },
  ".cm-panels input, .cm-panels button": { fontSize: "12px" },
  ".cm-searchMatch": { backgroundColor: "color-mix(in srgb, #f59e0b 30%, transparent)" },
  ".cm-searchMatch-selected": { backgroundColor: "color-mix(in srgb, #f59e0b 55%, transparent)" },
});

/** 只读的 SQL / DDL 视图：按数据库方言着色，支持选择复制、匹配高亮、Ctrl+F 查找和右键菜单，不带行号栏。 */
export function SqlViewer({
  kind,
  language = "sql",
  value,
  fontSize,
  compact,
  className,
  onOpenQuery,
}: {
  kind: DbKind;
  /** json：按 JSON 着色（搜索引擎的响应和文档）。 */
  language?: "sql" | "json";
  value: string;
  fontSize?: number;
  compact?: boolean;
  className?: string;
  onOpenQuery?: () => void;
}) {
  const { t, locale } = useI18n();
  const { settings } = useSettings();
  const km = useKeymap();
  const host = useRef<HTMLDivElement>(null);
  const view = useRef<EditorView | null>(null);
  const latest = useRef({ onOpenQuery });
  latest.current = { onOpenQuery };
  const lang = useRef(new Compartment());
  const font = useRef(new Compartment());
  const keys = useRef(new Compartment());
  const phrases = useRef(new Compartment());
  const size = fontSize ?? settings?.editor.fontSize ?? 13;
  const family = settings?.editor.fontFamily ?? "";

  const fontExt = (sz: number, fam: string, small?: boolean) =>
    EditorView.theme({
      "&": { fontSize: `${sz}px` },
      ".cm-scroller": { fontFamily: editorFont(fam) },
      ".cm-content": { padding: small ? "8px 0" : "12px 0" },
      ".cm-line": { padding: small ? "0 12px" : "0 16px" },
    });
  const keysExt = (m: Keymap) => Prec.highest(keymap.of(m.find.map((key) => ({ key, run: openSearchPanel, scope: "editor search-panel" }))));

  useEffect(() => {
    const v = new EditorView({
      parent: host.current!,
      state: EditorState.create({
        doc: value,
        extensions: [
          keys.current.of(keysExt(km)),
          highlightSpecialChars(),
          drawSelection(),
          EditorState.allowMultipleSelections.of(true),
          syntaxHighlighting(highlight),
          bracketMatching(),
          rectangularSelection(),
          crosshairCursor(),
          highlightSelectionMatches(),
          keymap.of(viewerKeys),
          EditorState.readOnly.of(true),
          viewerTheme,
          focusKeepScroll,
          lang.current.of(language === "json" ? searchLanguage : DIALECT[kind].language),
          font.current.of(fontExt(size, family, compact)),
          phrases.current.of(phrasesExt()),
        ],
      }),
    });
    view.current = v;
    return () => {
      v.destroy();
      view.current = null;
    };
  }, []);

  useEffect(() => {
    const v = view.current;
    if (!v) return;
    const cur = v.state.doc.toString();
    if (cur === value) return;
    v.dispatch({ changes: { from: 0, to: cur.length, insert: value }, selection: { anchor: 0 } });
    v.scrollDOM.scrollTo(0, 0);
  }, [value]);

  useEffect(() => {
    view.current?.dispatch({ effects: lang.current.reconfigure(language === "json" ? searchLanguage : DIALECT[kind].language) });
  }, [kind, language]);

  useEffect(() => {
    view.current?.dispatch({ effects: font.current.reconfigure(fontExt(size, family, compact)) });
  }, [size, family, compact]);

  useEffect(() => {
    view.current?.dispatch({ effects: keys.current.reconfigure(keysExt(km)) });
  }, [km]);

  useEffect(() => {
    view.current?.dispatch({ effects: phrases.current.reconfigure(phrasesExt()) });
  }, [locale]);

  const [menuAt, setMenuAt] = useState<{ x: number; y: number } | null>(null);
  const menuItems = (): MenuItem[] => {
    const v = view.current;
    if (!v) return [];
    const selected = v.state.selection.ranges
      .filter((r) => !r.empty)
      .map((r) => v.state.sliceDoc(r.from, r.to))
      .join(v.state.lineBreak);
    const act = (f: () => void) => () => {
      f();
      v.focus();
    };
    return [
      {
        label: t("common.copy"),
        hint: `${MOD}+C`,
        onClick: act(() => {
          const text = selected || v.state.doc.toString();
          if (text) writeText(text).catch(() => {});
        }),
      },
      { label: t("sqlEditor.selectAll"), hint: `${MOD}+A`, onClick: act(() => selectAll(v)) },
      ...(onOpenQuery ? [{ label: t("obj.openInQuery"), divider: true, onClick: () => latest.current.onOpenQuery?.() }] : []),
      { label: t("sqlEditor.find"), hint: hotkey(km, "find"), divider: !onOpenQuery, onClick: act(() => openSearchPanel(v)) },
    ];
  };

  return (
    <>
      <div
        ref={host}
        className={cx("flex min-h-0 flex-col overflow-hidden selectable", className)}
        onContextMenu={(e) => {
          e.preventDefault();
          setMenuAt({ x: e.clientX, y: e.clientY });
        }}
      />
      <ContextMenu at={menuAt} items={menuAt ? menuItems() : []} onClose={() => setMenuAt(null)} />
    </>
  );
}

export default SqlEditor;
