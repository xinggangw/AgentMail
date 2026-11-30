# AgentMail

**邮件留在电脑上，桌面应用和本地 AI 助手都能用。**

AgentMail 是一款 macOS 和 Windows 邮件客户端。同步过的邮件可以离线阅读、搜索，也可以用普通文件工具或命令行读取。AI 助手可以提交草稿，你在桌面应用里确认收件人、正文和附件后再发送。

[English](README.en.md) · [下载安装](https://github.com/xwcv/AgentMail/releases/latest) · [产品主页](https://xwcv.github.io/AgentMail/) · [MIT 许可证](LICENSE)

![AgentMail 收件箱和阅读区，使用示例邮件](docs/screenshots/zh/04-reader.png)

## 第一次使用

1. 在 Releases 选择 Apple Silicon 的 macOS 安装包，或 Windows x64 的安装程序。也可以[从源码运行](CONTRIBUTING.md)。
2. 打开 AgentMail，输入邮箱地址。QQ、163、Gmail 和华中科技大学邮箱有预填配置，其他邮箱可手动填写 IMAP 和 SMTP。需要授权码的服务商请使用其应用专用密码。勾选「记住密码」后，凭据保存在系统钥匙串或凭据管理器。
3. 首次每个文件夹同步近 200 封。点击底部的同步状态可查看进度或重试。需要查更早的邮件时，在对应文件夹使用「补同步」。

## 日常使用

- **读写邮件**。会话或列表视图、富文本写信、附件、多账号切换、深浅主题和键盘快捷键。
- **离线处理**。打开已缓存邮件、搜索正文、保存本机富文本草稿和附件。SMTP 投递结果无法确认时，发件箱会暂停自动重发。
- **给脚本和助手使用**。每封邮件有一份本地纯文本文件，HTML 排版单独缓存。CLI 提供 JSON 输出和事件流，助手提交的草稿进入审批队列。

## 用 CLI 查邮件、交草稿

构建 CLI 或使用对应平台的发布附件。

```sh
cargo build --locked --release --manifest-path src-tauri/Cargo.toml -p agentmail-cli

agentmail list --folder inbox --unread --limit 10 --json
agentmail search "会议纪要" --limit 5 --json
agentmail draft --to reviewer@example.invalid --subject "会议纪要" --body-file notes.txt
```

构建结果在 `src-tauri/target/release/`。将 CLI 加到 PATH 后可直接使用。草稿会出现在桌面应用的「待审批」。完整的 CLI 参数、存储目录和事件定义见[本地数据接口](docs/agent-interface.md)。

## 隐私

邮件库中的正文是明文文件。与 AgentMail 使用同一系统账号运行的程序可以访问这些文件，请只向已信任的助手开放需要处理的目录。HTML 邮件会过滤，远程图片默认拦截。[安全策略](SECURITY.md)

## 参与项目

[示例邮箱](docs/demo/index.html) · [草稿审批示例](docs/agent-interface.md) · [搜索基准](docs/search-performance.md) · [构建与贡献指南](CONTRIBUTING.md) · [反馈问题](https://github.com/xwcv/AgentMail/issues/new/choose) · [发布检查表](docs/releasing.md) · [历史发布说明](docs/RELEASE_NOTES_v0.3.3.md)

界面截图使用虚构邮件。项目采用 [MIT 许可证](LICENSE)。
