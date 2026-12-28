//! ODPI-C 的薄封装：初始化客户端库、连接、执行和按文本取值。全部是同步调用，由上层放进阻塞线程。
//! 直接用底层绑定，是因为带时区的时间、JSON、VECTOR 要指定成文本读取：按原类型读时，
//! 客户端和服务器的时区文件版本不同会报 ORA-01805。

use std::ffi::CString;
use std::mem::MaybeUninit;
use std::os::raw::{c_char, c_int};
use std::ptr;
use std::sync::Mutex;

use odpic_sys::*;

use super::bind::{Bound, Datum};

/// 每次向服务器取的行数；有大字段时减少，避免一次占用太多内存。
const FETCH_ROWS: u32 = 500;
const FETCH_ROWS_LOB: u32 = 25;
/// 不当作大字段绑定的最大字节数。
const MAX_INLINE: usize = 4000;
/// 接收 ROWID 的变量的长度，索引组织表的 UROWID 可以很长。
const ROWID_TEXT: u32 = 5000;
/// 按文本读取带时区的时间时的最大长度，地区名最长 64 字节。
const TZ_TEXT: u32 = 128;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    /// ORA- 后面的数字，驱动自己的错误为 0。
    pub code: i32,
    pub message: String,
    /// 出错位置在语句里的字节偏移，只有解析语句出错时才有意义。
    pub offset: usize,
}

impl Error {
    fn from_info(e: &dpiErrorInfo) -> Self {
        let text = unsafe { text(e.message, e.messageLength) };
        // 新版客户端在后面附带帮助链接，只留错误本身。
        let message = text
            .lines()
            .filter(|l| !l.starts_with("Help: https://"))
            .collect::<Vec<_>>()
            .join("\n");
        Error {
            code: e.code,
            message,
            offset: e.offset as usize,
        }
    }

    /// 连接已经不可用。
    pub fn lost(&self) -> bool {
        matches!(
            self.code,
            22 | 28
                | 31
                | 45
                | 378
                | 602
                | 603
                | 609
                | 1012
                | 1033
                | 1034
                | 1041
                | 1043
                | 1089
                | 1090
                | 1092
                | 2396
                | 3113
                | 3114
                | 3122
                | 3135
                | 12153
                | 12537
                | 12547
                | 12570
                | 12583
                | 27146
                | 28511
                | 56600
        ) || self.message.starts_with("DPI-1010")
            || self.message.starts_with("DPI-1080")
    }
}

pub type Result<T> = std::result::Result<T, Error>;

unsafe fn text(p: *const c_char, len: u32) -> String {
    if p.is_null() || len == 0 {
        return String::new();
    }
    let bytes = unsafe { std::slice::from_raw_parts(p.cast::<u8>(), len as usize) };
    String::from_utf8_lossy(bytes).into_owned()
}

/// 第二项是加载时指定的目录。
struct Context(*mut dpiContext, String);
// ODPI-C 的上下文创建后只读，可以在多个线程里使用。
unsafe impl Send for Context {}

static CONTEXT: Mutex<Option<Context>> = Mutex::new(None);

/// 加载客户端库，已经加载过时直接返回。dir 为空时按系统的搜索路径查找。
/// 加载失败不影响之后换一个目录重试；成功后整个进程一直使用同一个库。
fn context(dir: &str) -> Result<*const dpiContext> {
    let mut guard = CONTEXT.lock().unwrap();
    if let Some(c) = guard.as_ref() {
        return Ok(c.0);
    }
    let name = dir;
    let dir = CString::new(dir).unwrap_or_default();
    let encoding = c"UTF-8";
    let mut params: dpiContextCreateParams = unsafe { std::mem::zeroed() };
    params.defaultEncoding = encoding.as_ptr();
    params.defaultDriverName = c"Rain Data".as_ptr();
    if !dir.is_empty() {
        params.oracleClientLibDir = dir.as_ptr();
    }
    let mut ctx = ptr::null_mut();
    let mut err = MaybeUninit::<dpiErrorInfo>::zeroed();
    let r = unsafe {
        dpiContext_createWithParams(
            DPI_MAJOR_VERSION,
            DPI_MINOR_VERSION,
            &mut params,
            &mut ctx,
            err.as_mut_ptr(),
        )
    };
    if r < 0 {
        return Err(Error::from_info(unsafe { err.assume_init_ref() }));
    }
    *guard = Some(Context(ctx, name.to_string()));
    Ok(ctx)
}

