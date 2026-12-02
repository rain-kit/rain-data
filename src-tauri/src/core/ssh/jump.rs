//! 经跳板机连接：依次登录各级跳板机，每一级都通过上一级的 direct-tcpip channel 建立，最后连到隧道主机。

use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use super::{DialOptions, SshClient, SshError, SshHost};
use crate::core::proxy::ProxyConfig;

/// 依次连接 hops：前面的是跳板机（第一台直接或经代理连接），最后一台是隧道主机。
/// 返回隧道主机的连接，它持有全部跳板机连接。
pub async fn connect_chain(
    hops: &[SshHost],
    opts: &DialOptions,
    proxy: Option<&ProxyConfig>,
    cancel: &CancellationToken,
) -> Result<Arc<SshClient>, SshError> {
    let Some((first, rest)) = hops.split_first() else {
        return Err(SshError::Failed(msg!("err.ssh.other", "SSH 错误")));
    };
    let mut client = super::connect(first, opts, proxy, cancel)
        .await
        .map_err(|e| jump_failed(first, rest.is_empty(), e))?;
    let mut prev = first;
    for (i, hop) in rest.iter().enumerate() {
        let last = i + 1 == rest.len();
        client = client
            .connect_via(&prev.addr(), hop, opts, cancel)
            .await
            .map_err(|e| jump_failed(hop, last, e))?;
        prev = hop;
    }
    Ok(client)
}

/// 跳板机连接失败：消息里带上是哪一台。隧道主机本身的错误原样返回。
fn jump_failed(hop: &SshHost, last: bool, e: SshError) -> SshError {
    if last || matches!(e, SshError::Cancelled) {
        return e;
    }
    let (addr, reason) = (hop.addr(), e.msg());
    SshError::Failed(msg!(
        "err.ssh.jumpFailed",
        "连接跳板机 {addr} 失败: {reason}",
        addr,
        reason
    ))
}
