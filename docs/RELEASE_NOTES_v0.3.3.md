# AgentMail v0.3.3（通用性与兼容性）

## SMTP STARTTLS（587 端口）

此前发信只支持隐式 TLS（465 等端口），填 587（submission，STARTTLS）会直接失败。现在按端口分派：587 走明文起步 + STARTTLS 升级，其余端口保持隐式 TLS。「测试连接」同样支持 587/25 的 STARTTLS 探测（banner → EHLO → STARTTLS → TLS 握手），不再把 STARTTLS 服务器误报为不可达。

真实网络验证：`smtp.qq.com:587`（STARTTLS）连通 OK，`smtp.163.com:465`（隐式 TLS）连通 OK。

## 邮箱预置扩展

登录页按域名自动填充服务器，并给出对应的授权码提示（语言随界面切换）：

| 邮箱 | IMAP | SMTP | 提示 |
|---|---|---|---|
| QQ / Foxmail | imap.qq.com:993 | smtp.qq.com:465 | 授权码 |
| 163 / 126 / yeah | imap.{域名}:993 | 同左:465 | 客户端授权密码 |
| Gmail / Googlemail | imap.gmail.com:993 | smtp.gmail.com:465 | 应用专用密码 |

用户手动改过服务器字段后预置不再覆盖。

## 验证

`cargo test --workspace` 62 项全过；前端回归（含 QQ 预置提示用例）全过；上述真实服务器连通性探测通过（探测脚本为临时文件，未入库）。