/// 已经加载的客户端库是从哪个目录加载的；空字符串表示由系统查找，还没加载时返回 None。
pub fn loaded_dir() -> Option<String> {
    CONTEXT.lock().unwrap().as_ref().map(|c| c.1.clone())
}

/// 加载客户端库并返回它的版本，例如 23.26.1。
pub fn client_version(dir: &str) -> Result<String> {
    let ctx = context(dir)?;
    let mut v = MaybeUninit::<dpiVersionInfo>::zeroed();
    check(unsafe { dpiContext_getClientVersion(ctx, v.as_mut_ptr()) })?;
    let v = unsafe { v.assume_init() };
    Ok(format!("{}.{}.{}", v.versionNum, v.releaseNum, v.updateNum))
}

/// 当前线程上一次调用的错误。
fn last_error() -> Error {
    let guard = CONTEXT.lock().unwrap();
    let Some(ctx) = guard.as_ref() else {
        return Error {
            code: 0,
            message: "Oracle client is not initialized".into(),
            offset: 0,
        };
    };
    let mut e = MaybeUninit::<dpiErrorInfo>::zeroed();
    unsafe {
        dpiContext_getError(ctx.0, e.as_mut_ptr());
        Error::from_info(&e.assume_init())
    }
}

fn check(r: c_int) -> Result<()> {
    if r < 0 { Err(last_error()) } else { Ok(()) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Role {
    #[default]
    Default,
    Sysdba,
    Sysoper,
}

pub struct Params<'a> {
    pub lib_dir: &'a str,
    pub user: &'a str,
    pub password: &'a str,
    /// 连接描述符，见 [`super::descriptor`]。
    pub dsn: &'a str,
    pub role: Role,
}

/// 一条连接。中断（[`Conn::interrupt`]）可以在另一个线程里调用，其他操作由上层保证不会同时进行。
pub struct Conn(*mut dpiConn);
unsafe impl Send for Conn {}
unsafe impl Sync for Conn {}

impl Drop for Conn {
    fn drop(&mut self) {
        // 释放最后一个引用时 ODPI-C 会回滚没提交的事务并断开。
        unsafe { dpiConn_release(self.0) };
    }
}

impl Conn {
    pub fn connect(p: &Params) -> Result<Conn> {
        let ctx = context(p.lib_dir)?;
        let mut common = MaybeUninit::<dpiCommonCreateParams>::zeroed();
        check(unsafe { dpiContext_initCommonCreateParams(ctx, common.as_mut_ptr()) })?;
        let mut common = unsafe { common.assume_init() };
        common.createMode = DPI_MODE_CREATE_THREADED as dpiCreateMode;
        common.encoding = c"UTF-8".as_ptr();
        common.nencoding = c"UTF-8".as_ptr();
        // 用户执行的语句各不相同，缓存没有用处，还会让表结构变化后的语句报错。
        common.stmtCacheSize = 0;
        let mut create = MaybeUninit::<dpiConnCreateParams>::zeroed();
        check(unsafe { dpiContext_initConnCreateParams(ctx, create.as_mut_ptr()) })?;
        let mut create = unsafe { create.assume_init() };
        create.authMode = match p.role {
            Role::Default => DPI_MODE_AUTH_DEFAULT,
            Role::Sysdba => DPI_MODE_AUTH_SYSDBA,
            Role::Sysoper => DPI_MODE_AUTH_SYSOPER,
        } as dpiAuthMode;
        let mut conn = ptr::null_mut();
        check(unsafe {
            dpiConn_create(
                ctx,
                p.user.as_ptr().cast(),
                p.user.len() as u32,
                p.password.as_ptr().cast(),
                p.password.len() as u32,
                p.dsn.as_ptr().cast(),
                p.dsn.len() as u32,
                &common,
                &mut create,
                &mut conn,
            )
        })?;
        Ok(Conn(conn))
    }

    /// 让服务器中断正在执行的调用，执行它的线程收到 ORA-01013。
    pub fn interrupt(&self) -> Result<()> {
        check(unsafe { dpiConn_breakExecution(self.0) })
    }

    pub fn commit(&self) -> Result<()> {
        check(unsafe { dpiConn_commit(self.0) })
    }

    pub fn rollback(&self) -> Result<()> {
        check(unsafe { dpiConn_rollback(self.0) })
    }

    pub fn ping(&self) -> Result<()> {
        check(unsafe { dpiConn_ping(self.0) })
    }

    /// 有没有未结束的事务，由客户端库记录，不访问服务器。12.1 之前的客户端库不支持。
    pub fn in_transaction(&self) -> Result<bool> {
        let mut v = 0;
        check(unsafe { dpiConn_getTransactionInProgress(self.0, &mut v) })?;
        Ok(v != 0)
    }

    /// 服务器版本号和完整的版本说明。
    pub fn server_version(&self) -> Result<(String, String)> {
        let mut p = ptr::null();
        let mut len = 0;
        let mut v = MaybeUninit::<dpiVersionInfo>::zeroed();
        check(unsafe { dpiConn_getServerVersion(self.0, &mut p, &mut len, v.as_mut_ptr()) })?;
        let v = unsafe { v.assume_init() };
        let number = format!(
            "{}.{}.{}.{}.{}",
            v.versionNum, v.releaseNum, v.updateNum, v.portReleaseNum, v.portUpdateNum
        );
        Ok((number, unsafe { text(p, len) }))
    }

    pub fn prepare(&self, sql: &str) -> Result<Stmt<'_>> {
        let mut raw = ptr::null_mut();
        check(unsafe {
            dpiConn_prepareStmt(
                self.0,
                0,
                sql.as_ptr().cast(),
                sql.len() as u32,
                ptr::null(),
                0,
                &mut raw,
            )
        })?;
        Stmt::new(self, raw)
    }

    /// 用绑定变量执行增删改，返回影响的行数和新行的 ROWID（要求时）。
    /// 多行时出错前的行已经写入，由调用方撤销。
    pub fn execute_bound(&self, b: &Bound) -> Result<(u64, Option<String>)> {
        // 大字段按 LONG 绑定不用另外创建临时大字段，但有些写法不接受，再换成 LOB 重试。
        match self.try_bound(b, false) {
            Err(e) if matches!(e.code, 932 | 1461 | 1465 | 24816) => {}
            r => return r,
        }
        // 大字段不能直接写入 XML 列，按出错的位置换成转换后的值。
        let mut b = std::borrow::Cow::Borrowed(b);
        loop {
            let e = match self.try_bound(&b, true) {
                // 早期版本不写类型名，只写 expected - got CLOB。
                Err(e)
                    if e.code == 932
                        && (e.message.contains("XMLTYPE") || e.message.contains("expected -")) =>
                {
                    e
                }
                r => return r,
            };
            // 位置指在冒号或者后面的名称上。
            let at = match e.offset.checked_sub(1) {
                Some(i) if b.sql.as_bytes().get(i) == Some(&b':') => i,
                _ => e.offset,
            };
            let Some(rest) = b.sql.get(at..).filter(|s| s.starts_with(":rd")) else {
                return Err(e);
            };
            let len = 3 + rest[3..].bytes().take_while(u8::is_ascii_digit).count();
            let xml = format!(
                "(SELECT XMLTYPE(c) FROM (SELECT {} c FROM dual) WHERE c IS NOT NULL)",
                &rest[..len]
            );
            b.to_mut().sql.replace_range(at..at + len, &xml);
        }
    }

    fn try_bound(&self, b: &Bound, lob: bool) -> Result<(u64, Option<String>)> {
        let stmt = self.prepare(&b.sql)?;
        let rows = b.rows as u32;
        let mut vars = Vec::with_capacity(b.columns.len());
        for c in &b.columns {
            let max = c.max_len();
            let raw = c.is_raw();
            let (oracle, native) = match (max > MAX_INLINE || (raw && max > 2000), raw) {
                (false, false) => (DPI_ORACLE_TYPE_VARCHAR, DPI_NATIVE_TYPE_BYTES),
                (false, true) => (DPI_ORACLE_TYPE_RAW, DPI_NATIVE_TYPE_BYTES),
                (true, false) if lob => (DPI_ORACLE_TYPE_CLOB, DPI_NATIVE_TYPE_LOB),
                (true, true) if lob => (DPI_ORACLE_TYPE_BLOB, DPI_NATIVE_TYPE_LOB),
                (true, false) => (DPI_ORACLE_TYPE_LONG_VARCHAR, DPI_NATIVE_TYPE_BYTES),
                (true, true) => (DPI_ORACLE_TYPE_LONG_RAW, DPI_NATIVE_TYPE_BYTES),
            };
            let v = self.var(oracle, native, rows, max.max(1) as u32, None)?;
            for (i, d) in c.0.iter().enumerate() {
                let bytes: &[u8] = match d {
                    Datum::Null => {
                        unsafe { dpiData_setNull(v.data.add(i)) };
                        continue;
                    }
                    Datum::Text(t) => t.as_bytes(),
                    Datum::Raw(b) => b,
                };
                check(unsafe {
                    dpiVar_setFromBytes(v.raw, i as u32, bytes.as_ptr().cast(), bytes.len() as u32)
                })?;
            }
            vars.push(v);
            check(unsafe {
                dpiStmt_bindByPos(stmt.raw, vars.len() as u32, vars[vars.len() - 1].raw)
            })?;
        }
        if b.returning {
            let v = self.var(
                DPI_ORACLE_TYPE_VARCHAR,
                DPI_NATIVE_TYPE_BYTES,
                1,
                ROWID_TEXT,
                None,
            )?;
            vars.push(v);
            check(unsafe {
                dpiStmt_bindByPos(stmt.raw, vars.len() as u32, vars[vars.len() - 1].raw)
            })?;
        }
        if rows > 1 {
            check(unsafe {
                dpiStmt_executeMany(stmt.raw, DPI_MODE_EXEC_DEFAULT as dpiExecMode, rows)
            })?;
        } else {
            stmt.run(DPI_MODE_EXEC_DEFAULT)?;
        }
        let affected = stmt.row_count()?;
        let mut rowid = None;
        if b.returning
            && let Some(v) = vars.last()
        {
            let (mut n, mut data) = (0, ptr::null_mut());
            check(unsafe { dpiVar_getReturnedData(v.raw, 0, &mut n, &mut data) })?;
            if n > 0 && unsafe { dpiData_getIsNull(data) } == 0 {
                rowid = Some(unsafe {
                    let b = &*dpiData_getBytes(data);
                    text(b.ptr, b.length)
                });
            }
        }
        Ok((affected, rowid))
    }

    /// DBMS_OUTPUT 缓冲区里的全部行；没有启用或没有内容时为空。
    pub fn take_output(&self) -> Result<Vec<String>> {
        let mut out = Vec::new();
        let line = self.var(
            DPI_ORACLE_TYPE_VARCHAR,
            DPI_NATIVE_TYPE_BYTES,
            1,
            32767,
            None,
        )?;
        let status = self.var(DPI_ORACLE_TYPE_NUMBER, DPI_NATIVE_TYPE_INT64, 1, 0, None)?;
        let stmt = self.prepare("BEGIN DBMS_OUTPUT.GET_LINE(:1, :2); END;")?;
        check(unsafe { dpiStmt_bindByPos(stmt.raw, 1, line.raw) })?;
        check(unsafe { dpiStmt_bindByPos(stmt.raw, 2, status.raw) })?;
        loop {
            stmt.run(DPI_MODE_EXEC_DEFAULT)?;
            unsafe {
                if dpiData_getInt64(status.data) != 0 {
                    return Ok(out);
                }
                out.push(if dpiData_getIsNull(line.data) != 0 {
                    String::new()
                } else {
                    let b = &*dpiData_getBytes(line.data);
                    text(b.ptr, b.length)
                });
            }
        }
    }

    /// 用位置参数（:1、:2……，全部是文本）执行查询，返回每行的文本；读取数据字典用。
    pub fn query(&self, sql: &str, binds: &[&str]) -> Result<Vec<Vec<Option<String>>>> {
        let mut stmt = self.prepare(sql)?;
        let mut vars = Vec::with_capacity(binds.len());
        for (i, b) in binds.iter().enumerate() {
            let v = self.var(
                DPI_ORACLE_TYPE_VARCHAR,
                DPI_NATIVE_TYPE_BYTES,
                1,
                b.len().max(1) as u32,
                None,
            )?;
            check(unsafe { dpiVar_setFromBytes(v.raw, 0, b.as_ptr().cast(), b.len() as u32) })?;
            check(unsafe { dpiStmt_bindByPos(stmt.raw, i as u32 + 1, v.raw) })?;
            vars.push(v);
        }
        stmt.execute()?;
        let mut out = Vec::new();
        while stmt.fetch(|row| {
            out.push(
                row.iter()
                    .map(|v| match v {
                        Value::Null => None,
                        Value::Text(t) => Some(t.to_string()),
                        Value::Bytes(b) => Some(String::from_utf8_lossy(b).into_owned()),
                    })
                    .collect(),
            );
        })? {}
        Ok(out)
    }

    fn var(
        &self,
        oracle: u32,
        native: u32,
        rows: u32,
        size: u32,
        object: Option<*mut dpiObjectType>,
    ) -> Result<Var> {
        let mut raw = ptr::null_mut();
        let mut data = ptr::null_mut();
        check(unsafe {
            dpiConn_newVar(
                self.0,
                oracle as dpiOracleTypeNum,
                native as dpiNativeTypeNum,
                rows,
                size,
                1,
                0,
                object.unwrap_or(ptr::null_mut()),
                &mut raw,
                &mut data,
            )
        })?;
        Ok(Var { raw, data })
    }
}

