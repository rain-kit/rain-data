//! 按命令名判断命令的性质：是否危险、是否写入、命令行里能否执行。

/// 命令名（大写），参数为空时为空字符串。
pub fn name(args: &[Vec<u8>]) -> String {
    args.first()
        .map(|a| String::from_utf8_lossy(a).to_ascii_uppercase())
        .unwrap_or_default()
}

fn sub(args: &[Vec<u8>]) -> String {
    args.get(1)
        .map(|a| String::from_utf8_lossy(a).to_ascii_uppercase())
        .unwrap_or_default()
}

/// 危险命令：清空数据、阻塞服务器、改变服务器配置或复制关系，执行前要确认。
pub fn danger(args: &[Vec<u8>]) -> bool {
    match name(args).as_str() {
        "FLUSHDB" | "FLUSHALL" | "KEYS" | "SHUTDOWN" | "DEBUG" | "SWAPDB" | "REPLICAOF"
        | "SLAVEOF" | "FAILOVER" | "MIGRATE" => true,
        "CONFIG" => matches!(sub(args).as_str(), "SET" | "RESETSTAT" | "REWRITE"),
        "SCRIPT" | "FUNCTION" => sub(args) == "FLUSH",
        "CLUSTER" => matches!(
            sub(args).as_str(),
            "RESET" | "FLUSHSLOTS" | "FAILOVER" | "FORGET"
        ),
        "CLIENT" => sub(args) == "KILL",
        "ACL" => matches!(sub(args).as_str(), "SETUSER" | "DELUSER" | "LOAD"),
        _ => false,
    }
}

/// 会修改数据的命令。服务器的 COMMAND INFO 不可用时以这里为准。
pub fn builtin_write(args: &[Vec<u8>]) -> bool {
    let n = name(args);
    if danger(args) {
        return n != "KEYS";
    }
    // 这些命令有的子命令只读，服务器给出的标记区分不了，或者不算写入数据但会改变服务器状态。
    match n.as_str() {
        "SLOWLOG" | "LATENCY" => return sub(args) == "RESET",
        "ACL" => return sub(args) == "SAVE",
        "MODULE" => return matches!(sub(args).as_str(), "LOAD" | "LOADEX" | "UNLOAD"),
        "CLUSTER" => {
            return matches!(
                sub(args).as_str(),
                "MEET"
                    | "ADDSLOTS"
                    | "ADDSLOTSRANGE"
                    | "DELSLOTS"
                    | "DELSLOTSRANGE"
                    | "SETSLOT"
                    | "REPLICATE"
                    | "BUMPEPOCH"
                    | "SET-CONFIG-EPOCH"
                    | "SAVECONFIG"
            );
        }
        "PUBLISH" | "SPUBLISH" => return true,
        _ => {}
    }
    matches!(
        n.as_str(),
        "SET"
            | "SETNX"
            | "SETEX"
            | "PSETEX"
            | "MSET"
            | "MSETNX"
            | "GETSET"
            | "GETDEL"
            | "GETEX"
            | "APPEND"
            | "SETRANGE"
            | "SETBIT"
            | "BITFIELD"
            | "BITOP"
            | "INCR"
            | "INCRBY"
            | "INCRBYFLOAT"
            | "DECR"
            | "DECRBY"
            | "DEL"
            | "UNLINK"
            | "RENAME"
            | "RENAMENX"
            | "MOVE"
            | "COPY"
            | "RESTORE"
            | "EXPIRE"
            | "PEXPIRE"
            | "EXPIREAT"
            | "PEXPIREAT"
            | "PERSIST"
            | "HSET"
            | "HSETNX"
            | "HMSET"
            | "HDEL"
            | "HINCRBY"
            | "HINCRBYFLOAT"
            | "HEXPIRE"
            | "HPEXPIRE"
            | "HPERSIST"
            | "HGETDEL"
            | "HGETEX"
            | "HSETEX"
            | "LPUSH"
            | "LPUSHX"
            | "RPUSH"
            | "RPUSHX"
            | "LPOP"
            | "RPOP"
            | "LSET"
            | "LREM"
            | "LTRIM"
            | "LINSERT"
            | "LMOVE"
            | "RPOPLPUSH"
            | "BLPOP"
            | "BRPOP"
            | "BLMOVE"
            | "BRPOPLPUSH"
            | "LMPOP"
            | "BLMPOP"
            | "SADD"
            | "SREM"
            | "SPOP"
            | "SMOVE"
            | "SINTERSTORE"
            | "SUNIONSTORE"
            | "SDIFFSTORE"
            | "ZADD"
            | "ZREM"
            | "ZINCRBY"
            | "ZPOPMIN"
            | "ZPOPMAX"
            | "BZPOPMIN"
            | "BZPOPMAX"
            | "ZMPOP"
            | "BZMPOP"
            | "ZREMRANGEBYRANK"
            | "ZREMRANGEBYSCORE"
            | "ZREMRANGEBYLEX"
            | "ZRANGESTORE"
            | "ZUNIONSTORE"
            | "ZINTERSTORE"
            | "ZDIFFSTORE"
            | "XADD"
            | "XDEL"
            | "XTRIM"
            | "XGROUP"
            | "XACK"
            | "XCLAIM"
            | "XAUTOCLAIM"
            | "XSETID"
            | "PFADD"
            | "PFMERGE"
            | "GEOADD"
            | "GEOSEARCHSTORE"
            | "SORT"
            | "EVAL"
            | "EVALSHA"
            | "FCALL"
            | "SCRIPT"
            | "FUNCTION"
            | "FLUSHDB"
            | "FLUSHALL"
            | "SWAPDB"
            | "MIGRATE"
            | "JSON.SET"
            | "JSON.DEL"
    )
}

