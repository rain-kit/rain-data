//! 驱动的列和值转成界面用的列和文本。

use chrono::{Days, NaiveDate};
use mssql_tds::datatypes::column_values::{ColumnValues, SqlTime};
use mssql_tds::datatypes::sqldatatypes::TdsDataType as T;
use mssql_tds::query::metadata::ColumnMetadata;

use crate::core::db::{Cell, Column};

pub(super) fn column(m: &ColumnMetadata) -> Column {
    let len = m.type_info.length as u64;
    let sized = |name: &str, unit: u64| {
        if m.is_plp() {
            format!("{name}(max)")
        } else {
            format!("{name}({})", len / unit)
        }
    };
    let scaled = |name: &str| match m.get_scale() {
        Some(s) => format!("{name}({s})"),
        None => name.to_string(),
    };
    let decimal = |name: &str| {
        format!(
            "{name}({},{})",
            m.get_precision().unwrap_or(18),
            m.get_scale().unwrap_or(0)
        )
    };
    let by_len = |names: [(u64, &str); 4]| {
        names
            .iter()
            .find(|(n, _)| *n == len)
            .map_or(names[0].1, |(_, s)| s)
            .to_string()
    };
    let type_name = match m.data_type {
        T::IntN => by_len([(4, "int"), (1, "tinyint"), (2, "smallint"), (8, "bigint")]),
        T::Int1 => "tinyint".into(),
        T::Int2 => "smallint".into(),
        T::Int4 => "int".into(),
        T::Int8 => "bigint".into(),
        T::Bit | T::BitN => "bit".into(),
        T::Decimal | T::DecimalN => decimal("decimal"),
        T::Numeric | T::NumericN => decimal("numeric"),
        T::Flt4 => "real".into(),
        T::Flt8 => "float".into(),
        T::FltN => by_len([(8, "float"), (4, "real"), (8, "float"), (8, "float")]),
        T::Money => "money".into(),
        T::Money4 => "smallmoney".into(),
        T::MoneyN => by_len([(8, "money"), (4, "smallmoney"), (8, "money"), (8, "money")]),
        T::DateN => "date".into(),
        T::TimeN => scaled("time"),
        T::DateTime2N => scaled("datetime2"),
        T::DateTimeOffsetN => scaled("datetimeoffset"),
        T::DateTime => "datetime".into(),
        T::DateTim4 => "smalldatetime".into(),
        T::DateTimeN => by_len([
            (8, "datetime"),
            (4, "smalldatetime"),
            (8, "datetime"),
            (8, "datetime"),
        ]),
        T::Guid => "uniqueidentifier".into(),
        T::NVarChar => sized("nvarchar", 2),
        T::NChar => sized("nchar", 2),
        T::BigVarChar | T::VarChar => sized("varchar", 1),
        T::BigChar | T::Char => sized("char", 1),
        T::BigVarBinary | T::VarBinary => sized("varbinary", 1),
        T::BigBinary | T::Binary => sized("binary", 1),
        T::Text => "text".into(),
        T::NText => "ntext".into(),
        T::Image => "image".into(),
        T::Xml => "xml".into(),
        T::Json => "json".into(),
        T::Vector => "vector".into(),
        T::SsVariant => "sql_variant".into(),
        T::Udt => m
            .type_info
            .udt_info()
            .map(|u| u.type_name().to_string())
            .unwrap_or_else(|| "udt".into()),
        _ => String::new(),
    };
    Column {
        name: m.column_name.clone(),
        numeric: matches!(
            m.data_type,
            T::IntN
                | T::Int1
                | T::Int2
                | T::Int4
                | T::Int8
                | T::Decimal
                | T::DecimalN
                | T::Numeric
                | T::NumericN
                | T::Flt4
                | T::Flt8
                | T::FltN
                | T::Money
                | T::Money4
                | T::MoneyN
        ),
        type_name,
        source: None,
    }
}