struct Var {
    raw: *mut dpiVar,
    data: *mut dpiData,
}

impl Drop for Var {
    fn drop(&mut self) {
        unsafe { dpiVar_release(self.raw) };
    }
}

/// 列的类型：显示用的名称，以及怎么取值。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnDesc {
    pub name: String,
    pub type_name: String,
    pub numeric: bool,
    how: How,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum How {
    /// 由客户端库转成文本。
    Text,
    /// 服务器转成文本的带时区时间，没有小数秒时去掉多出来的小数点。
    TzText,
    Bytes,
    Double,
    Float,
    /// 小数秒的位数，日期没有小数秒。
    Time(Option<u8>),
    IntervalDs(u8),
    IntervalYm,
    Rowid,
    Bool,
    /// 不能显示内容的类型（对象、游标），只显示类型名。
    Opaque,
}

/// 取出的一个值，只在处理这一行时有效。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value<'a> {
    Null,
    Text(std::borrow::Cow<'a, str>),
    Bytes(&'a [u8]),
}

struct Fetch {
    columns: Vec<(ColumnDesc, Var)>,
    rows: u32,
}

pub struct Stmt<'c> {
    conn: &'c Conn,
    raw: *mut dpiStmt,
    info: dpiStmtInfo,
    fetch: Option<Fetch>,
}

