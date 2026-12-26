//! 大键分析：按类型统计键数和内存，保留内存最大和元素最多的若干个键。

use redis::Value;
use serde::Serialize;

use super::{Bytes, KvSession, check, int, len_command, text};
use crate::core::db::DbResult;

/// 一个键的大小。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KeySize {
    pub key: Bytes,
    #[serde(rename = "type")]
    pub ty: String,
    /// `MEMORY USAGE` 的字节数（集合类按抽样估计），没有权限时为 None。
    pub memory: Option<u64>,
    /// 元素个数，字符串是字节数；模块类型为 None。
    pub len: Option<u64>,
}

/// 一种类型的合计。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TypeStats {
    #[serde(rename = "type")]
    pub ty: String,
    pub keys: u64,
    pub memory: u64,
    /// 元素总数，字符串是总字节数。
    pub len: u64,
}

/// 按分数保留最大的 n 个：攒到 2n 个时排序截断一次。
struct Top {
    n: usize,
    items: Vec<(u64, KeySize)>,
}

impl Top {
    fn new(n: usize) -> Self {
        Top {
            n,
            items: Vec::new(),
        }
    }

    fn push(&mut self, score: u64, k: KeySize) {
        self.items.push((score, k));
        if self.items.len() >= self.n * 2 {
            self.trim();
        }
    }

    fn trim(&mut self) {
        self.items.sort_by_key(|x| std::cmp::Reverse(x.0));
        self.items.truncate(self.n);
    }

    fn finish(mut self) -> Vec<KeySize> {
        self.trim();
        self.items.into_iter().map(|(_, k)| k).collect()
    }
}

/// 分析的累计结果。
pub struct Analysis {
    types: Vec<TypeStats>,
    biggest: Top,
    longest: Top,
    pub scanned: u64,
    pub memory: u64,
}

impl Analysis {
    /// top 是每个排行保留的键数。
    pub fn new(top: usize) -> Self {
        let n = top.max(1);
        Analysis {
            types: Vec::new(),
            biggest: Top::new(n),
            longest: Top::new(n),
            scanned: 0,
            memory: 0,
        }
    }

    pub fn add(&mut self, k: KeySize) {
        self.scanned += 1;
        let mem = k.memory.unwrap_or(0);
        self.memory += mem;
        let i = match self.types.iter().position(|t| t.ty == k.ty) {
            Some(i) => i,
            None => {
                self.types.push(TypeStats {
                    ty: k.ty.clone(),
                    ..Default::default()
                });
                self.types.len() - 1
            }
        };
        let t = &mut self.types[i];
        t.keys += 1;
        t.memory += mem;
        t.len += k.len.unwrap_or(0);
        if let (Some(len), false) = (k.len, k.ty == "string") {
            self.longest.push(len, k.clone());
        }
        if k.memory.is_some() {
            self.biggest.push(mem, k);
        }
    }

    /// 各类型（按内存从大到小）、内存最大的键、元素最多的键（不含字符串）。
    pub fn finish(self) -> (Vec<TypeStats>, Vec<KeySize>, Vec<KeySize>) {
        let mut types = self.types;
        types.sort_by(|a, b| b.memory.cmp(&a.memory).then(b.keys.cmp(&a.keys)));
        (types, self.biggest.finish(), self.longest.finish())
    }
}

impl KvSession {
    /// 一批键的类型、内存和长度；扫描后已被删除的键跳过。
    pub async fn key_sizes(&self, keys: Vec<Vec<u8>>) -> DbResult<Vec<KeySize>> {
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        let mut p = redis::pipe();
        for k in &keys {
            p.cmd("TYPE").arg(k.as_slice());
            p.cmd("MEMORY").arg("USAGE").arg(k.as_slice());
        }
        let mut r = self.pipeline(&p).await?.into_iter();
        let mut out = Vec::with_capacity(keys.len());
        let mut p = redis::pipe();
        for k in keys {
            let ty = text(check(r.next().unwrap_or(Value::Nil))?).unwrap_or_default();
            let memory = r.next().and_then(|v| int(&v)).map(|n| n.max(0) as u64);
            if ty.is_empty() || ty == "none" {
                continue;
            }
            if let Some(c) = len_command(&ty) {
                p.cmd(c).arg(k.as_slice());
            }
            out.push(KeySize {
                key: Bytes(k),
                ty,
                memory,
                len: None,
            });
        }
        if p.is_empty() {
            return Ok(out);
        }
        let mut lens = self.pipeline(&p).await?.into_iter();
        for k in out.iter_mut().filter(|k| len_command(&k.ty).is_some()) {
            k.len = lens.next().and_then(|v| int(&v)).map(|n| n.max(0) as u64);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(name: &str, ty: &str, memory: Option<u64>, len: Option<u64>) -> KeySize {
        KeySize {
            key: Bytes(name.as_bytes().to_vec()),
            ty: ty.into(),
            memory,
            len,
        }
    }

    #[test]
    fn analysis() {
        let mut a = Analysis::new(2);
        a.add(key("s1", "string", Some(100), Some(10)));
        a.add(key("h1", "hash", Some(500), Some(3)));
        a.add(key("h2", "hash", Some(50), Some(30)));
        a.add(key("l1", "list", Some(300), Some(1000)));
        a.add(key("m1", "ReJSON-RL", None, None));
        assert_eq!((a.scanned, a.memory), (5, 950));
        let (types, biggest, longest) = a.finish();
        assert_eq!(
            types[0],
            TypeStats {
                ty: "hash".into(),
                keys: 2,
                memory: 550,
                len: 33
            }
        );
        assert_eq!(
            types.iter().map(|t| t.ty.as_str()).collect::<Vec<_>>(),
            ["hash", "list", "string", "ReJSON-RL"]
        );
        let names = |l: &[KeySize]| {
            l.iter()
                .map(|k| String::from_utf8_lossy(&k.key.0).into_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(names(&biggest), ["h1", "l1"]);
        assert_eq!(names(&longest), ["l1", "h2"]);
    }

    #[test]
    fn top_keeps_largest() {
        let mut t = Top::new(3);
        for i in 0..100u64 {
            t.push((i * 37) % 101, key(&i.to_string(), "set", Some(i), Some(i)));
        }
        let scores: Vec<u64> = t
            .finish()
            .iter()
            .map(|k| (k.memory.unwrap() * 37) % 101)
            .collect();
        assert_eq!(scores, [100, 99, 98]);
    }
}
