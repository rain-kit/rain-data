//! 命令补全用的命令说明：7.0 以上来自 `COMMAND DOCS`，更早的版本用内置列表。

use redis::Value;
use serde::Serialize;

use super::{items, named, take, text};

/// 哪些参数是键名，用于补全键名。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum KeyArgs {
    None,
    /// 第一个参数。
    First,
    /// 从第一个参数起全部（`DEL key [key ...]`）。
    All,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandDoc {
    /// 大写，子命令用空格隔开（`CLIENT KILL`）。
    pub name: String,
    /// 参数写法（不含命令名），如 `key value [NX | XX]`。
    pub syntax: String,
    /// 服务器提供的说明（英文），内置列表为空。
    pub summary: String,
    pub group: String,
    pub since: String,
    pub keys: KeyArgs,
    pub deprecated: bool,
}

struct Arg {
    name: String,
    ty: String,
    token: Option<String>,
    display: Option<String>,
    optional: bool,
    multiple: bool,
    multiple_token: bool,
    children: Vec<Arg>,
}

fn parse_arg(v: Value) -> Arg {
    let mut f = named(v);
    let flags: Vec<String> = items(take(&mut f, "flags"))
        .into_iter()
        .filter_map(text)
        .collect();
    let has = |s: &str| flags.iter().any(|f| f == s);
    Arg {
        name: text(take(&mut f, "name")).unwrap_or_default(),
        ty: text(take(&mut f, "type")).unwrap_or_default(),
        token: text(take(&mut f, "token")),
        display: text(take(&mut f, "display_text")),
        optional: has("optional"),
        multiple: has("multiple"),
        multiple_token: has("multiple_token"),
        children: items(take(&mut f, "arguments"))
            .into_iter()
            .map(parse_arg)
            .collect(),
    }
}

fn arg_syntax(a: &Arg) -> String {
    let inner = match a.ty.as_str() {
        "pure-token" => a.token.clone().unwrap_or_else(|| a.name.clone()),
        "oneof" => {
            let j = a
                .children
                .iter()
                .map(arg_syntax)
                .collect::<Vec<_>>()
                .join(" | ");
            if a.optional && (a.token.is_none() || a.multiple) {
                j
            } else {
                format!("<{j}>")
            }
        }
        "block" => a
            .children
            .iter()
            .map(arg_syntax)
            .collect::<Vec<_>>()
            .join(" "),
        _ => a.display.clone().unwrap_or_else(|| a.name.clone()),
    };
    let one = |x: &str| match &a.token {
        Some(t) if a.ty != "pure-token" => format!("{t} {x}"),
        _ => x.to_string(),
    };
    let s = if a.multiple {
        let first = one(&inner);
        if a.multiple_token {
            format!("{first} [{first} ...]")
        } else {
            format!("{first} [{inner} ...]")
        }
    } else {
        one(&inner)
    };
    if a.optional { format!("[{s}]") } else { s }
}

fn key_args(args: &[Arg]) -> KeyArgs {
    match args.first() {
        Some(a) if a.ty == "key" && a.token.is_none() => {
            if a.multiple {
                KeyArgs::All
            } else {
                KeyArgs::First
            }
        }
        _ => KeyArgs::None,
    }
}

fn parse_doc(name: String, v: Value, out: &mut Vec<CommandDoc>) {
    let mut f = named(v);
    let args: Vec<Arg> = items(take(&mut f, "arguments"))
        .into_iter()
        .map(parse_arg)
        .collect();
    let flags: Vec<String> = items(take(&mut f, "doc_flags"))
        .into_iter()
        .filter_map(text)
        .collect();
    let subs = take(&mut f, "subcommands");
    out.push(CommandDoc {
        name: name.replace('|', " ").to_ascii_uppercase(),
        syntax: args.iter().map(arg_syntax).collect::<Vec<_>>().join(" "),
        summary: text(take(&mut f, "summary")).unwrap_or_default(),
        group: text(take(&mut f, "group")).unwrap_or_default(),
        since: text(take(&mut f, "since")).unwrap_or_default(),
        keys: key_args(&args),
        deprecated: flags.iter().any(|f| f == "deprecated"),
    });
    for (sub, v) in named(subs) {
        parse_doc(sub, v, out);
    }
}