impl Drop for Stmt<'_> {
    fn drop(&mut self) {
        self.fetch = None;
        unsafe { dpiStmt_release(self.raw) };
    }
}

impl<'c> Stmt<'c> {
    fn new(conn: &'c Conn, raw: *mut dpiStmt) -> Result<Self> {
        let mut info = MaybeUninit::<dpiStmtInfo>::zeroed();
        let r = check(unsafe { dpiStmt_getInfo(raw, info.as_mut_ptr()) });
        let s = Stmt {
            conn,
            raw,
            info: unsafe { info.assume_init() },
            fetch: None,
        };
        r.map(|_| s)
    }

    pub fn is_query(&self) -> bool {
        self.info.isQuery != 0
    }

    pub fn is_plsql(&self) -> bool {
        self.info.isPLSQL != 0
    }

    pub fn is_dml(&self) -> bool {
        self.info.isDML != 0
    }

    fn run(&self, mode: u32) -> Result<u32> {
        let mut n = 0;
        check(unsafe { dpiStmt_execute(self.raw, mode as dpiExecMode, &mut n) })?;
        Ok(n)
    }

    /// 执行。返回成功但有警告时的说明（例如创建的过程编译出错）。
    pub fn execute(&mut self) -> Result<Option<Error>> {
        let n = self.run(DPI_MODE_EXEC_DEFAULT)?;
        // 警告要在下一次调用之前取。
        let e = last_error();
        let warning = (e.code != 0 && !e.message.is_empty()).then_some(e);
        if self.is_query() {
            self.define(n)?;
        }
        Ok(warning)
    }

