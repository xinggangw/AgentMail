# Contributing to AgentMail

中文和英文的 issue、pull request 都欢迎。

## Build and run

On macOS, install the Xcode command-line tools. On Windows, install the Microsoft C++ Build Tools and WebView2. Use Node.js 22 and Rust 1.91 or newer.

```sh
npm ci
npm run tauri -- dev
```

The desktop app uses the files in `frontend/` directly. The Tauri commands are in `src-tauri/src/main.rs`, IMAP/SMTP synchronization is in `src-tauri/src/sync.rs`, and the CLI shares the local store with the desktop app. Testing the UI with the browser fixtures requires no mailbox, credentials or network access to an email provider.

## Verify a change

```sh
cargo test --locked --workspace --manifest-path src-tauri/Cargo.toml
npm ci --prefix tools/uitest
npx --prefix tools/uitest playwright install chrome
node tools/uitest/reliability.test.mjs
node tools/uitest/window.test.mjs
```

Run `bash tools/uitest/all.sh` for the complete local suite. The screenshot step writes to `docs/screenshots/`. For a UI change, include a relevant screenshot from synthetic data and describe which platforms you checked.

When reporting an issue, tell us your AgentMail version, operating system, provider type, and the steps that led to the problem. Use invented messages and example addresses in reproductions. See [SECURITY.md](SECURITY.md) for private reporting.

If you are changing on-disk formats, keep old stores readable and cover the upgrade path with a test. For sync or send changes, include a regression test for an interrupted operation where possible.
