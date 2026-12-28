# dm

达梦 DM8 的异步客户端，只给 Rain Data 使用，不发布到 crates.io。

改自 [dm-rust](https://github.com/daxiangme/dm-rust) 0.1.1（提交 `ed3cc69d9cbe8af3605c203b549baf5fe4fa7629`，Apache-2.0，见 [LICENSE](./LICENSE)）。协议的字段和取值见 [docs/protocol-spec.md](./docs/protocol-spec.md)，是上游的原文；代码注释里的“规格 §”指这份文档。

## 和上游不同的地方

去掉的：连接池、`sqlx`、语句缓存、绑定变量、大字段上传、`OUT` 参数、snappy 压缩。达梦的文本和 `0x…` 二进制字面量没有长度限制，用不到绑定变量。

改动的：

- 查询逐批读取，不再一次取完全部行；读到一半可以停下，会话继续使用。
- 一个语句句柄反复直接执行，每条语句一次往返。
- 随每个结果交出 `PRINT` 和 `DBMS_OUTPUT` 的内容、事务状态。
- 二进制大字段可以只读开头一段，同时给出总长度。
- `TIMESTAMP WITH LOCAL TIME ZONE` 按会话时区换算，上游给出的是数据库时区的时间。
- 文本按服务器的字符集严格解码，解不出来时给出原始字节；写入时有字符集表示不了的字符就报错，不替换。
- TLS 改用 `native-tls`，由调用方决定校验到哪一级；可以要求必须加密。
- 支持 SM4 通信加密，能取得实际协商出的算法。
- 不按响应里的长度直接分配内存。

## 测试

`tests/live.rs` 需要真实的服务器，用环境变量 `DM_TEST` 指定（`主机:端口`，多个用逗号分隔），`DM_TEST_PASSWORD` 是 `SYSDBA` 的密码；没有设置时跳过。