    /// 只解析查询、取得列信息，不执行。
    pub fn describe(&mut self) -> Result<()> {
        let n = self.run(DPI_MODE_EXEC_DESCRIBE_ONLY)?;
        self.define(n)
    }

    /// 增删改影响的行数。
    pub fn row_count(&self) -> Result<u64> {
        let mut n = 0;
        check(unsafe { dpiStmt_getRowCount(self.raw, &mut n) })?;
        Ok(n)
    }

    /// PL/SQL 用 DBMS_SQL.RETURN_RESULT 返回的下一个结果集。
    pub fn implicit_result(&self) -> Result<Option<Stmt<'c>>> {
        let mut raw = ptr::null_mut();
        check(unsafe { dpiStmt_getImplicitResult(self.raw, &mut raw) })?;
        if raw.is_null() {
            return Ok(None);
        }
        let mut s = Stmt::new(self.conn, raw)?;
        let mut n = 0;
        check(unsafe { dpiStmt_getNumQueryColumns(raw, &mut n) })?;
        s.define(n)?;
        Ok(Some(s))
    }

    pub fn columns(&self) -> Vec<ColumnDesc> {
        self.fetch.as_ref().map_or_else(Vec::new, |f| {
            f.columns.iter().map(|(c, _)| c.clone()).collect()
        })
    }

    fn define(&mut self, n: u32) -> Result<()> {
        let mut infos = Vec::with_capacity(n as usize);
        for i in 1..=n {
            let mut q = MaybeUninit::<dpiQueryInfo>::zeroed();
            check(unsafe { dpiStmt_getQueryInfo(self.raw, i, q.as_mut_ptr()) })?;
            infos.push(unsafe { q.assume_init() });
        }
        let lob = infos.iter().any(|q| is_long(q.typeInfo.oracleTypeNum));
        let rows = if lob { FETCH_ROWS_LOB } else { FETCH_ROWS };
        check(unsafe { dpiStmt_setFetchArraySize(self.raw, rows) })?;
        let mut columns = Vec::with_capacity(infos.len());
        for (i, q) in infos.iter().enumerate() {
            let t = &q.typeInfo;
            let (oracle, native, size, how) = plan(t);
            let object = (oracle == DPI_ORACLE_TYPE_OBJECT).then_some(t.objectType);
            let var = self.conn.var(oracle, native, rows, size, object)?;
            check(unsafe { dpiStmt_define(self.raw, i as u32 + 1, var.raw) })?;
            columns.push((
                ColumnDesc {
                    name: unsafe { text(q.name, q.nameLength) },
                    type_name: type_name(t),
                    numeric: matches!(
                        t.oracleTypeNum,
                        DPI_ORACLE_TYPE_NUMBER
                            | DPI_ORACLE_TYPE_NATIVE_FLOAT
                            | DPI_ORACLE_TYPE_NATIVE_DOUBLE
                    ),
                    how,
                },
                var,
            ));
        }
        self.fetch = Some(Fetch { columns, rows });
        Ok(())
    }

    /// 取一批行，逐行交给 f；返回后面还有没有。
    pub fn fetch(&mut self, mut f: impl FnMut(&[Value])) -> Result<bool> {
        let Some(fetch) = &self.fetch else {
            return Ok(false);
        };
        let (mut index, mut count, mut more) = (0, 0, 0);
        check(unsafe {
            dpiStmt_fetchRows(self.raw, fetch.rows, &mut index, &mut count, &mut more)
        })?;
        for r in index..index + count {
            let mut row = Vec::with_capacity(fetch.columns.len());
            for (c, v) in &fetch.columns {
                row.push(unsafe { value(c, v.data.add(r as usize)) }?);
            }
            f(&row);
        }
        Ok(more != 0)
    }
}

