//! SQL Server 的改表语句，以及改名、注释、默认值这些要用系统过程或动态语句的操作。
//!
//! 注释是名为 MS_Description 的扩展属性；默认值是有名称的约束，要先查出名称才能删除。

use super::*;
use crate::core::sql::dml::text_literal;

const K: DbKind = DbKind::Mssql;

fn lit(s: &str) -> String {
    text_literal(K, s, false)
}

/// `sp_rename`：from 是带引号的完整名称，to 不加引号。what 是 OBJECT、COLUMN、INDEX、USERDATATYPE。
pub fn rename(from: &str, to: &str, what: &str) -> String {
    format!("EXEC sp_rename {}, {}, N'{what}'", lit(from), lit(to))
}

/// 数据库自动生成的约束名：`PK__t__3BD0198E12345678`。每个库里都不一样，新建时不写。
pub(crate) fn generated_name(name: &str) -> bool {
    let name = name.trim();
    ["PK__", "UQ__", "CK__", "FK__", "DF__"]
        .iter()
        .any(|p| name.starts_with(p))
        && name.rsplit_once("__").is_some_and(|(_, h)| {
            matches!(h.len(), 8 | 16) && h.bytes().all(|b| b.is_ascii_hexdigit())
        })
}

/// 设置表、视图（column 为空）或列的注释，comment 为空时去掉。what 是 TABLE 或 VIEW。
/// fresh 表示对象刚建好，还没有注释。
pub fn comment(
    schema: &str,
    what: &str,
    table: &str,
    column: Option<&str>,
    comment: &str,
    fresh: bool,
) -> String {
    // 只用于显示的定义不带模式名，扩展属性的模式不能空着。
    let schema = if schema.is_empty() { "dbo" } else { schema };
    let object = lit(&K.qualified("", schema, table));
    let mut target = format!("N'SCHEMA', {}, N'{what}', {}", lit(schema), lit(table));
    let minor = match column {
        Some(c) => {
            target.push_str(&format!(", N'COLUMN', {}", lit(c)));
            format!(
                "COLUMNPROPERTY(OBJECT_ID({object}), {}, 'ColumnId')",
                lit(c)
            )
        }
        None => "0".into(),
    };
    let mut out = Vec::new();
    if !fresh {
        out.push(format!(
            "IF EXISTS (SELECT 1 FROM sys.extended_properties WHERE class = 1 AND major_id = OBJECT_ID({object}) \
             AND minor_id = {minor} AND name = N'MS_Description')\n  \
             EXEC sys.sp_dropextendedproperty N'MS_Description', {target};"
        ));
    }
    if !comment.is_empty() {
        out.push(format!(
            "EXEC sys.sp_addextendedproperty N'MS_Description', {}, {target};",
            lit(comment)
        ));
    }
    out.join("\n")
}

/// 删除列的默认值约束，没有时什么都不做。
fn drop_default(table: &str, column: &str) -> String {
    format!(
        "DECLARE @sql nvarchar(max) = (SELECT {} + QUOTENAME(d.name) FROM sys.default_constraints d \
         JOIN sys.columns c ON c.object_id = d.parent_object_id AND c.column_id = d.parent_column_id \
         WHERE d.parent_object_id = OBJECT_ID({}) AND c.name = {});\n\
         IF @sql IS NOT NULL EXEC sys.sp_executesql @sql;",
        lit(&format!("ALTER TABLE {table} DROP CONSTRAINT ")),
        lit(table),
        lit(column)
    )
}

/// 列的定义。计算列只有表达式，类型由数据库推断。
pub(super) fn column(g: &Gen, c: &ColumnDef) -> String {
    let name = g.q(c.name.trim());
    if !c.generated.trim().is_empty() {
        let mut s = format!("{name} AS ({})", c.generated.trim());
        if c.stored {
            s.push_str(" PERSISTED");
            if c.not_null {
                s.push_str(" NOT NULL");
            }
        }
        return s;
    }
    let mut s = format!("{name} {}", typed(c));
    if c.auto_increment {
        s.push_str(&format!(
            " IDENTITY({})",
            match c.identity.trim() {
                "" => "1, 1",
                v => v,
            }
        ));
    }
    s.push_str(if c.not_null { " NOT NULL" } else { " NULL" });
    if !c.auto_increment && !c.default.trim().is_empty() {
        s.push_str(&format!(" DEFAULT {}", c.default.trim()));
    }
    s
}

fn typed(c: &ColumnDef) -> String {
    let mut s = c.data_type.trim().to_string();
    if !c.collation.trim().is_empty() {
        s.push_str(&format!(" COLLATE {}", c.collation.trim()));
    }
    s
}

