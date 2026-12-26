pub mod classify;
pub mod ddl;
pub mod design;
pub mod dml;
pub(crate) mod lexer;
pub mod lint;
pub mod routine;
pub mod source;
pub mod split;
pub mod user;
pub mod view;

/// 把字节偏移换成 UTF-16 偏移（前端编辑器用 UTF-16 计数）。
pub fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// 语句内第 chars 个字符（按 Unicode 字符计）对应的 UTF-16 偏移。
pub fn char_to_utf16(s: &str, chars: usize) -> usize {
    s.chars().take(chars).map(char::len_utf16).sum()
}
