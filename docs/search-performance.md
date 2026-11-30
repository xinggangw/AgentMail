# 本地邮件搜索基准

```sh
cargo build --locked --release --manifest-path src-tauri/Cargo.toml -p agentmail-cli
node tools/search-benchmark.mjs src-tauri/target/release/agentmail
```

Windows 使用 `src-tauri/target/release/agentmail.exe`。脚本生成 1 万和 10 万封合成邮件，分别计时首次建索引、复用缓存的全文搜索、中文两字词和带附件筛选。耗时包含 CLI 启动、索引读取和结果输出。可在二进制路径后追加一个或多个邮件数量。脚本校验命中 UID，并在结束后移除它创建的临时邮箱。

搜索使用账号目录下的 `.search-index/v1.sqlite3`。缓存由本地正文和索引派生。更新邮件列表时只重新读取变动的正文。索引不可用时自动回退到本地文件扫描。`agentmail rebuild-index` 清空当前账号的派生索引，下次搜索重新生成；如果 SQLite 文件已损坏，可在退出客户端后移除该账号的 `.search-index` 目录。备份邮件时可以略去它，该目录也包含索引化的正文。

## 合成邮箱试跑

同一台 macOS 开发机上的一次 Release CLI 测量，单位为毫秒。

| 邮件数 | 首次建索引及查询 | 已建索引查询中位数（5 次） | 中文短词「评审」 | 中文短词且有附件 | 缓存大小 |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 10,000 | 171 | 7 | 9 | 8 | 2.4 MiB |
| 100,000 | 2,202 | 41 | 68 | 58 | 25.6 MiB |

测试邮件正文较短、查询命中较少。实际耗时和缓存大小随正文数量、大小、存储设备及查询命中数变化。