/// 列存储、XML、空间索引按读取时的定义建，其他索引由列和选项拼出。
pub(super) fn verbatim(idx: &IndexDef) -> bool {
    !idx.sql.trim().is_empty() && !matches!(idx.kind.as_str(), "" | "CLUSTERED")
}

/// 改表时做不到的修改。
pub(super) fn check(old: &TableDef, new: &TableDef) -> R<()> {
    let changed = new.columns.iter().find(|c| {
        existing(old, c).is_some_and(|o| {
            o.auto_increment != c.auto_increment
                || (c.auto_increment && !same_seed(&o.identity, &c.identity))
        })
    });
    match changed {
        Some(c) => Err(msg!(
            "err.design.mssqlIdentity",
            "列 {name} 已经建好，不能添加、去掉或修改标识，要新建一列代替",
            name = &c.name
        )),
        None => Ok(()),
    }
}

/// 起始值和增量是否相同，空和 `1, 1` 是一回事。
fn same_seed(a: &str, b: &str) -> bool {
    let norm = |s: &str| {
        let s: String = s.split_whitespace().collect();
        if s.is_empty() { "1,1".into() } else { s }
    };
    norm(a) == norm(b)
}

pub(super) fn alter(g: &Gen, old: &TableDef, new: &TableDef) -> Vec<String> {
    let old = &renamed(old, new);
    let mut out = Vec::new();
    if new.name != old.name {
        out.push(rename(&g.scope.name(&old.name), &new.name, "OBJECT"));
    }
    let table = g.scope.name(&new.name);
    let alter = |clause: String| format!("ALTER TABLE {table} {clause}");
    let drop_constraint = |name: &str| alter(format!("DROP CONSTRAINT {}", g.q(name)));

    // 约束和索引先删掉，才能改它们用到的列。
    for f in old
        .foreign_keys
        .iter()
        .filter(|f| !new.foreign_keys.contains(f))
    {
        out.push(drop_constraint(&f.name));
    }
    for ck in old.checks.iter().filter(|c| !new.checks.contains(c)) {
        out.push(drop_constraint(&ck.name));
    }
    for idx in old
        .indexes
        .iter()
        .filter(|i| !new.indexes.iter().any(|n| g.same_index(n, i)))
    {
        out.push(if idx.constraint {
            drop_constraint(&idx.name)
        } else {
            format!("DROP INDEX {} ON {table}", g.q(&idx.name))
        });
    }
    let pk_changed = old.primary_key != new.primary_key
        || old.primary_key_name != new.primary_key_name
        || !same_text(&old.primary_key_partition, &new.primary_key_partition);
    if pk_changed && !old.primary_key.is_empty() {
        out.push(drop_constraint(&old.primary_key_name));
    }
    for c in dropped_columns(old, new) {
        if !c.default.trim().is_empty() {
            out.push(drop_default(&table, &c.name));
        }
        out.push(alter(format!("DROP COLUMN {}", g.q(&c.name))));
    }

    let mut added: Vec<&ColumnDef> = Vec::new();
    for c in &new.columns {
        let Some(o) = existing(old, c) else {
            added.push(c);
            continue;
        };
        if o.name != c.name {
            out.push(rename(
                &format!("{table}.{}", g.q(&o.name)),
                &c.name,
                "COLUMN",
            ));
        }
        let computed = |c: &ColumnDef| !c.generated.trim().is_empty();
        // 计算列不能修改，删掉重建；普通列和计算列之间也一样。
        if o.generated != c.generated
            || (computed(c) && (o.stored != c.stored || o.not_null != c.not_null))
        {
            if !o.default.trim().is_empty() {
                out.push(drop_default(&table, &c.name));
            }
            out.push(alter(format!("DROP COLUMN {}", g.q(&c.name))));
            added.push(c);
            continue;
        }
        let retyped = o.data_type != c.data_type || o.collation != c.collation;
        let had = !o.default.trim().is_empty();
        // 有默认值约束的列不能改类型，删掉后再加上。
        let redefault = o.default != c.default || (retyped && had);
        if redefault && had {
            out.push(drop_default(&table, &c.name));
        }
        if !computed(c) && (retyped || o.not_null != c.not_null) {
            out.push(alter(format!(
                "ALTER COLUMN {} {} {}",
                g.q(&c.name),
                typed(c),
                if c.not_null { "NOT NULL" } else { "NULL" }
            )));
        }
        if redefault && !c.default.trim().is_empty() {
            out.push(alter(format!(
                "ADD DEFAULT {} FOR {}",
                c.default.trim(),
                g.q(&c.name)
            )));
        }
        if o.comment != c.comment {
            out.push(comment(
                g.scope.schema,
                "TABLE",
                &new.name,
                Some(&c.name),
                &c.comment,
                false,
            ));
        }
    }
    for c in &added {
        out.push(alter(format!("ADD {}", g.column(c, false))));
        if !c.comment.is_empty() {
            out.push(comment(
                g.scope.schema,
                "TABLE",
                &new.name,
                Some(&c.name),
                &c.comment,
                true,
            ));
        }
    }
    if pk_changed && !new.primary_key.is_empty() {
        out.push(alter(format!("ADD {}", g.primary_key(new))));
    }
    for idx in new
        .indexes
        .iter()
        .filter(|n| !old.indexes.iter().any(|i| g.same_index(n, i)))
    {
        if idx.constraint {
            out.push(alter(format!("ADD {}", g.unique_constraint(idx))));
        } else {
            out.push(g.new_index(&new.name, idx));
        }
    }
    for ck in new.checks.iter().filter(|c| !old.checks.contains(c)) {
        out.push(alter(format!("ADD {}", g.check(ck))));
    }
    for f in new
        .foreign_keys
        .iter()
        .filter(|f| !old.foreign_keys.contains(f))
    {
        out.push(alter(format!("ADD {}", g.foreign_key(f))));
    }
    if old.comment != new.comment {
        out.push(comment(
            g.scope.schema,
            "TABLE",
            &new.name,
            None,
            &new.comment,
            false,
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: Scope = Scope {
        kind: K,
        database: "shop",
        schema: "dbo",
    };

    fn col(name: &str, ty: &str) -> ColumnDef {
        ColumnDef {
            name: name.into(),
            orig: name.into(),
            data_type: ty.into(),
            ..Default::default()
        }
    }

    fn table() -> TableDef {
        TableDef {
            name: "t".into(),
            columns: vec![
                ColumnDef {
                    auto_increment: true,
                    not_null: true,
                    ..col("id", "int")
                },
                ColumnDef {
                    default: "(N'x')".into(),
                    ..col("name", "nvarchar(20)")
                },
            ],
            primary_key: vec!["id".into()],
            primary_key_name: "PK__t__3BD0198E12345678".into(),
            ..Default::default()
        }
    }

    #[test]
    fn create() {
        let mut t = table();
        t.comment = "表's".into();
        t.columns.push(ColumnDef {
            generated: "[id]*(2)".into(),
            stored: true,
            ..col("dbl", "int")
        });
        t.indexes.push(IndexDef {
            name: "ix".into(),
            columns: vec![IndexPart {
                column: "name".into(),
                desc: true,
                ..Default::default()
            }],
            sql: "CREATE INDEX [old] ON [x].[y] ([name] DESC) INCLUDE ([id]) WHERE ([id]>(1))"
                .into(),
            ..Default::default()
        });
        assert_eq!(
            create_table(S, &t).unwrap(),
            [
                "CREATE TABLE [dbo].[t] (\n  [id] int IDENTITY(1, 1) NOT NULL,\n  \
                 [name] nvarchar(20) NULL DEFAULT (N'x'),\n  [dbl] AS ([id]*(2)) PERSISTED,\n  PRIMARY KEY ([id])\n)",
                "CREATE INDEX [ix] ON [dbo].[t] ([name] DESC) INCLUDE ([id]) WHERE ([id]>(1))",
                "EXEC sys.sp_addextendedproperty N'MS_Description', N'表''s', N'SCHEMA', N'dbo', N'TABLE', N't';",
            ]
        );
    }

    #[test]
    fn alter_columns() {
        let old = table();
        let mut new = old.clone();
        new.name = "u".into();
        new.columns[1].name = "title".into();
        new.columns[1].data_type = "nvarchar(max)".into();
        let out = alter_table(S, &old, &new, &[]).unwrap();
        assert_eq!(out[0], "EXEC sp_rename N'[dbo].[t]', N'u', N'OBJECT'");
        assert_eq!(
            out[1],
            "EXEC sp_rename N'[dbo].[u].[name]', N'title', N'COLUMN'"
        );
        assert!(out[2].contains("sys.default_constraints") && out[2].contains("N'title'"));
        assert_eq!(
            out[3..],
            [
                "ALTER TABLE [dbo].[u] ALTER COLUMN [title] nvarchar(max) NULL",
                "ALTER TABLE [dbo].[u] ADD DEFAULT (N'x') FOR [title]",
            ]
        );
        let mut new = old.clone();
        new.columns[0].auto_increment = false;
        assert_eq!(
            alter_table(S, &old, &new, &[]).unwrap_err().i18n,
            "err.design.mssqlIdentity"
        );
        let mut new = old.clone();
        new.columns[0].identity = "1,1".into();
        assert!(alter_table(S, &old, &new, &[]).unwrap().is_empty());
    }

    #[test]
    fn names() {
        assert!(generated_name("PK__orders__3213E83F1A14E395"));
        assert!(generated_name("DF__t__a__24927208"));
        assert!(!generated_name("PK_orders"));
        assert!(!generated_name("PK__orders__main"));
    }
}
