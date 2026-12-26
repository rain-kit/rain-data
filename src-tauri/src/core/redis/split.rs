//! 拆分 Redis 命令行：一行一条命令，参数的引号和转义规则与 redis-cli 一致。
//!
//! - 双引号里支持 `\n \r \t \b \a \\ \"` 和 `\xHH`，其他 `\c` 就是 c；
//! - 单引号里只有 `\'` 是转义；
//! - 引号结束后必须是空白或行尾；
//! - 以 `#` 开头的行是注释。

/// 一条命令：在整段文本里的 UTF-16 位置（不含两端空白）和解析出的参数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub start: usize,
    pub end: usize,
    /// 引号不配对时为 None。
    pub args: Option<Vec<Vec<u8>>>,
}

/// 按行拆分，跳过空行和注释。
pub fn lines(text: &str) -> Vec<Line> {
    let mut out = Vec::new();
    let mut pos = 0;
    for raw in text.split('\n') {
        let len: usize = raw.encode_utf16().count();
        let lead = raw.len() - raw.trim_start().len();
        let body = raw.trim();
        if !body.is_empty() && !body.starts_with('#') {
            let start = pos + raw[..lead].encode_utf16().count();
            out.push(Line {
                start,
                end: start + body.encode_utf16().count(),
                args: parse_args(body),
            });
        }
        pos += len + 1;
    }
    out
}

fn is_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

fn hex(b: u8) -> Option<u8> {
    (b as char).to_digit(16).map(|d| d as u8)
}

/// 拆分一行的参数。引号不配对时返回 None。
pub fn parse_args(line: &str) -> Option<Vec<Vec<u8>>> {
    let s = line.as_bytes();
    let mut i = 0;
    let mut out = Vec::new();
    loop {
        while i < s.len() && is_space(s[i]) {
            i += 1;
        }
        if i >= s.len() {
            return Some(out);
        }
        let mut cur = Vec::new();
        let (mut dq, mut sq) = (false, false);
        loop {
            let c = s.get(i).copied();
            if dq {
                match c {
                    None => return None,
                    Some(b'\\') if s.get(i + 1) == Some(&b'x') => {
                        match (
                            s.get(i + 2).and_then(|&b| hex(b)),
                            s.get(i + 3).and_then(|&b| hex(b)),
                        ) {
                            (Some(h), Some(l)) => {
                                cur.push(h * 16 + l);
                                i += 3;
                            }
                            _ => {
                                cur.push(b'x');
                                i += 1;
                            }
                        }
                    }
                    Some(b'\\') if i + 1 < s.len() => {
                        i += 1;
                        cur.push(match s[i] {
                            b'n' => b'\n',
                            b'r' => b'\r',
                            b't' => b'\t',
                            b'b' => 0x08,
                            b'a' => 0x07,
                            o => o,
                        });
                    }
                    Some(b'"') => {
                        if s.get(i + 1).is_some_and(|&b| !is_space(b)) {
                            return None;
                        }
                        i += 1;
                        break;
                    }
                    Some(b) => cur.push(b),
                }
            } else if sq {
                match c {
                    None => return None,
                    Some(b'\\') if s.get(i + 1) == Some(&b'\'') => {
                        i += 1;
                        cur.push(b'\'');
                    }
                    Some(b'\'') => {
                        if s.get(i + 1).is_some_and(|&b| !is_space(b)) {
                            return None;
                        }
                        i += 1;
                        break;
                    }
                    Some(b) => cur.push(b),
                }
            } else {
                match c {
                    None => break,
                    Some(b) if is_space(b) => break,
                    Some(b'"') => dq = true,
                    Some(b'\'') => sq = true,
                    Some(b) => cur.push(b),
                }
            }
            i += 1;
        }
        out.push(cur);
    }
}