/// 解析 `COMMAND DOCS` 的回复，子命令单独列出。
pub fn parse_docs(v: Value) -> Vec<CommandDoc> {
    let mut out = Vec::new();
    for (name, v) in named(v) {
        parse_doc(name, v, &mut out);
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// 内置列表：每行 `命令名|参数写法`。
const BUILTIN: &str = "\
APPEND|key value
AUTH|[username] password
BGREWRITEAOF|
BGSAVE|[SCHEDULE]
BITCOUNT|key [start end [BYTE | BIT]]
BITFIELD|key [GET encoding offset | [OVERFLOW <WRAP | SAT | FAIL>] <SET encoding offset value | INCRBY encoding offset increment> [GET encoding offset | [OVERFLOW <WRAP | SAT | FAIL>] <SET encoding offset value | INCRBY encoding offset increment> ...]]
BITOP|<AND | OR | XOR | NOT> destkey key [key ...]
BITPOS|key bit [start [end [BYTE | BIT]]]
BLMOVE|source destination <LEFT | RIGHT> <LEFT | RIGHT> timeout
BLPOP|key [key ...] timeout
BRPOP|key [key ...] timeout
BRPOPLPUSH|source destination timeout
BZPOPMAX|key [key ...] timeout
BZPOPMIN|key [key ...] timeout
CLIENT GETNAME|
CLIENT ID|
CLIENT INFO|
CLIENT KILL|[ID client-id] [TYPE <NORMAL | MASTER | SLAVE | REPLICA | PUBSUB>] [USER username] [ADDR ip:port] [LADDR ip:port] [SKIPME <YES | NO>]
CLIENT LIST|[TYPE <NORMAL | MASTER | REPLICA | PUBSUB>] [ID client-id [client-id ...]]
CLIENT PAUSE|timeout [WRITE | ALL]
CLIENT SETNAME|connection-name
CLIENT UNBLOCK|client-id [TIMEOUT | ERROR]
CLIENT UNPAUSE|
CLUSTER INFO|
CLUSTER KEYSLOT|key
CLUSTER NODES|
CLUSTER SHARDS|
CLUSTER SLOTS|
COMMAND|
COMMAND COUNT|
COMMAND INFO|[command-name [command-name ...]]
CONFIG GET|parameter [parameter ...]
CONFIG RESETSTAT|
CONFIG REWRITE|
CONFIG SET|parameter value [parameter value ...]
COPY|source destination [DB destination-db] [REPLACE]
DBSIZE|
DECR|key
DECRBY|key decrement
DEL|key [key ...]
DISCARD|
DUMP|key
ECHO|message
EVAL|script numkeys [key [key ...]] [arg [arg ...]]
EVALSHA|sha1 numkeys [key [key ...]] [arg [arg ...]]
EXEC|
EXISTS|key [key ...]
EXPIRE|key seconds [NX | XX | GT | LT]
EXPIREAT|key unix-time-seconds [NX | XX | GT | LT]
EXPIRETIME|key
FLUSHALL|[ASYNC | SYNC]
FLUSHDB|[ASYNC | SYNC]
GEOADD|key [NX | XX] [CH] longitude latitude member [longitude latitude member ...]
GEODIST|key member1 member2 [M | KM | FT | MI]
GEOHASH|key [member [member ...]]
GEOPOS|key [member [member ...]]
GEOSEARCH|key <FROMMEMBER member | FROMLONLAT longitude latitude> <BYRADIUS radius <M | KM | FT | MI> | BYBOX width height <M | KM | FT | MI>> [ASC | DESC] [COUNT count [ANY]] [WITHCOORD] [WITHDIST] [WITHHASH]
GET|key
GETBIT|key offset
GETDEL|key
GETEX|key [EX seconds | PX milliseconds | EXAT unix-time-seconds | PXAT unix-time-milliseconds | PERSIST]
GETRANGE|key start end
GETSET|key value
HDEL|key field [field ...]
HEXISTS|key field
HGET|key field
HGETALL|key
HINCRBY|key field increment
HINCRBYFLOAT|key field increment
HKEYS|key
HLEN|key
HMGET|key field [field ...]
HMSET|key field value [field value ...]
HRANDFIELD|key [count [WITHVALUES]]
HSCAN|key cursor [MATCH pattern] [COUNT count]
HSET|key field value [field value ...]
HSETNX|key field value
HSTRLEN|key field
HVALS|key
INCR|key
INCRBY|key increment
INCRBYFLOAT|key increment
INFO|[section [section ...]]
KEYS|pattern
LASTSAVE|
LINDEX|key index
LINSERT|key <BEFORE | AFTER> pivot element
LLEN|key
LMOVE|source destination <LEFT | RIGHT> <LEFT | RIGHT>
LPOP|key [count]
LPOS|key element [RANK rank] [COUNT num-matches] [MAXLEN len]
LPUSH|key element [element ...]
LPUSHX|key element [element ...]
LRANGE|key start stop
LREM|key count element
LSET|key index element
LTRIM|key start stop
MEMORY USAGE|key [SAMPLES count]
MGET|key [key ...]
MOVE|key db
MSET|key value [key value ...]
MSETNX|key value [key value ...]
MULTI|
OBJECT ENCODING|key
OBJECT FREQ|key
OBJECT IDLETIME|key
OBJECT REFCOUNT|key
PERSIST|key
PEXPIRE|key milliseconds [NX | XX | GT | LT]
PEXPIREAT|key unix-time-milliseconds [NX | XX | GT | LT]
PEXPIRETIME|key
PFADD|key [element [element ...]]
PFCOUNT|key [key ...]
PFMERGE|destkey [sourcekey [sourcekey ...]]
PING|[message]
PSETEX|key milliseconds value
PTTL|key
PUBLISH|channel message
PUBSUB CHANNELS|[pattern]
PUBSUB NUMPAT|
PUBSUB NUMSUB|[channel [channel ...]]
RANDOMKEY|
RENAME|key newkey
RENAMENX|key newkey
RESTORE|key ttl serialized-value [REPLACE] [ABSTTL] [IDLETIME seconds] [FREQ frequency]
ROLE|
RPOP|key [count]
RPOPLPUSH|source destination
RPUSH|key element [element ...]
RPUSHX|key element [element ...]
SADD|key member [member ...]
SAVE|
SCAN|cursor [MATCH pattern] [COUNT count] [TYPE type]
SCARD|key
SCRIPT EXISTS|sha1 [sha1 ...]
SCRIPT FLUSH|[ASYNC | SYNC]
SCRIPT LOAD|script
SDIFF|key [key ...]
SDIFFSTORE|destination key [key ...]
SELECT|index
SET|key value [NX | XX] [GET] [EX seconds | PX milliseconds | EXAT unix-time-seconds | PXAT unix-time-milliseconds | KEEPTTL]
SETBIT|key offset value
SETEX|key seconds value
SETNX|key value
SETRANGE|key offset value
SINTER|key [key ...]
SINTERSTORE|destination key [key ...]
SISMEMBER|key member
SLOWLOG GET|[count]
SLOWLOG LEN|
SLOWLOG RESET|
SMEMBERS|key
SMISMEMBER|key member [member ...]
SMOVE|source destination member
SORT|key [BY pattern] [LIMIT offset count] [GET pattern [GET pattern ...]] [ASC | DESC] [ALPHA] [STORE destination]
SPOP|key [count]
SRANDMEMBER|key [count]
SREM|key member [member ...]
SSCAN|key cursor [MATCH pattern] [COUNT count]
STRLEN|key
SUNION|key [key ...]
SUNIONSTORE|destination key [key ...]
SWAPDB|index1 index2
TIME|
TOUCH|key [key ...]
TTL|key
TYPE|key
UNLINK|key [key ...]
UNWATCH|
WAIT|numreplicas timeout
WATCH|key [key ...]
XACK|key group id [id ...]
XADD|key [NOMKSTREAM] [<MAXLEN | MINID> [= | ~] threshold [LIMIT count]] <* | id> field value [field value ...]
XAUTOCLAIM|key group consumer min-idle-time start [COUNT count] [JUSTID]
XCLAIM|key group consumer min-idle-time id [id ...] [IDLE ms] [TIME unix-time-milliseconds] [RETRYCOUNT count] [FORCE] [JUSTID]
XDEL|key id [id ...]
XGROUP CREATE|key group <id | $> [MKSTREAM] [ENTRIESREAD entries-read]
XGROUP CREATECONSUMER|key group consumer
XGROUP DELCONSUMER|key group consumer
XGROUP DESTROY|key group
XGROUP SETID|key group <id | $>
XINFO CONSUMERS|key group
XINFO GROUPS|key
XINFO STREAM|key [FULL [COUNT count]]
XLEN|key
XPENDING|key group [[IDLE min-idle-time] start end count [consumer]]
XRANGE|key start end [COUNT count]
XREAD|[COUNT count] [BLOCK milliseconds] STREAMS key [key ...] id [id ...]
XREADGROUP|GROUP group consumer [COUNT count] [BLOCK milliseconds] [NOACK] STREAMS key [key ...] id [id ...]
XREVRANGE|key end start [COUNT count]
XTRIM|key <MAXLEN | MINID> [= | ~] threshold [LIMIT count]
ZADD|key [NX | XX] [GT | LT] [CH] [INCR] score member [score member ...]
ZCARD|key
ZCOUNT|key min max
ZDIFF|numkeys key [key ...] [WITHSCORES]
ZINCRBY|key increment member
ZINTER|numkeys key [key ...] [WEIGHTS weight [weight ...]] [AGGREGATE <SUM | MIN | MAX>] [WITHSCORES]
ZLEXCOUNT|key min max
ZMSCORE|key member [member ...]
ZPOPMAX|key [count]
ZPOPMIN|key [count]
ZRANDMEMBER|key [count [WITHSCORES]]
ZRANGE|key start stop [BYSCORE | BYLEX] [REV] [LIMIT offset count] [WITHSCORES]
ZRANGEBYLEX|key min max [LIMIT offset count]
ZRANGEBYSCORE|key min max [WITHSCORES] [LIMIT offset count]
ZRANK|key member [WITHSCORE]
ZREM|key member [member ...]
ZREMRANGEBYLEX|key min max
ZREMRANGEBYRANK|key start stop
ZREMRANGEBYSCORE|key min max
ZREVRANGE|key start stop [WITHSCORES]
ZREVRANGEBYSCORE|key max min [WITHSCORES] [LIMIT offset count]
ZREVRANK|key member [WITHSCORE]
ZSCAN|key cursor [MATCH pattern] [COUNT count]
ZSCORE|key member
ZUNION|numkeys key [key ...] [WEIGHTS weight [weight ...]] [AGGREGATE <SUM | MIN | MAX>] [WITHSCORES]
ZUNIONSTORE|destination numkeys key [key ...] [WEIGHTS weight [weight ...]] [AGGREGATE <SUM | MIN | MAX>]
";

/// 内置的常用命令，用于没有 `COMMAND DOCS` 的服务器。
pub fn builtin() -> Vec<CommandDoc> {
    BUILTIN
        .lines()
        .filter_map(|l| l.split_once('|'))
        .map(|(name, syntax)| CommandDoc {
            name: name.to_string(),
            syntax: syntax.to_string(),
            summary: String::new(),
            group: String::new(),
            since: String::new(),
            keys: if syntax.starts_with("key [key ...]") {
                KeyArgs::All
            } else if syntax == "key" || syntax.starts_with("key ") {
                KeyArgs::First
            } else {
                KeyArgs::None
            },
            deprecated: false,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &str) -> Value {
        Value::BulkString(v.as_bytes().to_vec())
    }

    fn map(pairs: Vec<(&str, Value)>) -> Value {
        Value::Array(pairs.into_iter().flat_map(|(k, v)| [s(k), v]).collect())
    }

    fn flags(f: &[&str]) -> Value {
        Value::Array(
            f.iter()
                .map(|x| Value::SimpleString(x.to_string()))
                .collect(),
        )
    }

    #[test]
    fn docs_syntax() {
        let set = map(vec![
            ("summary", s("Sets the string value of a key.")),
            ("since", s("1.0.0")),
            ("group", s("string")),
            (
                "arguments",
                Value::Array(vec![
                    map(vec![("name", s("key")), ("type", s("key"))]),
                    map(vec![("name", s("value")), ("type", s("string"))]),
                    map(vec![
                        ("name", s("condition")),
                        ("type", s("oneof")),
                        ("flags", flags(&["optional"])),
                        (
                            "arguments",
                            Value::Array(vec![
                                map(vec![
                                    ("name", s("nx")),
                                    ("type", s("pure-token")),
                                    ("token", s("NX")),
                                ]),
                                map(vec![
                                    ("name", s("xx")),
                                    ("type", s("pure-token")),
                                    ("token", s("XX")),
                                ]),
                            ]),
                        ),
                    ]),
                    map(vec![
                        ("name", s("seconds")),
                        ("type", s("integer")),
                        ("token", s("EX")),
                        ("flags", flags(&["optional"])),
                    ]),
                ]),
            ),
        ]);
        let del = map(vec![(
            "arguments",
            Value::Array(vec![map(vec![
                ("name", s("key")),
                ("type", s("key")),
                ("flags", flags(&["multiple"])),
            ])]),
        )]);
        let client = map(vec![(
            "subcommands",
            map(vec![(
                "client|kill",
                map(vec![("doc_flags", flags(&["deprecated"]))]),
            )]),
        )]);
        let docs = parse_docs(Value::Array(vec![
            s("set"),
            set,
            s("del"),
            del,
            s("client"),
            client,
        ]));
        let names: Vec<_> = docs.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, ["CLIENT", "CLIENT KILL", "DEL", "SET"]);
        assert!(docs[1].deprecated);
        assert_eq!(docs[2].syntax, "key [key ...]");
        assert_eq!(docs[2].keys, KeyArgs::All);
        assert_eq!(docs[3].syntax, "key value [NX | XX] [EX seconds]");
        assert_eq!(docs[3].keys, KeyArgs::First);
        assert_eq!(docs[3].group, "string");
    }

    #[test]
    fn builtin_list() {
        let b = builtin();
        let get = |n: &str| b.iter().find(|d| d.name == n).unwrap();
        assert_eq!(get("DEL").keys, KeyArgs::All);
        assert_eq!(get("GET").keys, KeyArgs::First);
        assert_eq!(get("PING").keys, KeyArgs::None);
        assert_eq!(get("DBSIZE").syntax, "");
        assert!(
            b.windows(2).all(|w| w[0].name < w[1].name),
            "内置列表要按名称排序"
        );
    }
}
