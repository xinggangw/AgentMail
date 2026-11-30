# AgentMail 命令行与本地数据接口

[返回项目首页](../README.zh-CN.md)

## 命令行工具

`agentmail` 与 GUI 共用同一份纯文件逻辑，**只读写本地文件、不碰 IMAP**，所以不需要应用在运行。

```bash
cd src-tauri && cargo build --release -p agentmail-cli
alias agentmail="$PWD/target/release/agentmail"   # Windows 直接用 target\release\agentmail.exe
```

```bash
agentmail accounts                                     # 列出已保存账号
agentmail list [--folder inbox] [--unread] [--limit N] [--json]
agentmail search <query> [--from X] [--folder F] [--has-attachment] [--limit N] [--json]
agentmail read <uid> [--folder F] [--meta] [--html]   # --meta 头部；--html 本地 HTML 正文
agentmail events [--follow] [--limit N]               # 消费事件流，--follow 持续跟随
```

通用参数 `--account <email>`（默认当前活跃账号）、`--json`（NDJSON 输出）。

投递草稿给用户审批（**这是 agent 写邮件的正规入口**）：

```bash
agentmail draft --to reviewer@example.invalid \
                --subject "关于基金申报的补充说明" \
                --body-file ./note.md \
                --attach ./补充说明.pdf
```

`agentmail read <uid> --html` 直接读取本地保存的 HTML，保留表格、链接和排版；加 `--json` 返回包含 `uid`、`folder` 和 `body_html` 的 JSON。纯文本邮件返回转义后的 `<pre>`。旧邮件还没有 HTML 缓存时会明确提示，不会隐式联网。Agent 也可直接读取邮件目录中的 `.txt.html` 文件。HTML 是邮件内容，客户端显示时仍会消毒并默认阻止远程图片。

草稿会落到 `drop/`，应用拾取后进入「待审批」，**必须由人在界面上点确认才会真的发出**。应用没运行时 `drop/` 会持续累积，下次启动或同步时统一接管。`--html` 会把 `--body` 的内容当 HTML 处理（供 agent 生成富文本），不加则按纯文本。

## 审批协议（agent → 人）

```
<store>/<邮箱>/drop/<uuid>.json     agent 投递入口（应用不运行时可反复累积）
<store>/<邮箱>/drop/<uuid>.att/     附件，文件名 <序号>_<清洗后的原名>
        ↓ 应用拾取（scan_drops）
<store>/<邮箱>/approval/<uuid>.json  待审批
<store>/<邮箱>/approval/<uuid>.att/
        ↓ 人工点「批准并发送」
<store>/<邮箱>/outbox/<uuid>.json   进入可靠发件管道
```

`drop/<uuid>.json` 的字段（`cc` 之后各项均可省略）：

| 字段 | 说明 |
|---|---|
| `id` | 必须是 36 位 uuid，且与文件名一致，否则拒收 |
| `to` / `cc` | 收件人 / 抄送 |
| `subject` | 主题 |
| `body_text` / `body_html` | 正文，二选一；HTML 渲染前过白名单消毒 |
| `attachments` | `[{name, file, size}]`，`file` 只允许 att 目录内的裸文件名 |
| `source` | 来源标记，如 `cli` / `agent-drop`，显示在审批界面上 |
| `created` | Unix 时间戳 |

三条硬约束（详见「安全模型」）：

1. **id 与文件名必须都是裸 uuid 且一致** —— 防路径穿越与"用 A 的名字装 B 的内容"
2. **同 id 的重复投递被拒绝** —— 已存在的待审批条目不会被覆盖
3. **批准时校验内容摘要** —— 列表渲染时算一次 SHA-256，用户点确认时带回来与磁盘内容比对，不一致即拒绝发送

## 事件流

`<store>/<邮箱>/events.jsonl`，每行一个 JSON 对象，agent 用 `agentmail events --follow` 消费。所有事件都带 `event` 与 `ts`（Unix 秒）字段：

| 事件 | 附加字段 | 含义 |
|---|---|---|
| `new_mail` | `folder` `uid` `subject` `from` | 收到新邮件 |
| `new_mail_batch` | `folder` `count` | 单次同步新邮件超过 20 封时的合并提示 |
| `sent` | `to` `subject` `message_id` | 邮件已发出 |
| `send_failed` | `to` `subject` `attempts` `error` | 发送失败并留在队列等待重试 |
| `draft_pending` | `id` `subject` `to` `source` | 拾取到 agent 投递的草稿，进入待审批 |
| `draft_approved` | `id` `subject` `to` | 人工批准 |
| `draft_rejected` | `id` `subject` `to` | 人工驳回 |
| `sync` | `ok` `new` `outbox_sent` `outbox_failed` `drafts_pending` `duration_ms` | 一轮同步结束。连接失败时带 `error`，部分失败时带 `failed_folders` |