fn is_long(t: u32) -> bool {
    matches!(
        t,
        DPI_ORACLE_TYPE_CLOB
            | DPI_ORACLE_TYPE_NCLOB
            | DPI_ORACLE_TYPE_BLOB
            | DPI_ORACLE_TYPE_LONG_VARCHAR
            | DPI_ORACLE_TYPE_LONG_NVARCHAR
            | DPI_ORACLE_TYPE_LONG_RAW
            | DPI_ORACLE_TYPE_JSON
            | DPI_ORACLE_TYPE_VECTOR
            | DPI_ORACLE_TYPE_XMLTYPE
    )
}

/// 列按什么类型定义：(Oracle 类型, 本地类型, 字节数, 取值方式)。
fn plan(t: &dpiDataTypeInfo) -> (u32, u32, u32, How) {
    let ty = t.oracleTypeNum;
    let bytes = DPI_NATIVE_TYPE_BYTES;
    match ty {
        DPI_ORACLE_TYPE_VARCHAR
        | DPI_ORACLE_TYPE_NVARCHAR
        | DPI_ORACLE_TYPE_CHAR
        | DPI_ORACLE_TYPE_NCHAR => (ty, bytes, t.clientSizeInBytes.max(1), How::Text),
        DPI_ORACLE_TYPE_NUMBER => (ty, bytes, 0, How::Text),
        DPI_ORACLE_TYPE_RAW => (ty, bytes, t.clientSizeInBytes.max(1), How::Bytes),
        DPI_ORACLE_TYPE_NATIVE_FLOAT => (ty, DPI_NATIVE_TYPE_FLOAT, 0, How::Float),
        DPI_ORACLE_TYPE_NATIVE_DOUBLE => (ty, DPI_NATIVE_TYPE_DOUBLE, 0, How::Double),
        DPI_ORACLE_TYPE_DATE => (ty, DPI_NATIVE_TYPE_TIMESTAMP, 0, How::Time(None)),
        DPI_ORACLE_TYPE_TIMESTAMP | DPI_ORACLE_TYPE_TIMESTAMP_LTZ => (
            ty,
            DPI_NATIVE_TYPE_TIMESTAMP,
            0,
            How::Time(Some(t.fsPrecision)),
        ),
        // 由服务器按会话的 NLS_TIMESTAMP_TZ_FORMAT 转成文本。
        DPI_ORACLE_TYPE_TIMESTAMP_TZ => (DPI_ORACLE_TYPE_VARCHAR, bytes, TZ_TEXT, How::TzText),
        DPI_ORACLE_TYPE_INTERVAL_DS => (
            ty,
            DPI_NATIVE_TYPE_INTERVAL_DS,
            0,
            How::IntervalDs(t.fsPrecision),
        ),
        DPI_ORACLE_TYPE_INTERVAL_YM => (ty, DPI_NATIVE_TYPE_INTERVAL_YM, 0, How::IntervalYm),
        DPI_ORACLE_TYPE_ROWID | DPI_ORACLE_TYPE_UROWID => {
            (ty, DPI_NATIVE_TYPE_ROWID, 0, How::Rowid)
        }
        DPI_ORACLE_TYPE_BOOLEAN => (ty, DPI_NATIVE_TYPE_BOOLEAN, 0, How::Bool),
        DPI_ORACLE_TYPE_CLOB | DPI_ORACLE_TYPE_JSON | DPI_ORACLE_TYPE_VECTOR => {
            (DPI_ORACLE_TYPE_LONG_VARCHAR, bytes, 0, How::Text)
        }
        DPI_ORACLE_TYPE_NCLOB => (DPI_ORACLE_TYPE_LONG_NVARCHAR, bytes, 0, How::Text),
        DPI_ORACLE_TYPE_LONG_VARCHAR | DPI_ORACLE_TYPE_LONG_NVARCHAR | DPI_ORACLE_TYPE_XMLTYPE => {
            (ty, bytes, 0, How::Text)
        }
        DPI_ORACLE_TYPE_BLOB | DPI_ORACLE_TYPE_LONG_RAW => {
            (DPI_ORACLE_TYPE_LONG_RAW, bytes, 0, How::Bytes)
        }
        _ => (ty, t.defaultNativeTypeNum, 0, How::Opaque),
    }
}

