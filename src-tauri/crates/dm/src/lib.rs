//! 达梦 DM8 的异步客户端，改自 dm-rust 0.1.1（Apache-2.0），改动见 README。

mod codec;
mod conn;
mod crypto;
mod error;
mod gmcert;
mod msg;
mod tlcp;
mod types;
mod value;
mod wire;

pub use conn::{Connection, Options, Reply, Tls, TlsOptions};
pub use error::{Error, Result};
pub use gmcert::{CertError, Verify};
pub use msg::Column;
pub use tlcp::GmOptions;
pub use types::*;
pub use value::Value;
pub use wire::Encoding;