/// 从 0001-01-01 起第几天。
fn date(days: i64) -> String {
    let base = NaiveDate::from_ymd_opt(1, 1, 1).unwrap_or_default();
    u64::try_from(days)
        .ok()
        .and_then(|d| base.checked_add_days(Days::new(d)))
        .map(|d| d.format("%Y-%m-%d").to_string())
        .unwrap_or_default()
}

/// 1900-01-01 是从 0001-01-01 起的第几天。
const DAYS_1900: i64 = 693_595;

/// 一天里有多少个 100 纳秒。
const DAY: i64 = 864_000_000_000;

/// ticks 是从零点起的 100 纳秒数，scale 是小数秒的位数。
fn time(ticks: u64, scale: u8) -> String {
    let secs = ticks / 10_000_000;
    let mut s = format!("{:02}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60);
    let scale = usize::from(scale.min(7));
    if scale > 0 {
        let frac = format!("{:07}", ticks % 10_000_000);
        s.push('.');
        s.push_str(&frac[..scale]);
    }
    s
}

/// 驱动里叫纳秒，单位其实是 100 纳秒。
fn sql_time(t: &SqlTime) -> String {
    time(t.time_nanoseconds, t.scale)
}

/// 万分之一为单位的金额。
fn money(v: i64) -> String {
    let n = v.unsigned_abs();
    let sign = if v < 0 { "-" } else { "" };
    format!("{sign}{}.{:04}", n / 10_000, n % 10_000)
}

/// 很大或很小的浮点数用科学计数法，其他写成最短的小数。
fn float(v: f64, short: String, exp: String) -> String {
    let a = v.abs();
    if a != 0.0 && !(1e-5..1e15).contains(&a) {
        exp
    } else {
        short
    }
}

fn utf16(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect();
    let s = String::from_utf16_lossy(&units);
    match s.strip_prefix('\u{feff}') {
        Some(rest) => rest.to_string(),
        None => s,
    }
}

pub(super) fn cell(v: ColumnValues, m: Option<&ColumnMetadata>, limit: usize) -> Cell {
    use ColumnValues as V;
    Cell::Text(match v {
        V::Null => return Cell::Null,
        V::Bytes(b) => return udt_or_bin(&b, m, limit),
        V::TinyInt(n) => n.to_string(),
        V::SmallInt(n) => n.to_string(),
        V::Int(n) => n.to_string(),
        V::BigInt(n) => n.to_string(),
        V::Real(n) => float(n.into(), n.to_string(), format!("{n:e}")),
        V::Float(n) => float(n, n.to_string(), format!("{n:e}")),
        V::Decimal(d) | V::Numeric(d) => d.to_string(),
        V::Bit(b) => if b { "1" } else { "0" }.into(),
        V::String(s) => s.to_utf8_string(),
        V::Xml(x) => utf16(&x.bytes),
        V::Json(j) => j.as_string(),
        // 写成小写，和其他数据库一致，数据同步时才能直接比较。
        V::Uuid(u) => u.to_string(),
        V::Money(m) => money((i64::from(m.lsb_part) & 0xffff_ffff) | (i64::from(m.msb_part) << 32)),
        V::SmallMoney(m) => money(m.int_val.into()),
        V::Date(d) => date(d.get_days().into()),
        V::Time(t) => sql_time(&t),
        V::DateTime2(d) => format!("{} {}", date(d.days.into()), sql_time(&d.time)),
        V::DateTimeOffset(d) => {
            // 传来的是 UTC 时间，加上偏移才是写入时的时间。
            let offset = i64::from(d.offset);
            let ticks = d.datetime2.time.time_nanoseconds as i64 + offset * 600_000_000;
            let days = i64::from(d.datetime2.days) + ticks.div_euclid(DAY);
            let sign = if offset < 0 { '-' } else { '+' };
            format!(
                "{} {} {sign}{:02}:{:02}",
                date(days),
                time(ticks.rem_euclid(DAY) as u64, d.datetime2.time.scale),
                offset.abs() / 60,
                offset.abs() % 60
            )
        }
        V::DateTime(d) => {
            // 单位是三百分之一秒，显示时四舍五入到毫秒。
            let ms = (u64::from(d.time) * 10 + 1) / 3;
            format!(
                "{} {}",
                date(DAYS_1900 + i64::from(d.days)),
                time(ms * 10_000, 3)
            )
        }
        V::SmallDateTime(d) => format!(
            "{} {}",
            date(DAYS_1900 + i64::from(d.days)),
            time(u64::from(d.time) * 600_000_000, 0)
        ),
        V::Vector(v) => {
            let items: Vec<String> = v
                .as_f32()
                .unwrap_or_default()
                .iter()
                .map(f32::to_string)
                .collect();
            format!("[{}]", items.join(","))
        }
    })
}

fn udt_or_bin(bytes: &[u8], m: Option<&ColumnMetadata>, limit: usize) -> Cell {
    let name = m
        .and_then(|m| m.type_info.udt_info())
        .map(|u| u.type_name())
        .unwrap_or("");
    let text = match name {
        "hierarchyid" => super::udt::hierarchyid(bytes),
        "geography" => super::udt::spatial(bytes, true),
        "geometry" => super::udt::spatial(bytes, false),
        _ => None,
    };
    match text {
        Some(s) => Cell::Text(s),
        None => Cell::bin_upto(bytes, limit),
    }
}

#[cfg(test)]
mod tests {
    use mssql_tds::datatypes::column_values::{
        SqlDateTime, SqlDateTime2, SqlDateTimeOffset, SqlMoney, SqlSmallDateTime,
    };

    use super::*;

    fn text(v: ColumnValues) -> String {
        match cell(v, None, 64) {
            Cell::Text(s) => s,
            c => panic!("{c:?}"),
        }
    }

    #[test]
    fn dates() {
        assert_eq!(date(0), "0001-01-01");
        assert_eq!(date(3_652_058), "9999-12-31");
        assert_eq!(date(DAYS_1900), "1900-01-01");
        // 23:59:59.997 是一天里最后一个值。
        let dt = |days, time| text(ColumnValues::DateTime(SqlDateTime { days, time }));
        assert_eq!(dt(0, 25_919_999), "1900-01-01 23:59:59.997");
        assert_eq!(dt(-53_690, 1), "1753-01-01 00:00:00.003");
        assert_eq!(dt(1, 2), "1900-01-02 00:00:00.007");
        assert_eq!(
            text(ColumnValues::SmallDateTime(SqlSmallDateTime {
                days: 1,
                time: 61
            })),
            "1900-01-02 01:01:00"
        );
        // 2024-01-01 02:00 +08:00 传来的是 2023-12-31 18:00。
        let offset = |offset, hour: u64| {
            text(ColumnValues::DateTimeOffset(SqlDateTimeOffset {
                datetime2: SqlDateTime2 {
                    days: 738_884,
                    time: SqlTime {
                        time_nanoseconds: hour * 36_000_000_000 + 1,
                        scale: 7,
                    },
                },
                offset,
            }))
        };
        assert_eq!(offset(480, 18), "2024-01-01 02:00:00.0000001 +08:00");
        assert_eq!(offset(-210, 18), "2023-12-31 14:30:00.0000001 -03:30");
    }

    #[test]
    fn numbers() {
        assert_eq!(money(-5), "-0.0005");
        assert_eq!(
            text(ColumnValues::Money(SqlMoney {
                lsb_part: -1,
                msb_part: i32::MAX
            })),
            "922337203685477.5807"
        );
        assert_eq!(text(ColumnValues::Float(1e300)), "1e300");
        assert_eq!(text(ColumnValues::Float(0.1)), "0.1");
        assert_eq!(text(ColumnValues::Real(0.1)), "0.1");
    }
}