```json
{"event":"new_mail","folder":"inbox","uid":142,"subject":"基金项目指南","from":"sender@example.invalid","ts":1790300000}
```

文件超过 5MB 截断保留最后 2.5MB（按行对齐）。事件目录定义在 `src-tauri/src/events.rs` 的 `EVENT_CATALOG`，并由单测扫描源码里的发射点校验两边不脱节。

## 数据位置

| 内容 | macOS 路径 | Windows 路径 |
|---|---|---|
| 邮件库存储 | `~/agent/agentmail-data/<邮箱>/`（设置中可自定义） | `%USERPROFILE%\agent\agentmail-data\<邮箱>\` |
| 设置与日志 | `~/Library/Application Support/agentmail/` | `%APPDATA%\agentmail\` |
| 密码 | macOS 钥匙串（service: `agentmail`），绝不落盘 | Windows 凭据管理器（target: `agentmail`），绝不落盘 |

非收件箱的目录名含服务器原始文件夹名的哈希。升级时自动迁移归属明确的旧目录；发生命名冲突时保留旧文件，分别从服务器重建缓存。脚本可通过 `folders.json` 查询目录映射。

邮件文件示例

```
~/agent/agentmail-data/demo@example.invalid/inbox/1422423401_20261001-2113_基金项目指南.txt
```

## 安全模型

- **邮件正文不可信输入处理**：HTML 邮件经 DOMParser 白名单重建（标签/属性双白名单，`svg`/`math` 整棵丢弃，事件属性一律剥离，内联 `style` 只放行排版类属性并禁掉 `url()`/`expression()`/`@import` 与定位属性），远程图片默认拦截（防跟踪像素，需手动点「显示远程图片」），所有进入 `innerHTML` 的路径都过这一道。
- **审批队列（agent 代笔）**：agent 只能投递草稿到审批队列；`批准并发送` 会校验用户确认时看到的内容与磁盘内容和附件字节的摘要（SHA-256），不一致即拒绝发送。附件路径以账号邮件库根目录为锚点校验，`att` 目录本身是符号链接、或文件名含 `..`、或指向目录外，一律拒绝发送而不是静默跳过。
- **发件去重**：每次提交有稳定 ID。SMTP 尝试前先写入状态，确认成功后再记录投递成功。发送中断或状态写入失败时，队列保留投递结果未知的条目，由用户核对。已确认投递的条目只重试归档到已发送文件夹。
- **账号状态原子切换**：凭据与会话成对换入，切换过程中若检测到账号不匹配则丢弃旧会话重连，存储目录始终由同一份凭据快照推导，杜绝跨账号串数据。
- **已知边界**：同一系统用户（同 uid）下的进程对本机邮件库目录有读写权，审批机制防御的是 agent 误操作与跨目录越界，不构成对同 uid 恶意进程的隔离保证。邮件明文落盘为项目明确的设计选择，便于 agent 读取。**Rust 侧返回的错误串目前是中文，英文界面下会原样显示**，尚未做错误码化。
- **网络**：IMAP/SMTP 均强制 TLS；密码仅存 macOS 钥匙串 / Windows 凭据管理器。

## 回复原邮件并交给人工审批

用 `agentmail search "评审材料" --json` 定位邮件，再用 `agentmail read 41 --folder INBOX` 查看原文。以下命令引用收件箱 UID 41，并将本地附件复制到待审批草稿。

```sh
agentmail draft --folder INBOX --reply-to 41 --to lin@example.invalid \
  --subject "Re: 春季项目 · 周会纪要" --body "我会在周四前提交材料。" \
  --attach ./评审议程.txt
```

在桌面端打开「待审批」，展开关联原邮件，对照收件人、正文和附件文件名，再批准发送。批准时会校验草稿与附件内容，以及原邮件的 Message-ID。原邮件失效时可重新生成草稿。要在合成数据上跑同样的流程，执行 `node examples/approval-workflow.mjs src-tauri/target/release/agentmail`（Windows 使用 `agentmail.exe`）。脚本会生成独立临时邮箱并打印待审批草稿的位置。官网的示例邮箱可以体验模拟审批。

增量同步会在每个已写入本地的批次后记录新邮件事件。诊断日志中的 `first_inbox_batch elapsed_ms` 是从账号同步开始到收件箱第一批可读的耗时，涵盖文件夹枚举，起点在打开 IMAP 会话之后。