/// 把一个参数写成命令行里的形式（`parse_args` 的反向）：没有空白、引号、反斜杠和控制字符的 UTF-8 原样写，
/// 其他加双引号，不能显示的字节写成 `\xHH`。
pub fn quote(arg: &[u8]) -> String {
    let text = std::str::from_utf8(arg).ok();
    if let Some(s) = text
        && !s.is_empty()
        && !s
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '"' | '\'' | '\\'))
    {
        return s.to_string();
    }
    let mut out = String::from("\"");
    let byte = |out: &mut String, b: u8| match b {
        b'\\' => out.push_str("\\\\"),
        b'"' => out.push_str("\\\""),
        b'\n' => out.push_str("\\n"),
        b'\r' => out.push_str("\\r"),
        b'\t' => out.push_str("\\t"),
        0x20..0x7f => out.push(b as char),
        _ => out.push_str(&format!("\\x{b:02x}")),
    };
    match text {
        Some(s) => {
            for c in s.chars() {
                if c.is_ascii() || c.is_control() {
                    let mut buf = [0; 4];
                    for &b in c.encode_utf8(&mut buf).as_bytes() {
                        byte(&mut out, b);
                    }
                } else {
                    out.push(c);
                }
            }
        }
        None => {
            for &b in arg {
                byte(&mut out, b);
            }
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quote_round_trip() {
        assert_eq!(quote(b"user:1"), "user:1");
        assert_eq!(quote("键".as_bytes()), "键");
        assert_eq!(quote(b""), "\"\"");
        assert_eq!(quote(b"a b"), "\"a b\"");
        assert_eq!(quote(b"it's"), "\"it's\"");
        assert_eq!(quote(&[0xff, b'"', b'\n']), r#""\xff\"\n""#);
        for a in [&b"a b"[..], b"", b"\x00\xff", "中 文".as_bytes(), b"q\"\\'"] {
            assert_eq!(parse_args(&quote(a)).unwrap(), [a.to_vec()]);
        }
    }

    fn args(s: &str) -> Vec<String> {
        parse_args(s)
            .unwrap()
            .into_iter()
            .map(|a| String::from_utf8_lossy(&a).into_owned())
            .collect()
    }

    #[test]
    fn plain_and_quoted() {
        assert_eq!(args("SET  a   b"), ["SET", "a", "b"]);
        assert_eq!(args(r#"SET "a b" 'c d'"#), ["SET", "a b", "c d"]);
        assert_eq!(
            args(r#"SET k "line\nnext\t\"q\"\\""#),
            ["SET", "k", "line\nnext\t\"q\"\\"]
        );
        assert_eq!(args(r"SET k 'it\'s \n'"), ["SET", "k", "it's \\n"]);
        assert_eq!(args(r#"SET k "中文""#), ["SET", "k", "中文"]);
        assert_eq!(args(r#"SET k a"b c""#), ["SET", "k", "ab c"]);
        assert_eq!(args(r#""""#), [""]);
        assert!(parse_args("").unwrap().is_empty());
    }

    #[test]
    fn hex_escape() {
        let a = parse_args(r#"SET "\x00\xffz" "\xZZ""#).unwrap();
        assert_eq!(a[1], [0u8, 0xff, b'z']);
        assert_eq!(a[2], b"xZZ");
    }

    #[test]
    fn unbalanced() {
        assert_eq!(parse_args(r#"SET "a"#), None);
        assert_eq!(parse_args("SET 'a"), None);
        assert_eq!(parse_args(r#"SET "a"b"#), None);
        assert_eq!(parse_args("SET 'a'b"), None);
    }

    #[test]
    fn line_ranges() {
        let text = "  GET 键\r\n\n# note\nSET a 'b\n😀 PING ";
        let l = lines(text);
        assert_eq!(l.len(), 3);
        assert_eq!((l[0].start, l[0].end), (2, 7));
        assert!(l[0].args.is_some());
        let u: Vec<u16> = text.encode_utf16().collect();
        assert_eq!(
            String::from_utf16(&u[l[1].start..l[1].end]).unwrap(),
            "SET a 'b"
        );
        assert_eq!(l[1].args, None);
        assert_eq!(
            String::from_utf16(&u[l[2].start..l[2].end]).unwrap(),
            "😀 PING"
        );
    }
}
