# AgentMail v0.3.0（Windows 版）

## Windows 支持

完整移植到 Windows 10+（x64），与 macOS 版共用同一份代码库：

- 密码存 Windows 凭据管理器（macOS 侧仍为钥匙串），绝不落盘
- 设置与日志在 `%APPDATA%\agentmail\`，邮件库默认 `%USERPROFILE%\agent\agentmail-data\`
- 附件打开 / 存储目录打开走 explorer（`explorer /select` 定位文件），Dock 角标在 Windows 上为 no-op
- 界面快捷键文案随平台切换：Windows 显示 Ctrl（功能上一直支持），「钥匙串」措辞替换为「凭据管理器」
- 打包产出 NSIS 安装包（`src-tauri/target/release/bundle/nsis/`）；`tools\build-windows.bat` 一键构建（自动定位并初始化 MSVC 环境，避开 Git Bash 的 link.exe 抢占问题）
- 修复 tauri-build 静态 CRT 机制与 workspace 内独立 CLI 包的链接冲突（`rustc-link-arg` 不跨包传播，CLI 需在 `cli/build.rs` 补齐同一份指令）

## 一致性打磨

- Windows 中文字体栈补上 Microsoft YaHei（不再依赖系统兜底），等宽字体加 Cascadia Mono
- localStorage 偏好键统一为 `agentmail-*`，旧 `hust-mail-*` 键读取时自动迁移
- 修复：旧邮件后台补齐 HTML 排版后，阅读界面仍显示旧的纯文本渲染（正文渲染缓存键只有 uid，未随内容变化失效）
- 测试修复：快捷键帮助面板断言按平台区分 ⌘/Ctrl；jsdom 降到 25.x 以兼容 Node 20

## 验证

Windows 实机：`cargo test --workspace` 62 项全过；`npx tauri build` 产出 NSIS 安装包并冒烟启动；`agentmail.exe accounts` 正常。无头走查 9 视图 × 双主题 × 双语 36 张截图全过（Windows + 系统 Chrome）；前端回归套件（快捷键 22 项、界面 47 项、阅读竞态、HTML 渲染 22 项、CSP）全过。
