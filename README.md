# AgentMail

**A desktop mail client with a local store your scripts and AI assistants can read.**

AgentMail syncs IMAP mail to ordinary files on your computer. Read and search cached mail offline, use the CLI to work with it, and review AI-written drafts in the app before sending.

[简体中文](README.zh-CN.md) · [Downloads](https://xwcv.github.io/agentmail/) · [MIT License](LICENSE)

![AgentMail inbox and reader with synthetic messages](docs/screenshots/en/04-reader.png)

## Get started

1. Choose the Apple Silicon macOS package or Windows x64 installer from the downloads page, or [build from source](CONTRIBUTING.md).
2. Enter your email address. Gmail, QQ Mail, NetEase and HUST have provider presets. Other providers can be configured manually using IMAP and SMTP. Use an app password if your provider requires one.
3. The initial sync caches up to the latest 200 messages per folder. Click the sync status to see progress or retry. Use **Sync history** to add older mail from the selected folder.

AgentMail supports threaded reading, multiple accounts, dark and light themes, offline rich-text drafts with attachments, and local full-text search. The outbox pauses automatic delivery retries when the SMTP result is unknown.

## Use AgentMail from a terminal

Build the CLI with `cargo build --locked --release --manifest-path src-tauri/Cargo.toml -p agentmail-cli`, then add the binary from `src-tauri/target/release/` to your PATH.

```sh
agentmail list --folder inbox --unread --limit 10 --json
agentmail search "meeting notes" --limit 5 --json
agentmail draft --to reviewer@example.invalid --subject "Meeting notes" --body-file notes.txt
```

Give your local agent a narrow task, such as “Find the latest project update, summarize the deadline, and prepare a reply for my review.” Have it read the matching message with `agentmail read <uid> --folder <folder>` and submit its response with `agentmail draft --reply-to <uid>`, using the original folder and sender. The [illustrated guide](https://xwcv.github.io/agentmail/#guide) includes setup and a complete example.

The CLI works on local data. Drafts submitted this way wait for approval in the desktop app. The [local interface reference](docs/agent-interface.md) covers the store layout, draft format and JSON event stream.

## Privacy and contributing

Credentials are stored in the OS credential store when you choose to remember them. Cached mail is readable by programs running as the same OS user. Share only the mailbox data your tools need. External images in HTML mail are blocked by default.

[Contributing](CONTRIBUTING.md) · [Security policy](SECURITY.md) · [Release checklist](docs/releasing.md) · [Report an issue](https://github.com/xinggangw/AgentMail/issues/new/choose)

[Interactive demo](docs/demo/index.html) · [OAuth configuration](docs/oauth.md) · [Search benchmark](docs/search-performance.md)
