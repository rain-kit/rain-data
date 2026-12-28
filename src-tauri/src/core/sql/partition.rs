//! Oracle 的分区子句（`TableDef.partition_by`）：拆开比较，生成能直接执行的修改语句。
//! 文本由 `core/db/oracle/partition` 按固定格式拼出。

use super::design::same_text;

const MOVEMENT: &str = "ENABLE ROW MOVEMENT";

/// 允许更新分区键时写在分区子句的末尾。
pub fn with_movement(partition_by: String) -> String {
    format!("{partition_by}\n{MOVEMENT}")
}

/// 引用分区用的外键名，其他分区方式返回 None。
pub fn reference(partition_by: &str) -> Option<&str> {
    let s = partition_by.trim().strip_prefix("REFERENCE (\"")?;
    Some(&s[..s.find("\")")?])
}

struct Clause<'a> {
    /// 分区方式、分区键和子分区的写法，不含间隔。
    head: String,
    interval: &'a str,
    parts: Vec<&'a str>,
    movement: bool,
}

/// 最外层的括号：(左括号, 右括号)，以及最外层的逗号。
fn scan(s: &str) -> (Vec<(usize, usize)>, Vec<usize>) {
    let (mut groups, mut commas) = (Vec::new(), Vec::new());
    let (mut depth, mut start, mut quote) = (0usize, 0, 0u8);
    for (i, b) in s.bytes().enumerate() {
        match b {
            _ if quote != 0 => {
                if b == quote {
                    quote = 0;
                }
            }
            b'\'' | b'"' => quote = b,
            b'(' => {
                if depth == 0 {
                    start = i;
                }
                depth += 1;
            }
            b')' if depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    groups.push((start, i));
                }
            }
            b',' if depth == 0 => commas.push(i),
            _ => {}
        }
    }
    (groups, commas)
}

fn parse(text: &str) -> Clause<'_> {
    let text = text.trim();
    let (text, movement) = match text.strip_suffix(MOVEMENT) {
        Some(t) => (t.trim_end(), true),
        None => (text, false),
    };
    let (groups, _) = scan(text);
    let mut head = text;
    let mut parts = Vec::new();
    if let Some(&(a, b)) = groups.last()
        && b + 1 == text.len()
        && text[a + 1..b].trim_start().starts_with("PARTITION")
    {
        head = text[..a].trim_end();
        let body = &text[a + 1..b];
        let mut from = 0;
        for at in scan(body).1.into_iter().chain([body.len()]) {
            parts.push(body[from..at].trim());
            from = at + 1;
        }
    }
    let first = head.find("\nSUBPARTITION BY").unwrap_or(head.len());
    let interval = groups
        .iter()
        .find(|(a, b)| *b < first && head[..*a].trim_end().ends_with(" INTERVAL"));
    let (head, interval) = match interval {
        Some(&(a, b)) => {
            let before = head[..a].trim_end().trim_end_matches("INTERVAL").trim_end();
            (format!("{before}{}", &head[b + 1..]), head[a + 1..b].trim())
        }
        None => (head.to_string(), ""),
    };
    Clause {
        head,
        interval,
        parts,
        movement,
    }
}

fn same_parts(a: &[&str], b: &[&str]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| same_text(x, y))
}