fn type_name(t: &dpiDataTypeInfo) -> String {
    let ty = t.oracleTypeNum;
    match ty {
        DPI_ORACLE_TYPE_VARCHAR => format!("VARCHAR2({})", t.dbSizeInBytes),
        DPI_ORACLE_TYPE_NVARCHAR => format!("NVARCHAR2({})", t.sizeInChars),
        DPI_ORACLE_TYPE_CHAR => format!("CHAR({})", t.dbSizeInBytes),
        DPI_ORACLE_TYPE_NCHAR => format!("NCHAR({})", t.sizeInChars),
        DPI_ORACLE_TYPE_RAW => format!("RAW({})", t.dbSizeInBytes),
        DPI_ORACLE_TYPE_NUMBER => match (t.precision, t.scale) {
            (0, _) => "NUMBER".into(),
            (p, -127) => format!("FLOAT({p})"),
            (p, 0) => format!("NUMBER({p})"),
            (p, s) => format!("NUMBER({p},{s})"),
        },
        DPI_ORACLE_TYPE_NATIVE_FLOAT => "BINARY_FLOAT".into(),
        DPI_ORACLE_TYPE_NATIVE_DOUBLE => "BINARY_DOUBLE".into(),
        DPI_ORACLE_TYPE_DATE => "DATE".into(),
        DPI_ORACLE_TYPE_TIMESTAMP => format!("TIMESTAMP({})", t.fsPrecision),
        DPI_ORACLE_TYPE_TIMESTAMP_TZ => format!("TIMESTAMP({}) WITH TIME ZONE", t.fsPrecision),
        DPI_ORACLE_TYPE_TIMESTAMP_LTZ => {
            format!("TIMESTAMP({}) WITH LOCAL TIME ZONE", t.fsPrecision)
        }
        DPI_ORACLE_TYPE_INTERVAL_DS => {
            format!("INTERVAL DAY({}) TO SECOND({})", t.precision, t.fsPrecision)
        }
        DPI_ORACLE_TYPE_INTERVAL_YM => format!("INTERVAL YEAR({}) TO MONTH", t.precision),
        DPI_ORACLE_TYPE_ROWID => "ROWID".into(),
        DPI_ORACLE_TYPE_UROWID => "UROWID".into(),
        DPI_ORACLE_TYPE_BOOLEAN => "BOOLEAN".into(),
        DPI_ORACLE_TYPE_CLOB => "CLOB".into(),
        DPI_ORACLE_TYPE_NCLOB => "NCLOB".into(),
        DPI_ORACLE_TYPE_BLOB => "BLOB".into(),
        DPI_ORACLE_TYPE_BFILE => "BFILE".into(),
        DPI_ORACLE_TYPE_LONG_VARCHAR | DPI_ORACLE_TYPE_LONG_NVARCHAR => "LONG".into(),
        DPI_ORACLE_TYPE_LONG_RAW => "LONG RAW".into(),
        DPI_ORACLE_TYPE_JSON => "JSON".into(),
        DPI_ORACLE_TYPE_VECTOR => "VECTOR".into(),
        DPI_ORACLE_TYPE_XMLTYPE => "XMLTYPE".into(),
        DPI_ORACLE_TYPE_STMT => "REF CURSOR".into(),
        DPI_ORACLE_TYPE_OBJECT if !t.objectType.is_null() => {
            let mut i = MaybeUninit::<dpiObjectTypeInfo>::zeroed();
            unsafe {
                if dpiObjectType_getInfo(t.objectType, i.as_mut_ptr()) < 0 {
                    return "OBJECT".into();
                }
                let i = i.assume_init();
                format!(
                    "{}.{}",
                    text(i.schema, i.schemaLength),
                    text(i.name, i.nameLength)
                )
            }
        }
        _ => String::new(),
    }
}