/// 命令行里不能执行的命令：订阅和 MONITOR 会让连接进入推送模式，不再返回普通结果。
/// 执行 Lua 脚本的命令，停止时要用 `SCRIPT KILL`。
pub fn is_script(args: &[Vec<u8>]) -> bool {
    matches!(
        name(args).as_str(),
        "EVAL" | "EVALSHA" | "EVAL_RO" | "EVALSHA_RO"
    )
}

pub fn unsupported(args: &[Vec<u8>]) -> bool {
    match name(args).as_str() {
        "SUBSCRIBE" | "PSUBSCRIBE" | "SSUBSCRIBE" | "MONITOR" | "SYNC" | "PSYNC" | "RESET"
        | "QUIT" | "HELLO" => true,
        "CLIENT" => sub(args) == "REPLY",
        _ => false,
    }
}

/// 参数里可能有密码的命令，不记入历史。
pub fn sensitive(args: &[Vec<u8>]) -> bool {
    let has = |word: &str| {
        args.iter()
            .skip(1)
            .any(|a| a.eq_ignore_ascii_case(word.as_bytes()))
    };
    match name(args).as_str() {
        "AUTH" => true,
        "ACL" => sub(args) == "SETUSER",
        "CONFIG" => {
            sub(args) == "SET" && (has("requirepass") || has("masterauth") || has("masteruser"))
        }
        "MIGRATE" => has("AUTH") || has("AUTH2"),
        _ => false,
    }
}

/// 改变当前数据库的命令，执行成功后返回新的数据库编号。
pub fn select_db(args: &[Vec<u8>]) -> Option<u32> {
    if name(args) != "SELECT" || args.len() != 2 {
        return None;
    }
    std::str::from_utf8(&args[1]).ok()?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(s: &str) -> Vec<Vec<u8>> {
        s.split(' ').map(|p| p.as_bytes().to_vec()).collect()
    }

    #[test]
    fn classify() {
        assert!(danger(&a("flushall")));
        assert!(danger(&a("config set maxmemory 1")));
        assert!(!danger(&a("config get maxmemory")));
        assert!(danger(&a("KEYS *")));
        assert!(!builtin_write(&a("KEYS *")));
        assert!(builtin_write(&a("flushdb")));
        assert!(builtin_write(&a("hset h f v")));
        assert!(builtin_write(&a("eval x 0")));
        assert!(!builtin_write(&a("GET k")));
        assert!(builtin_write(&a("publish ch m")));
        assert!(builtin_write(&a("slowlog reset")));
        assert!(!builtin_write(&a("slowlog get 10")));
        assert!(builtin_write(&a("cluster setslot 1 node x")));
        assert!(!builtin_write(&a("cluster nodes")));
        assert!(unsupported(&a("subscribe ch")));
        assert!(unsupported(&a("client reply off")));
        assert!(!unsupported(&a("client list")));
        assert_eq!(select_db(&a("select 3")), Some(3));
        assert_eq!(select_db(&a("select x")), None);
        assert!(sensitive(&a("auth user pw")));
        assert!(sensitive(&a("ACL setuser u on >pw")));
        assert!(sensitive(&a("config set requirepass pw")));
        assert!(!sensitive(&a("config set maxmemory 1")));
        assert!(sensitive(&a("migrate h 6379 k 0 1000 AUTH pw")));
        assert!(!sensitive(&a("get auth")));
    }
}
