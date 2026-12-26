//! 数据同步的差异明细：每张表的每种差异写到一个文件，一行一条 JSON；另有索引文件按顺序记录每条的位置（8 字节），
//! 分页查看时直接定位，表再大也不占内存。

use std::fs::File;
use std::io::{self, BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::core::db::Cell;

/// 一条差异：插入只有 source，删除只有 target，更新两边都有，changed 是不同的列。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Record {
    pub source: Vec<Cell>,
    pub target: Vec<Cell>,
    pub changed: Vec<u32>,
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum V {
    T(String),
    B { h: String },
}

#[derive(Serialize, Deserialize, Default)]
struct Stored {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    s: Vec<Option<V>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    t: Vec<Option<V>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    c: Vec<u32>,
}

fn store(row: &[Cell]) -> Vec<Option<V>> {
    row.iter()
        .map(|c| match c {
            Cell::Null => None,
            Cell::Text(s) => Some(V::T(s.clone())),
            Cell::Bin { hex, .. } => Some(V::B { h: hex.clone() }),
        })
        .collect()
}

fn load(row: Vec<Option<V>>) -> Vec<Cell> {
    row.into_iter()
        .map(|v| match v {
            None => Cell::Null,
            Some(V::T(s)) => Cell::Text(s),
            Some(V::B { h }) => Cell::Bin {
                len: h.len() / 2,
                hex: h,
            },
        })
        .collect()
}

fn paths(base: &Path) -> (PathBuf, PathBuf) {
    (base.with_extension("jsonl"), base.with_extension("idx"))
}

pub struct DiffWriter {
    base: PathBuf,
    data: BufWriter<File>,
    index: BufWriter<File>,
    pos: u64,
    count: u64,
}

impl DiffWriter {
    /// base 是不带扩展名的路径，写出 base.jsonl 和 base.idx。
    pub fn create(base: &Path) -> io::Result<Self> {
        let (d, i) = paths(base);
        Ok(DiffWriter {
            base: base.to_path_buf(),
            data: BufWriter::with_capacity(1 << 16, File::create(d)?),
            index: BufWriter::new(File::create(i)?),
            pos: 0,
            count: 0,
        })
    }

    /// 追加一条，返回它的序号。
    pub fn push(&mut self, r: &Record) -> io::Result<u64> {
        let s = Stored {
            s: store(&r.source),
            t: store(&r.target),
            c: r.changed.clone(),
        };
        let mut line = serde_json::to_vec(&s).map_err(io::Error::other)?;
        line.push(b'\n');
        self.data.write_all(&line)?;
        self.index.write_all(&self.pos.to_le_bytes())?;
        self.pos += line.len() as u64;
        self.count += 1;
        Ok(self.count - 1)
    }

    pub fn finish(mut self) -> io::Result<DiffFile> {
        self.data.flush()?;
        self.index.flush()?;
        Ok(DiffFile {
            base: self.base,
            count: self.count,
        })
    }
}

/// 写完的差异文件。
#[derive(Debug, Clone)]
pub struct DiffFile {
    base: PathBuf,
    pub count: u64,
}

fn parse(line: &[u8]) -> io::Result<Record> {
    let s: Stored = serde_json::from_slice(line).map_err(io::Error::other)?;
    Ok(Record {
        source: load(s.s),
        target: load(s.t),
        changed: s.c,
    })
}

impl DiffFile {
    /// 从第 offset 条开始最多 limit 条。
    pub fn page(&self, offset: u64, limit: usize) -> io::Result<Vec<Record>> {
        if offset >= self.count || limit == 0 {
            return Ok(Vec::new());
        }
        let (d, i) = paths(&self.base);
        let mut idx = File::open(i)?;
        idx.seek(SeekFrom::Start(offset * 8))?;
        let mut pos = [0u8; 8];
        idx.read_exact(&mut pos)?;
        let mut data = BufReader::new(File::open(d)?);
        data.seek(SeekFrom::Start(u64::from_le_bytes(pos)))?;
        let n = limit.min((self.count - offset) as usize);
        let mut out = Vec::with_capacity(n);
        let mut line = Vec::new();
        for _ in 0..n {
            line.clear();
            if data.read_until(b'\n', &mut line)? == 0 {
                break;
            }
            out.push(parse(&line)?);
        }
        Ok(out)
    }

    /// 按顺序读出全部记录。
    pub fn iter(&self) -> io::Result<DiffIter> {
        let (d, _) = paths(&self.base);
        Ok(DiffIter {
            data: BufReader::with_capacity(1 << 16, File::open(d)?),
            next: 0,
            line: Vec::new(),
        })
    }
}

pub struct DiffIter {
    data: BufReader<File>,
    next: u64,
    line: Vec<u8>,
}

impl Iterator for DiffIter {
    /// 序号和记录。
    type Item = io::Result<(u64, Record)>;

    fn next(&mut self) -> Option<Self::Item> {
        self.line.clear();
        match self.data.read_until(b'\n', &mut self.line) {
            Ok(0) => None,
            Ok(_) => {
                let i = self.next;
                self.next += 1;
                Some(parse(&self.line).map(|r| (i, r)))
            }
            Err(e) => Some(Err(e)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_page_iterate() {
        let dir = std::env::temp_dir().join(format!("rdata-diff-{}", crate::util::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut w = DiffWriter::create(&dir.join("t0-update")).unwrap();
        for i in 0..10 {
            let r = Record {
                source: vec![
                    Cell::Text(i.to_string()),
                    Cell::Text(format!("新{i}\n\"x\"")),
                    Cell::bin(&[i as u8, 0xff]),
                ],
                target: vec![Cell::Text(i.to_string()), Cell::Null, Cell::bin(&[])],
                changed: vec![1, 2],
            };
            assert_eq!(w.push(&r).unwrap(), i);
        }
        let f = w.finish().unwrap();
        assert_eq!(f.count, 10);
        let page = f.page(7, 5).unwrap();
        assert_eq!(page.len(), 3);
        assert_eq!(page[0].source[0], Cell::Text("7".into()));
        assert_eq!(page[0].source[1], Cell::Text("新7\n\"x\"".into()));
        assert_eq!(page[0].source[2], Cell::bin(&[7, 0xff]));
        assert_eq!(page[0].target[1], Cell::Null);
        assert_eq!(page[0].changed, vec![1, 2]);
        assert!(f.page(10, 5).unwrap().is_empty());
        let all: Vec<(u64, Record)> = f.iter().unwrap().map(|r| r.unwrap()).collect();
        assert_eq!(all.len(), 10);
        assert_eq!(all[9].0, 9);
        assert_eq!(all[9].1.target[0], Cell::Text("9".into()));

        let mut w = DiffWriter::create(&dir.join("t0-insert")).unwrap();
        w.push(&Record {
            source: vec![Cell::Text("a".into())],
            ..Default::default()
        })
        .unwrap();
        let f = w.finish().unwrap();
        let r = &f.page(0, 1).unwrap()[0];
        assert!(r.target.is_empty() && r.changed.is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }
}
