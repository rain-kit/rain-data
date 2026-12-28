use thiserror::Error;

#[derive(Debug, Error)]
pub enum Error {
    #[error("{0}")]
    Io(#[from] std::io::Error),
    /// 服务器返回的错误，消息是原文。
    #[error("[{code}] {message}")]
    Server { code: i32, message: String },
    #[error("invalid response from the server: {0}")]
    Protocol(String),
    #[error("unsupported: {0}")]
    Unsupported(String),
    /// 有服务器的字符集表示不了的字符。
    #[error("the text contains characters that the server character set cannot represent")]
    Unmappable,
    /// 要求加密，服务器没有打开。
    #[error("the server does not support SSL connections")]
    TlsUnavailable,
    /// 服务器要求加密，连接设置里关闭了。
    #[error("the server requires SSL connections")]
    TlsRequired,
    #[error("{0}")]
    Tls(#[from] native_tls::Error),
    /// 普通 SSL 的证书设置有问题，具体原因由调用方保留。
    #[error("cannot read the SSL certificate settings")]
    TlsConfig,
    /// 国密 SSL 的证书或私钥不能用。
    #[error("{0}")]
    Cert(#[from] crate::gmcert::CertError),
    /// 国密 SSL 握手时服务器返回的警报。
    #[error("the server closed the GM SSL connection: {0}")]
    Alert(String),
    /// 上一次请求没有完成，收发已经对不上。
    #[error("connection is closed")]
    Broken,
}

impl Error {
    /// 连接已经不能再用。
    pub fn is_fatal(&self) -> bool {
        matches!(
            self,
            Error::Io(_) | Error::Tls(_) | Error::Alert(_) | Error::Broken
        )
    }
}

pub type Result<T> = std::result::Result<T, Error>;

pub(crate) fn invalid(what: impl Into<String>) -> Error {
    Error::Protocol(what.into())
}