/// 把 old 改成 new 的 ALTER TABLE 子句：在末尾加范围分区、加列表分区、改间隔、允许或禁止行移动。
/// 其他修改要重建表，返回 None。
pub fn alter(old: &str, new: &str) -> Option<Vec<String>> {
    if same_text(old, new) {
        return Some(Vec::new());
    }
    if old.trim().is_empty() || new.trim().is_empty() {
        return None;
    }
    let (a, b) = (parse(old), parse(new));
    if !same_text(&a.head, &b.head) {
        return None;
    }
    let mut out = Vec::new();
    let range = a.head.starts_with("RANGE");
    if !same_parts(&a.parts, &b.parts) {
        let ends = |p: &str| {
            let p = p.to_ascii_uppercase();
            p.contains("(MAXVALUE") || p.contains("(DEFAULT")
        };
        let first_line = a.head.lines().next().unwrap_or_default();
        let added: Vec<&str> = if range {
            let n = a.parts.len();
            // 间隔分区表不能加分区；最后一个分区没有上限时加不进去。
            let ok = a.interval.is_empty()
                && b.parts.len() > n
                && same_parts(&a.parts, &b.parts[..n])
                && a.parts.last().is_some_and(|p| !ends(p));
            if !ok {
                return None;
            }
            b.parts[n..].to_vec()
        } else if a.head.starts_with("LIST") && !first_line.contains(" AUTOMATIC") {
            let has = |list: &[&str], p: &str| list.iter().any(|x| same_text(x, p));
            if !a.parts.iter().all(|p| has(&b.parts, p) && !ends(p)) {
                return None;
            }
            b.parts
                .iter()
                .filter(|p| !has(&a.parts, p))
                .copied()
                .collect()
        } else {
            return None;
        };
        out.extend(added.iter().map(|p| format!("ADD {p}")));
    }
    if !same_text(a.interval, b.interval) {
        if b.parts
            .last()
            .is_some_and(|p| p.to_ascii_uppercase().contains("MAXVALUE"))
        {
            return None;
        }
        out.push(format!("SET INTERVAL ({})", b.interval));
    }
    if a.movement != b.movement {
        out.push(if b.movement {
            MOVEMENT.to_string()
        } else {
            "DISABLE ROW MOVEMENT".to_string()
        });
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RANGE: &str = "RANGE (\"D\")\n(\n  PARTITION \"P1\" VALUES LESS THAN (TO_DATE(' 2024-01-01', 'SYYYY-MM-DD')),\n  PARTITION \"P2\" VALUES LESS THAN (20)\n)";

    #[test]
    fn alters() {
        let more = RANGE.replace(
            "(20)\n)",
            "(20),\n  PARTITION \"P3\" VALUES LESS THAN (MAXVALUE)\n)",
        );
        assert_eq!(alter(RANGE, RANGE), Some(vec![]));
        assert_eq!(
            alter(RANGE, &more).unwrap(),
            ["ADD PARTITION \"P3\" VALUES LESS THAN (MAXVALUE)"]
        );
        // 少了分区、加在 MAXVALUE 后面、换了分区键都要重建。
        assert_eq!(alter(&more, RANGE), None);
        assert_eq!(
            alter(
                &more,
                &more.replace(
                    "(MAXVALUE)\n",
                    "(MAXVALUE),\n PARTITION \"P4\" VALUES LESS THAN (9)\n"
                )
            ),
            None
        );
        assert_eq!(alter(RANGE, &RANGE.replace("\"D\"", "\"E\"")), None);
        assert_eq!(alter(RANGE, ""), None);
        assert_eq!(alter("", RANGE), None);

        let interval = RANGE.replace("(\"D\")", "(\"D\") INTERVAL (NUMTOYMINTERVAL(1,'MONTH'))");
        assert_eq!(
            alter(RANGE, &with_movement(interval.clone())).unwrap(),
            [
                "SET INTERVAL (NUMTOYMINTERVAL(1,'MONTH'))",
                "ENABLE ROW MOVEMENT"
            ]
        );
        assert_eq!(alter(&interval, RANGE).unwrap(), ["SET INTERVAL ()"]);

        let list = "LIST (\"K\")\n(\n  PARTITION \"A\" VALUES ('a,(', 'b')\n)";
        let list2 = "LIST (\"K\")\n(\n  PARTITION \"N\" VALUES (NULL),\n  PARTITION \"A\" VALUES ('a,(', 'b')\n)";
        assert_eq!(
            alter(list, list2).unwrap(),
            ["ADD PARTITION \"N\" VALUES (NULL)"]
        );
        assert_eq!(alter(list2, list), None);
        assert_eq!(
            alter("HASH (\"K\")\nPARTITIONS 2", "HASH (\"K\")\nPARTITIONS 4"),
            None
        );
    }

    #[test]
    fn references() {
        assert_eq!(reference("REFERENCE (\"FK_1\")"), Some("FK_1"));
        assert_eq!(reference(RANGE), None);
    }
}
