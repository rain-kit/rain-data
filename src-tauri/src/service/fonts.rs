//! 列出本机安装的字体，供设置页选择编辑器和结果表格的字体。

use std::collections::BTreeMap;

use fontdb::{Database, Language};
use serde::Serialize;

const ZH_CN: [Language; 2] = [
    Language::Chinese_PeoplesRepublicOfChina,
    Language::Chinese_Singapore,
];
const ZH_TW: [Language; 3] = [
    Language::Chinese_Taiwan,
    Language::Chinese_HongKongSAR,
    Language::Chinese_MacaoSAR,
];

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FontFamily {
    /// 字体自带的英文族名，没有时是第一个族名；保存到设置里给 CSS font-family 用。
    pub name: String,
    /// 简体中文族名，和 name 相同时为空。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub zh_cn: Option<String>,
    /// 繁体中文族名，和 name 相同时为空。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub zh_tw: Option<String>,
    /// 这一族里有等宽的字形。
    pub monospace: bool,
}

/// 扫描系统字体目录，按族名去重并排序。字体多时要几百毫秒，放在阻塞线程里调用。
pub fn installed() -> Vec<FontFamily> {
    let mut db = Database::new();
    db.load_system_fonts();
    collect(db.faces().map(|f| (f.families.as_slice(), f.monospaced)))
}

fn collect<'a>(faces: impl Iterator<Item = (&'a [(String, Language)], bool)>) -> Vec<FontFamily> {
    let mut map: BTreeMap<String, FontFamily> = BTreeMap::new();
    for (families, monospace) in faces {
        let Some((first, _)) = families.first() else {
            continue;
        };
        let name = first.trim();
        // macOS 以点开头的是系统私有字体，网页里不能按名字使用。
        if name.is_empty() || name.starts_with('.') {
            continue;
        }
        let local = |langs: &[Language]| {
            families
                .iter()
                .map(|(n, l)| (n.trim(), l))
                .find(|(n, l)| langs.contains(l) && !n.is_empty() && *n != name)
                .map(|(n, _)| n.to_string())
        };
        let entry = map
            .entry(name.to_lowercase())
            .or_insert_with(|| FontFamily {
                name: name.to_string(),
                zh_cn: None,
                zh_tw: None,
                monospace: false,
            });
        entry.monospace |= monospace;
        if entry.zh_cn.is_none() {
            entry.zh_cn = local(&ZH_CN);
        }
        if entry.zh_tw.is_none() {
            entry.zh_tw = local(&ZH_TW);
        }
    }
    map.into_values().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(list: &[(&str, Language)]) -> Vec<(String, Language)> {
        list.iter().map(|(n, l)| (n.to_string(), *l)).collect()
    }

    #[test]
    fn merges_faces_and_keeps_local_names() {
        let en = Language::English_UnitedStates;
        let yahei = names(&[
            ("Microsoft YaHei", en),
            ("微软雅黑", Language::Chinese_PeoplesRepublicOfChina),
        ]);
        let jhenghei = names(&[
            ("Microsoft JhengHei", en),
            ("微軟正黑體", Language::Chinese_HongKongSAR),
        ]);
        let consolas = names(&[("Consolas", en)]);
        let consolas_upper = names(&[("CONSOLAS", en)]);
        let private = names(&[(".SF NS Mono", en)]);
        let same = names(&[
            ("Sarasa Mono SC", en),
            ("Sarasa Mono SC", Language::Chinese_PeoplesRepublicOfChina),
        ]);
        let faces = [
            (yahei.as_slice(), false),
            (consolas.as_slice(), false),
            (consolas_upper.as_slice(), true),
            (jhenghei.as_slice(), false),
            (private.as_slice(), true),
            (same.as_slice(), true),
            (&[][..], true),
        ];
        let got = collect(faces.into_iter());
        let want = vec![
            FontFamily {
                name: "Consolas".into(),
                zh_cn: None,
                zh_tw: None,
                monospace: true,
            },
            FontFamily {
                name: "Microsoft JhengHei".into(),
                zh_cn: None,
                zh_tw: Some("微軟正黑體".into()),
                monospace: false,
            },
            FontFamily {
                name: "Microsoft YaHei".into(),
                zh_cn: Some("微软雅黑".into()),
                zh_tw: None,
                monospace: false,
            },
            FontFamily {
                name: "Sarasa Mono SC".into(),
                zh_cn: None,
                zh_tw: None,
                monospace: true,
            },
        ];
        assert_eq!(
            got, want,
            "按族名去重、不区分大小写排序，任一字形等宽就算等宽，跳过私有字体"
        );
    }
}