unsafe fn value<'a>(c: &ColumnDesc, d: *mut dpiData) -> Result<Value<'a>> {
    unsafe {
        if dpiData_getIsNull(d) != 0 {
            return Ok(Value::Null);
        }
        let owned = |s: String| Value::Text(s.into());
        Ok(match c.how {
            How::Text | How::TzText | How::Bytes => {
                let b = &*dpiData_getBytes(d);
                let bytes: &'a [u8] = if b.ptr.is_null() || b.length == 0 {
                    &[]
                } else {
                    std::slice::from_raw_parts(b.ptr.cast(), b.length as usize)
                };
                match c.how {
                    How::Bytes => Value::Bytes(bytes),
                    How::TzText => owned(String::from_utf8_lossy(bytes).replacen(". ", " ", 1)),
                    _ => Value::Text(String::from_utf8_lossy(bytes)),
                }
            }
            How::Double => owned(float(dpiData_getDouble(d))),
            How::Float => {
                let v = dpiData_getFloat(d);
                owned(if v.is_finite() {
                    v.to_string()
                } else {
                    float(v.into())
                })
            }
            How::Time(digits) => {
                let t = &*dpiData_getTimestamp(d);
                let mut s = format!(
                    "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
                    t.year, t.month, t.day, t.hour, t.minute, t.second
                );
                if let Some(n) = digits {
                    push_fraction(&mut s, t.fsecond, n);
                }
                owned(s)
            }
            How::IntervalDs(digits) => {
                let v = &*dpiData_getIntervalDS(d);
                let negative = [v.days, v.hours, v.minutes, v.seconds, v.fseconds]
                    .iter()
                    .any(|n| *n < 0);
                let mut s = format!(
                    "{}{} {:02}:{:02}:{:02}",
                    if negative { "-" } else { "+" },
                    v.days.abs(),
                    v.hours.abs(),
                    v.minutes.abs(),
                    v.seconds.abs()
                );
                push_fraction(&mut s, v.fseconds.unsigned_abs(), digits);
                owned(s)
            }
            How::IntervalYm => {
                let v = &*dpiData_getIntervalYM(d);
                let sign = if v.years < 0 || v.months < 0 {
                    "-"
                } else {
                    "+"
                };
                owned(format!("{sign}{}-{}", v.years.abs(), v.months.abs()))
            }
            How::Rowid => {
                let r = (*d).value.asRowid;
                let (mut p, mut len) = (ptr::null(), 0);
                check(dpiRowid_getStringValue(r, &mut p, &mut len))?;
                owned(text(p, len))
            }
            How::Bool => Value::Text(
                if dpiData_getBool(d) != 0 {
                    "TRUE"
                } else {
                    "FALSE"
                }
                .into(),
            ),
            How::Opaque => owned(format!("[{}]", c.type_name)),
        })
    }
}

/// 特殊值和 Oracle 显示的一致。
fn float(v: f64) -> String {
    if v.is_nan() {
        "Nan".into()
    } else if v.is_infinite() {
        if v > 0.0 { "Inf" } else { "-Inf" }.into()
    } else {
        v.to_string()
    }
}

/// 小数秒按列的精度显示。
fn push_fraction(s: &mut String, nanos: u32, digits: u8) {
    if digits > 0 {
        let all = format!("{nanos:09}");
        s.push('.');
        s.push_str(&all[..usize::from(digits.min(9))]);
    }
}
