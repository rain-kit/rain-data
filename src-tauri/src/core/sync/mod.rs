//! 数据传输和同步的公共部分：统一的结构模型、跨数据库类型映射、表结构转换、结构比较和数据比较。

pub mod convert;
pub mod data_diff;
pub mod diff;
pub mod diff_file;
pub mod model;
pub mod schema;
pub mod type_map;
