# mssql-tds

SQL Server 的异步客户端，改自微软的 [mssql-tds](https://crates.io/crates/mssql-tds) 0.5.0（MIT，见 `LICENSE`）。

放进仓库是因为上游只能用系统的 CA 校验服务器证书，不能指定 CA 文件。和上游的差别：

- `EncryptionOptions` 加了 `ca_certificate`：服务器证书必须由文件里的某个 CA 签发，不再使用系统的 CA。Linux、macOS 交给 native-tls；Windows 在握手后用 `win_tls/ca.rs` 验证证书链和主机名。
- 默认不打开 `tls-network-framework`（macOS 上另一种 TLS 实现，要 10.15 以上）。
- `Cargo.toml` 去掉了开发依赖和性能测试，不运行上游的单元测试。
- `ssl_handler.rs` 里一处 `map_or_else` 改成 `map_or`，`tds_connection_provider.rs` 里一处改成 `is_some_and`，否则当前 Clippy 会报 `unnecessary_lazy_evaluations`。

改过的地方都有 `Rain Data` 注释，升级时在新版本上重新加一遍。
