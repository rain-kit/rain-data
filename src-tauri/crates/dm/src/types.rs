//! 服务器的类型码（规格 §11.1）和语句类型（规格 §2）。

pub const CHAR: i32 = 0;
pub const VARCHAR2: i32 = 1;
pub const VARCHAR: i32 = 2;
pub const BIT: i32 = 3;
pub const TINYINT: i32 = 5;
pub const SMALLINT: i32 = 6;
pub const INT: i32 = 7;
pub const BIGINT: i32 = 8;
pub const DECIMAL: i32 = 9;
pub const REAL: i32 = 10;
pub const DOUBLE: i32 = 11;
pub const BLOB: i32 = 12;
pub const BOOLEAN: i32 = 13;
pub const DATE: i32 = 14;
pub const TIME: i32 = 15;
pub const DATETIME: i32 = 16;
pub const BINARY: i32 = 17;
pub const VARBINARY: i32 = 18;
pub const CLOB: i32 = 19;
pub const INTERVAL_YM: i32 = 20;
pub const INTERVAL_DT: i32 = 21;
pub const TIME_TZ: i32 = 22;
pub const DATETIME_TZ: i32 = 23;
pub const DATETIME2: i32 = 26;
pub const DATETIME2_TZ: i32 = 27;
/// `SELECT NULL` 的列。
pub const NULL: i32 = 28;

pub const SQL_EXPLAIN: i16 = 149;
pub const SQL_SET_SCHEMA: i16 = 153;
pub const SQL_INSERT: i16 = 157;
pub const SQL_DELETE: i16 = 158;
pub const SQL_UPDATE: i16 = 159;
pub const SQL_SELECT: i16 = 160;
/// 语句块、过程调用和多条语句，可能有任意个结果集。
pub const SQL_BLOCK: i16 = 162;
pub const SQL_MERGE: i16 = 164;
pub const SQL_SET_TIME_ZONE: i16 = 165;
