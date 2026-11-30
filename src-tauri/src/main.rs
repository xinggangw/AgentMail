// AgentMail — AI Agent 时代的桌面邮件客户端（Tauri 2 后端）
// Prevents the console window on Windows in release.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod oauth;
mod sync;

// 共享库（与 CLI agentmail 共用）：纯文件逻辑
use agentmail_lib::{approval, events, log, search, settings, store};
use agentmail_lib::settings::{AccountCfg, OAuthProvider, Settings};
use agentmail_lib::search::{SearchFilter, SearchHit};
use imap::Session;
use native_tls::TlsStream;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub(crate) type ImapSession = Session<TlsStream<TcpStream>>;

// ============================== 状态与凭据 ==============================

#[derive(Clone)]
pub(crate) struct Creds {
    pub email: String,
    pub password: String,
    pub oauth: Option<oauth::Authorization>,
    pub imap_host: String,
    pub imap_port: u16,
    pub smtp_host: String,
    pub smtp_port: u16,
}

/// IMAP 会话 + 它归属的账号。两者必须同进同出：
/// 会话与凭据一旦错配，就会拿 A 的会话去同步/追加 B 的目录（跨账号串数据）。
struct SessionSlot {
    account: String,
    session: ImapSession,
}

/// 运行期状态。creds 与 session 分成两把锁：
///
/// - `session` 的锁覆盖整个网络操作，保证同一时刻只有一个 IMAP 操作在跑；
/// - `creds` 只被短读短写，不与网络操作互斥。
///
/// 早前两者共用一把锁，于是 `with_session` 持锁跑完整账号同步期间，
/// 所有只读一下 creds 的命令（发信、存草稿、测服务器）全被堵住。
///
/// 锁序约定：reader_session → session → creds，任何地方都不得反向嵌套（拿到 creds 锁后再去要
/// session 锁），否则构成 AB-BA 死锁。嵌套只出现在 with_session / swap_account
/// 两处，其余路径一律"取一把、放一把"的独立作用域。
#[derive(Default)]
struct AppState {
    creds: Mutex<Option<Creds>>,
    session: Mutex<Option<SessionSlot>>,
    reader_session: Mutex<Option<SessionSlot>>,
    oauth_login: Mutex<()>,
    downloaded_files: Mutex<HashSet<PathBuf>>,
    index_updates: Mutex<()>,
    /// index.json 读取缓存：路径 → (mtime, 条目)。搜索、收件人联想、列表分页都会反复
    /// 读同一批 index.json；文件被同步/标记写回时 mtime 变化，缓存自动失效。
    index_cache: Mutex<std::collections::HashMap<PathBuf, (Option<std::time::SystemTime>, Arc<Vec<store::IndexEntry>>)>>,
}

/// 带 mtime 校验的 index.json 读取缓存。
fn read_index_cached(state: &SharedState, dir: &std::path::Path) -> Arc<Vec<store::IndexEntry>> {
    let path = dir.join("index.json");
    let mtime = fs::metadata(&path).and_then(|m| m.modified()).ok();
    let mut cache = state.index_cache.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((ts, entries)) = cache.get(&path) {
        if *ts == mtime && mtime.is_some() {
            return entries.clone();
        }
    }
    let entries = Arc::new(store::read_index(dir));
    match mtime {
        Some(mt) => {
            cache.insert(path, (Some(mt), entries.clone()));
        }
        None => {
            cache.remove(&path);
        }
    }
    entries
}

type SharedState = Arc<AppState>;

/// 取 creds 锁（只用于极短读写）。
fn lock_creds(state: &SharedState) -> Result<std::sync::MutexGuard<'_, Option<Creds>>, String> {
    state.creds.lock().map_err(|_| "内部错误：状态锁损坏".to_string())
}

/// 取 session 锁（覆盖整个网络操作）。
fn lock_session(state: &SharedState) -> Result<std::sync::MutexGuard<'_, Option<SessionSlot>>, String> {
    state.session.lock().map_err(|_| "内部错误：状态锁损坏".to_string())
}

/// 原子切换账号状态。
///
/// 先阅读会话锁，再同步会话锁，最后凭据锁；等待运行中的网络操作结束。
/// 清除旧阅读连接，把账号与会话一起换掉。
///
/// 早前是分两次独立加锁的（先 creds 后 session），中间那个窗口里并发命令能读到
/// 新账号的 creds 却还配着旧账号的会话。
fn swap_account(state: &SharedState, creds: Option<Creds>, sess: Option<ImapSession>) -> Result<(), String> {
    let mut reader = state.reader_session.lock().map_err(|_| "内部错误：阅读会话锁损坏")?;
    let mut sguard = lock_session(state)?;
    let mut cguard = lock_creds(state)?;
    *reader = None;
    *cguard = creds.clone();
    *sguard = match (creds, sess) {
        (Some(c), Some(s)) => Some(SessionSlot { account: c.email.clone(), session: s }),
        _ => None,
    };
    Ok(())
}

/// 登出并清空当前会话与凭据（原子）。先尽力向服务器道别，再清状态。
fn clear_session_and_creds(state: &SharedState) {
    if let Ok(mut g) = lock_session(state) {
        if let Some(slot) = g.take() {
            let mut sess = slot.session;
            let _ = sess.logout();
        }
    }
    let _ = swap_account(state, None, None);
}

#[derive(Debug)]
pub(crate) struct MailErr {
    pub msg: String,
    pub retryable: bool,
    pub use_compatible_fetch: bool,
}

impl MailErr {
    pub fn new(msg: impl Into<String>) -> Self {
        MailErr { msg: msg.into(), retryable: false, use_compatible_fetch: false }
    }

    pub fn at_stage(mut self, stage: &str) -> Self {
        self.msg = format!("{}：{}", stage, self.msg);
        self
    }
}

pub(crate) type MailResult<T> = Result<T, MailErr>;

impl From<imap::error::Error> for MailErr {
    fn from(e: imap::error::Error) -> Self {
        use imap::error::Error as E;
        match &e {
            E::Io(_) | E::ConnectionLost | E::Tls(_) | E::Parse(_) => MailErr {
                msg: format!("网络连接错误：{}", e),
                retryable: true,
                use_compatible_fetch: false,
            },
            E::No(s) => MailErr::new(format!("服务器拒绝操作：{}", s)),
            E::Bad(s) => MailErr::new(format!("服务器返回错误：{}", s)),
            _ => MailErr::new(format!("IMAP 错误：{}", e)),
        }
    }
}


// ============================== 序列化返回类型 ==============================

#[derive(Serialize)]
struct AccountInfo {
    email: String,
    display_name: String,
    store_path: String,
    password_saved: bool,
    oauth_provider: Option<OAuthProvider>,
    imap_host: String,
    imap_port: u16,
    smtp_host: String,
    smtp_port: u16,
}

fn account_info(creds: &Creds, password_saved: bool) -> AccountInfo {
    AccountInfo {
        email: creds.email.clone(),
        display_name: creds.email.split('@').next().unwrap_or("").to_string(),
        store_path: effective_store_base(),
        password_saved,
        oauth_provider: creds.oauth.as_ref().map(|auth| auth.provider),
        imap_host: creds.imap_host.clone(),
        imap_port: creds.imap_port,
        smtp_host: creds.smtp_host.clone(),
        smtp_port: creds.smtp_port,
    }
}

#[derive(Serialize)]
struct AccountListItem {
    email: String,
    display_name: String,
    imap_host: String,
    imap_port: u16,
    smtp_host: String,
    smtp_port: u16,
    signature: String,
    has_password: bool,
    is_active: bool,
}

#[derive(Serialize)]
struct FolderInfo {
    name: String,
    display_name: String,
    kind: String,
    unread: u32,
    total: u32,
}

#[derive(Serialize)]
struct MessageMeta {
    uid: u32,
    from_name: String,
    from_email: String,
    subject: String,
    date_unix: i64,
    seen: bool,
    flagged: bool,
    has_attachments: bool,
    snippet: String,
}

#[derive(Serialize)]
struct AttachmentMeta {
    part: String,
    filename: String,
    mime: String,
    size: usize,
}

#[derive(Serialize)]
struct MessageFull {
    uid: u32,
    from_name: String,
    from_email: String,
    to: String,
    cc: String,
    subject: String,
    date_unix: i64,
    seen: bool,
    flagged: bool,
    message_id: String,
    references: Vec<String>,
    body_html: String,
    body_text: String,
    html_pending: bool,
    attachments: Vec<AttachmentMeta>,
}

#[derive(Serialize)]
struct ServerTestResult {
    imap_ok: bool,
    smtp_ok: bool,
    imap_error: String,
    smtp_error: String,
}

#[derive(Serialize)]
struct SendOutcome {
    queued: bool,
    error: String,
}

// ============================== 设置文件与钥匙串 ==============================

fn settings_path() -> Result<PathBuf, String> {
    settings::settings_path()
}

fn read_settings() -> Option<Settings> {
    settings::read_settings()
}

fn write_settings(s: &Settings) -> Result<(), String> {
    settings::write_settings(s)
}

fn upsert_account(s: &mut Settings, acc: AccountCfg) {
    settings::upsert_account(s, acc)
}

fn remove_account_from(s: &mut Settings, email: &str) {
    settings::remove_account_from(s, email)
}

// ============================== 一次性迁移（hust-mail → agentmail） ==============================

const KEYCHAIN_SERVICE: &str = "agentmail";
const KEYCHAIN_SERVICE_OLD: &str = "hust-mail";

pub(crate) enum DirMigration {
    Renamed,
    Merged,
    KeptNew,
    Nothing,
    Failed(String),
}

/// 目录迁移：旧存在且新不存在 → 整体重命名；两者都在 → 把旧目录中新目录缺失的条目逐个搬入
/// （app.log 两者都有时拼接旧内容到新文件末尾后删除旧文件）。幂等。
pub(crate) fn migrate_dir(old: &std::path::Path, new: &std::path::Path) -> DirMigration {
    if new.exists() {
        if !old.exists() {
            return DirMigration::KeptNew;
        }
        // 两者都在：合并缺失条目（不覆盖新目录已有内容）
        let rd = match fs::read_dir(old) {
            Ok(r) => r,
            Err(e) => return DirMigration::Failed(e.to_string()),
        };
        for ent in rd.flatten() {
            let name = ent.file_name();
            let src = ent.path();
            let dst = new.join(&name);
            if dst.exists() {
                if name == "app.log" {
                    // 日志连续性：旧日志拼到新日志末尾
                    if let Ok(data) = fs::read(&src) {
                        use std::io::Write;
                        if let Ok(mut f) = fs::OpenOptions::new().append(true).open(&dst) {
                            let _ = f.write_all(b"\n--- migrated from hust-mail ---\n");
                            let _ = f.write_all(&data);
                        }
                        let _ = fs::remove_file(&src);
                    }
                }
                continue;
            }
            if fs::rename(&src, &dst).is_err() {
                let _ = fs::copy(&src, &dst);
                let _ = fs::remove_file(&src);
            }
        }
        return DirMigration::Merged;
    }
    if !old.exists() {
        return DirMigration::Nothing;
    }
    match fs::rename(old, new) {
        Ok(()) => DirMigration::Renamed,
        Err(e) => DirMigration::Failed(e.to_string()),
    }
}

/// 仅当未自定义 store_path 时才迁移默认邮件存储目录。
pub(crate) fn should_migrate_mailstore(store_path: &str) -> bool {
    store_path.trim().is_empty()
}

fn log_migration(event: &str, m: DirMigration) {
    let (r, extra) = match &m {
        DirMigration::Renamed => ("renamed", String::new()),
        DirMigration::Merged => ("merged_missing_entries", String::new()),
        DirMigration::KeptNew => ("kept_new", String::new()),
        DirMigration::Nothing => ("nothing_to_do", String::new()),
        DirMigration::Failed(e) => ("err", format!(" msg={}", e)),
    };
    log::log("migrate", &format!("event={} result={}{}", event, r, extra));
}

fn run_migrations() {
    // 1. App Support 目录先行（settings.json / app.log 都在里面）
    if let (Some(old), Some(cfg)) = (
        dirs::config_dir().map(|d| d.join("hust-mail")),
        dirs::config_dir().map(|d| d.join("agentmail")),
    ) {
        log_migration("app_support_dir", migrate_dir(&old, &cfg));
    }
    // 2. 默认邮件存储目录（用户自定义 store_path 时不迁移）
    let custom = read_settings().map(|s| s.store_path).unwrap_or_default();
    if should_migrate_mailstore(&custom) {
        log_migration(
            "mailstore_dir",
            migrate_dir(&store::default_base_dir_old(), &store::default_base_dir()),
        );
    } else {
        log::log("migrate", "event=mailstore_dir result=skipped_custom_store_path");
    }
}

/// 纯决策：新旧 service 读取结果 → (密码, 是否需要迁移)。
pub(crate) fn pick_credential(new: Option<String>, old: Option<String>) -> (Option<String>, bool) {
    match (new, old) {
        (Some(p), _) => (Some(p), false),
        (None, Some(p)) => (Some(p), true),
        (None, None) => (None, false),
    }
}

/// 钥匙串迁移读取：先查新 service；命中旧 service 则复制到新 service 并删除旧条目。
fn keychain_get_migrating(email: &str) -> Option<String> {
    let new = keyring::Entry::new(KEYCHAIN_SERVICE, email)
        .ok()
        .and_then(|e| e.get_password().ok());
    let old = keyring::Entry::new(KEYCHAIN_SERVICE_OLD, email)
        .ok()
        .and_then(|e| e.get_password().ok());
    let (pw, migrate) = pick_credential(new, old);
    if migrate {
        let copied = keyring::Entry::new(KEYCHAIN_SERVICE, email)
            .and_then(|e| e.set_password(pw.as_deref().unwrap_or("")))
            .is_ok();
        if copied {
            if let Ok(e) = keyring::Entry::new(KEYCHAIN_SERVICE_OLD, email) {
                let _ = e.delete_credential();
            }
        }
        log::log("migrate", &format!(
            "event=keychain_service email={} result={}",
            email,
            if copied { "ok" } else { "copy_failed_keep_old" }
        ));
    }
    pw
}


fn keychain_set(email: &str, password: &str) -> Result<(), String> {
    let entry = keyring::Entry::new(KEYCHAIN_SERVICE, email).map_err(|e| e.to_string())?;
    entry
        .set_password(password)
        .map_err(|e| format!("写入钥匙串失败：{}", e))?;
    // 写入新 service 成功后清掉旧 service 条目（迁移收尾）
    if let Ok(old) = keyring::Entry::new(KEYCHAIN_SERVICE_OLD, email) {
        let _ = old.delete_credential();
    }
    Ok(())
}

fn keychain_get(email: &str) -> Option<String> {
    keychain_get_migrating(email)
}

/// 带日志的钥匙串读取（用于诊断自动登录失败原因；含旧 service 迁移）
fn keychain_get_logged(email: &str, tag: &str) -> Option<String> {
    let r = keychain_get_migrating(email);
    if r.is_none() {
        let detail = keyring::Entry::new(KEYCHAIN_SERVICE, email)
            .and_then(|e| e.get_password())
            .err()
            .map(|e| e.to_string())
            .unwrap_or_else(|| "未知错误".into());
        log::log(tag, &format!("stage=keychain_get result=err email={} msg={}", email, detail));
    }
    r
}

fn keychain_delete(email: &str) {
    oauth::clear(email);
    for service in [KEYCHAIN_SERVICE, KEYCHAIN_SERVICE_OLD] {
        if let Ok(entry) = keyring::Entry::new(service, email) {
            let _ = entry.delete_credential();
        }
    }
}

/// 当前账号的本地存储根目录（<base>/<email>）。
fn current_root(state: &SharedState) -> Result<PathBuf, String> {
    let email = {
        let guard = lock_creds(state)?;
        guard.as_ref().map(|c| c.email.clone())
    };
    let settings = read_settings();
    let email = email
        .or_else(|| settings.as_ref().map(|s| s.active.clone()).filter(|e| !e.is_empty()))
        .ok_or("尚未登录，请先登录")?;
    let sp = settings.map(|s| s.store_path).unwrap_or_default();
    Ok(store::account_root(&sp, &email))
}

// ============================== IMAP 连接 ==============================

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
pub(crate) const IO_TIMEOUT: Duration = Duration::from_secs(30);

fn tcp_connect(host: &str, port: u16) -> Result<TcpStream, String> {
    let addrs: Vec<_> = format!("{}:{}", host, port)
        .to_socket_addrs()
        .map_err(|e| format!("无法解析服务器地址 {}：{}", host, e))?
        .collect();
    if addrs.is_empty() {
        return Err(format!("无法解析服务器地址 {}", host));
    }
    let mut last_err = String::new();
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT) {
            Ok(s) => {
                let _ = s.set_read_timeout(Some(IO_TIMEOUT));
                let _ = s.set_write_timeout(Some(IO_TIMEOUT));
                return Ok(s);
            }
            Err(e) => last_err = e.to_string(),
        }
    }
    Err(format!("无法连接服务器 {}:{}（{}）", host, port, last_err))
}

/// IMAP 143 端口是明文起步 + STARTTLS 升级（imap crate 的 conn 字段私有，
/// 拿不到内部 stream 设超时，所以按 RFC 手动做 greeting/STARTTLS 两步）。
fn imap_starttls(host: &str, tcp: TcpStream) -> Result<TlsStream<TcpStream>, String> {
    use std::io::BufRead;
    let mut reader = std::io::BufReader::new(
        tcp.try_clone().map_err(|e| format!("连接失败：{}", e))?,
    );
    let mut line = String::new();
    reader
        .read_line(&mut line)
        .map_err(|e| format!("读取 IMAP greeting 失败：{}", e))?;
    let lower = line.to_lowercase();
    if !lower.starts_with("* ok") && !lower.starts_with("* preauth") {
        return Err(format!("IMAP greeting 异常：{}", line.trim()));
    }
    (&tcp)
        .write_all(b"a1 STARTTLS\r\n")
        .map_err(|e| format!("发送 STARTTLS 失败：{}", e))?;
    line.clear();
    reader
        .read_line(&mut line)
        .map_err(|e| format!("读取 STARTTLS 响应失败：{}", e))?;
    if !line.to_lowercase().starts_with("a1 ok") {
        return Err("服务器拒绝 STARTTLS".into());
    }
    // 两行都已读完，缓冲区不会残留属于 TLS 的字节
    let tcp2 = reader.into_inner();
    let connector = native_tls::TlsConnector::new().map_err(|e| format!("TLS 初始化失败：{}", e))?;
    connector
        .connect(host, tcp2)
        .map_err(|e| format!("STARTTLS 后 TLS 握手失败：{}", e))
}

/// 单次 IMAP 连接尝试。返回 (错误信息, 是否认证失败)；每个阶段写日志（含耗时）。
fn imap_connect_once(creds: &Creds) -> Result<ImapSession, (String, bool)> {
    let t = Instant::now();
    let tcp = tcp_connect(&creds.imap_host, creds.imap_port).map_err(|e| {
        log::log("imap", &format!("stage=tcp_connect result=err elapsed_ms={} msg={}", t.elapsed().as_millis(), e));
        (e, false)
    })?;
    log::log("imap", &format!("stage=tcp_connect result=ok elapsed_ms={}", t.elapsed().as_millis()));

    let t = Instant::now();
    // 143 是明文起步 + STARTTLS；其他端口（993 等）直接隐式 TLS
    let tls = if creds.imap_port == 143 {
        match imap_starttls(&creds.imap_host, tcp) {
            Ok(tls) => {
                log::log("imap", &format!("stage=starttls result=ok elapsed_ms={}", t.elapsed().as_millis()));
                tls
            }
            Err(e) => {
                log::log("imap", &format!("stage=starttls result=err elapsed_ms={} msg={}", t.elapsed().as_millis(), e));
                return Err((e, false));
            }
        }
    } else {
        let connector = match native_tls::TlsConnector::new() {
            Ok(c) => c,
            Err(e) => {
                log::log("imap", &format!("stage=tls_handshake result=err elapsed_ms={} msg=TLS 初始化失败：{}", t.elapsed().as_millis(), e));
                return Err((format!("TLS 初始化失败：{}", e), false));
            }
        };
        match connector.connect(&creds.imap_host, tcp) {
            Ok(tls) => {
                log::log("imap", &format!("stage=tls_handshake result=ok elapsed_ms={}", t.elapsed().as_millis()));
                tls
            }
            Err(e) => {
                log::log("imap", &format!("stage=tls_handshake result=err elapsed_ms={} msg={}", t.elapsed().as_millis(), e));
                return Err((format!("TLS 握手失败：{}", e), false));
            }
        }
    };

    let t = Instant::now();
    let client = imap::Client::new(tls);
    let result = if let Some(authorization) = &creds.oauth {
        let token = authorization.access().map_err(|e| (e, true))?;
        let challenge = oauth::Xoauth2(format!("user={}\x01auth=Bearer {}\x01\x01", creds.email, token));
        client.authenticate("XOAUTH2", &challenge)
    } else {
        client.login(&creds.email, &creds.password)
    };
    match result {
        Ok(session) => {
            log::log("imap", &format!("stage=imap_login result=ok elapsed_ms={}", t.elapsed().as_millis()));
            Ok(session)
        }
        Err((e, _client)) => {
            use imap::error::Error as E;
            let (msg, auth) = match &e {
                E::No(_) | E::Bad(_) if creds.oauth.is_some() => ("认证失败：邮箱授权被拒绝，请确认账号和授权".to_string(), true),
                E::No(_) | E::Bad(_) => ("认证失败：邮箱地址或密码错误".to_string(), true),
                E::Io(_) | E::ConnectionLost | E::Tls(_) => (format!("网络错误：{}", e), false),
                _ => (format!("登录失败：{}", e), false),
            };
            log::log("imap", &format!("stage=imap_login result=err auth={} elapsed_ms={} msg={}", auth, t.elapsed().as_millis(), msg));
            Err((msg, auth))
        }
    }
}

/// 带重试的连接：TCP/TLS/IO/greeting 类错误最多尝试 3 次（1s、2s 退避）；
/// 认证失败（E::No/E::Bad）立即返回，让错误密码快速失败。
fn imap_connect(creds: &Creds) -> Result<ImapSession, String> {
    let mut last = String::new();
    for attempt in 1..=3u32 {
        match imap_connect_once(creds) {
            Ok(s) => return Ok(s),
            Err((msg, auth)) => {
                if auth {
                    return Err(msg);
                }
                log::log("imap", &format!("event=connect_retry attempt={} msg={}", attempt, msg));
                last = msg;
                if attempt < 3 {
                    std::thread::sleep(Duration::from_secs(attempt as u64));
                }
            }
        }
    }
    Err(last)
}

/// 对会话执行操作；网络类错误时自动重连并重试一次。
/// 断言当前账号仍是调用方开始时看到的那一个。
///
/// 账号在操作过程中被切换过时直接失败：绝不能把"写进旧账号目录的草稿"用新账号的
/// 会话发出去（那既是串号，也可能把邮件发到错误的发件人身份下）。
fn same_account(expected: &str, c: &Creds) -> MailResult<()> {
    if c.email == expected {
        Ok(())
    } else {
        Err(MailErr::new(format!(
            "操作期间账号已从 {} 切换为 {}，已中止以免串号",
            expected, c.email
        )))
    }
}

/// 取会话并执行一次 IMAP 操作。闭包同时拿到会话和**同一把锁下读出的凭据快照**，
/// 调用方应据此推导存储目录，避免"读到的账号"与"用到的会话/目录"分属不同账号。
fn with_session<T, F>(state: &SharedState, mut f: F) -> Result<T, String>
where
    F: FnMut(&mut ImapSession, &Creds) -> MailResult<T>,
{
    with_session_slot(state, &state.session, &mut f)
}

fn with_session_slot<T, F>(state: &SharedState, slot: &Mutex<Option<SessionSlot>>, mut f: F) -> Result<T, String>
where F: FnMut(&mut ImapSession, &Creds) -> MailResult<T>,
{
    // 锁序：先 session 再 creds
    let mut guard = slot.lock().map_err(|_| "内部错误：会话锁损坏")?;
    let creds = lock_creds(state)?.clone().ok_or("尚未登录，请先登录")?;
    let acct = creds.email.clone();

    // 会话从 guard 里取出，整个 f 期间 session 锁始终被本函数持有，
    // 因此"取出的那一瞬间是空的"这件事对外不可见。
    let mut session = match guard.take() {
        // 账号一致：复用现有会话
        Some(slot) if slot.account == acct => slot.session,
        // 账号对不上（期间切换过账号）→ 丢弃旧会话，绝不让 A 的会话配 B 的凭据
        Some(slot) => {
            let mut stale = slot.session;
            let _ = stale.logout();
            imap_connect(&creds)?
        }
        None => imap_connect(&creds)?,
    };

    let put = |g: &mut std::sync::MutexGuard<'_, Option<SessionSlot>>, s: ImapSession| {
        **g = Some(SessionSlot { account: acct.clone(), session: s });
    };

    match f(&mut session, &creds) {
        Ok(v) => {
            put(&mut guard, session);
            Ok(v)
        }
        Err(e) if e.retryable => {
            log::log("session", &format!("event=reconnect_retry msg={}", e.msg));
            drop(session);
            match imap_connect(&creds) {
                Ok(mut fresh) => {
                    let r = f(&mut fresh, &creds);
                    put(&mut guard, fresh);
                    r.map_err(|e2| e2.msg)
                }
                // 重连也失败：清空会话，下次调用会重新建立
                Err(_) => Err(e.msg),
            }
        }
        Err(e) => {
            put(&mut guard, session);
            Err(e.msg)
        }
    }
}

pub(crate) use agentmail_lib::folders::{folder_display_name, folder_kind};

pub(crate) fn list_folder_names(session: &mut ImapSession) -> MailResult<Vec<(String, String, Vec<String>)>> {
    let names = session.list(Some(""), Some("*")).map_err(MailErr::from)?;
    let mut out = Vec::new();
    for n in names.iter() {
        let attrs: Vec<String> = n
            .attributes()
            .iter()
            .map(|a| match a {
                imap::types::NameAttribute::Custom(s) => s.to_string(),
                imap::types::NameAttribute::NoSelect => "\\Noselect".to_string(),
                other => format!("{:?}", other),
            })
            .collect();
        if attrs.iter().any(|a| a.eq_ignore_ascii_case("\\noselect")) {
            continue;
        }
        let name = n.name().to_string();
        let kind = folder_kind(&attrs, &name).to_string();
        out.push((name, kind, attrs));
    }
    Ok(out)
}

pub(crate) fn find_folder_by_kind(
    session: &mut ImapSession,
    kind: &str,
) -> MailResult<Option<String>> {
    let list = list_folder_names(session)?;
    Ok(list.into_iter().find(|(_, k, _)| k == kind).map(|(n, _, _)| n))
}

// ============================== 邮件解析（服务器回退路径用） ==============================

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

// ============================== 命令实现 ==============================

fn do_login(
    state: &SharedState,
    email: String,
    password: String,
    imap_host: String,
    imap_port: u16,
    smtp_host: String,
    smtp_port: u16,
    remember: bool,
) -> Result<AccountInfo, String> {
    finish_login(state, Creds { email, password, oauth:None, imap_host, imap_port, smtp_host, smtp_port }, remember)
}

fn finish_login(state: &SharedState, creds: Creds, remember: bool) -> Result<AccountInfo, String> {
    let t0 = Instant::now();
    log::log("login", &format!(
        "stage=start imap={}:{} smtp={}:{}",
        creds.imap_host, creds.imap_port, creds.smtp_host, creds.smtp_port
    ));
    let session = imap_connect(&creds)?; // 各阶段日志在 imap_connect_once 内
    let mut password_saved = false;
    if remember {
        // Store tokens and passwords separately, then save only the provider identifier.
        let credential = match &creds.oauth {
            Some(authorization) => authorization.remember(),
            None => keychain_set(&creds.email, &creds.password),
        };
        match &credential {
            Ok(()) => log::log("login", "stage=keychain_set result=ok"),
            Err(e) => log::log("login", &format!("stage=keychain_set result=err msg={}", e)),
        }
        password_saved = credential.is_ok();
        if creds.oauth.is_none() || password_saved {
            let t = Instant::now();
            let mut s = read_settings().unwrap_or_default();
            // 保留该账号已有的签名设置
            let existing_sig = s
                .accounts
                .iter()
                .find(|a| a.email == creds.email)
                .map(|a| a.signature.clone())
                .unwrap_or_default();
            upsert_account(&mut s, AccountCfg {
                email: creds.email.clone(),
                imap_host: creds.imap_host.clone(),
                imap_port: creds.imap_port,
                smtp_host: creds.smtp_host.clone(),
                smtp_port: creds.smtp_port,
                signature: existing_sig,
                oauth_provider: creds.oauth.as_ref().map(|authorization| authorization.provider),
            });
            s.active = creds.email.clone();
            write_settings(&s)?;
            log::log("login", &format!("stage=write_settings result=ok elapsed_ms={}", t.elapsed().as_millis()));
        }
    }
    let info = account_info(&creds, password_saved);
    let t = Instant::now();
    let root = current_root_with(&info.email);
    store::ensure_dir_0700(&root)?;
    log::log("login", &format!("stage=store_init result=ok elapsed_ms={} root={}", t.elapsed().as_millis(), root.display()));
    swap_account(state, Some(creds), Some(session))?;
    log::log("login", &format!("stage=done result=ok total_ms={}", t0.elapsed().as_millis()));
    Ok(info)
}

fn current_root_with(email: &str) -> PathBuf {
    let sp = read_settings().map(|s| s.store_path).unwrap_or_default();
    store::account_root(&sp, email)
}

fn effective_store_base() -> String {
    read_settings()
        .map(|s| s.store_path)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| store::default_base_dir().to_string_lossy().to_string())
}

fn saved_credentials(account: &AccountCfg, tag: &str) -> Result<Creds, String> {
    if let Some(provider) = account.oauth_provider {
        let (imap, smtp) = oauth::hosts(provider)?;
        return Ok(Creds {
            email: account.email.clone(), password: String::new(),
            oauth: Some(oauth::Authorization::restore(provider, &account.email)?),
            imap_host: imap.into(), imap_port: 993, smtp_host: smtp.into(), smtp_port: 587,
        });
    }
    let password = keychain_get_logged(&account.email, tag).ok_or("没有已保存的密码，请手动登录")?;
    Ok(Creds {
        email: account.email.clone(), password, oauth:None, imap_host: account.imap_host.clone(),
        imap_port: account.imap_port, smtp_host: account.smtp_host.clone(), smtp_port: account.smtp_port,
    })
}

fn do_auto_login(state: &SharedState) -> Result<AccountInfo, String> {
    let s = read_settings().ok_or("没有已保存的账号信息")?;
    let acc = s.active_account().ok_or("没有已保存的活跃账号")?;
    log::log("login", &format!("event=auto_login email={} stage=begin", acc.email));
    let creds = saved_credentials(acc, "login")?;
    let root = store::account_root(&s.store_path, &acc.email);
    let session = if agentmail_lib::folders::read_folder_map(&root).is_empty() {
        Some(imap_connect(&creds)?)
    } else {
        None // Start from disk; the background sync reconnects.
    };
    store::ensure_dir_0700(&root)?;
    let info = account_info(&creds, true);
    swap_account(state, Some(creds), session)?;
    Ok(info)
}

/// 新会话连接成功后再替换活跃账号和会话。
fn do_switch_account_with(
    state: &SharedState,
    spath: &std::path::Path,
    email: String,
) -> Result<AccountInfo, String> {
    let from = {
        let guard = lock_creds(state)?;
        guard.as_ref().map(|c| c.email.clone()).unwrap_or_default()
    };
    let s = settings::read_settings_from(spath).ok_or("没有已保存的账号信息")?;
    let acc = s
        .accounts
        .iter()
        .find(|a| a.email == email)
        .cloned()
        .ok_or("该账号不在已保存列表中")?;
    let creds = saved_credentials(&acc, "account")?;
    match imap_connect(&creds) {
        Ok(session) => {
            // 成功后才更新 active
            let mut s2 = s;
            s2.active = acc.email.clone();
            settings::write_settings_to(spath, &s2)?;
            let root = current_root_with(&acc.email);
            store::ensure_dir_0700(&root)?;
            let info = account_info(&creds, true);
            swap_account(state, Some(creds), Some(session))?;
            log::log("account", &format!("event=switch_account from={} to={} result=ok", from, acc.email));
            Ok(info)
        }
        Err(e) => {
            log::log("account", &format!("event=switch_account from={} to={} result=err msg={}", from, acc.email, e));
            Err(e)
        }
    }
}

fn do_switch_account(state: &SharedState, email: String) -> Result<AccountInfo, String> {
    do_switch_account_with(state, &settings_path()?, email)
}

fn forget_session_authorization(state: &SharedState, email: &str) -> Result<bool, String> {
    let creds = lock_creds(state)?;
    let Some(account) = creds.as_ref().filter(|account| account.email == email) else { return Ok(false) };
    if let Some(authorization) = &account.oauth { authorization.forget(); }
    Ok(true)
}

fn do_remove_account(state: &SharedState, email: String) -> Result<(), String> {
    let mut s = read_settings().ok_or("没有已保存的账号信息")?;
    // 如果删的是当前登录账号，先登出（本地邮件文件保留）
    if forget_session_authorization(state, &email)? {
        clear_session_and_creds(state);
    }
    keychain_delete(&email);
    remove_account_from(&mut s, &email);
    write_settings(&s)?;
    log::log("account", &format!("event=remove_account email={} result=ok", email));
    Ok(())
}

/// 本地 index.json 的未读数（纯函数，可单测）。
pub(crate) fn count_unseen(entries: &[store::IndexEntry]) -> u32 {
    entries.iter().filter(|e| !e.seen).count() as u32
}

fn do_list_folders(state: &SharedState) -> Result<Vec<FolderInfo>, String> {
    let root = current_root(state).ok();
    if let Some(root) = &root {
        let records = agentmail_lib::folders::read_folder_map(root);
        if !records.is_empty() {
            let mut out: Vec<_> = records.into_iter().filter(|r| r.kind != "virtual").map(|record| {
                let index = read_index_cached(state, &root.join(&record.slug));
                FolderInfo {
                    name: record.name, display_name: record.display_name, kind: record.kind,
                    unread: count_unseen(&index), total: index.len() as u32,
                }
            }).collect();
            out.sort_by_key(|f| match f.kind.as_str() {
                "inbox" => 0, "sent" => 1, "drafts" => 2, "archive" => 3, "spam" => 4, "trash" => 5, _ => 6,
            });
            return Ok(out);
        }
    }
    with_session(state, |session, _creds| {
        let names = list_folder_names(session)?;
        let mut out = Vec::new();
        for (name, kind, _attrs) in names {
            if kind == "virtual" {
                continue; // Coremail 聚合虚拟文件夹不展示
            }
            let total = match session.status(&name, "(MESSAGES)") {
                Ok(mb) => mb.exists,
                Err(_) => 0,
            };
            // 未读数以本地 index.json 为准；尚无本地索引（未同步过）时回退服务器 STATUS
            let unread = match &root {
                Some(r) => {
                    let slug = sync::slug_for_folder(r, &name);
                    let dir = store::folder_dir(r, &slug);
                    if dir.join("index.json").exists() {
                        count_unseen(&store::read_index(&dir))
                    } else {
                        session
                            .status(&name, "(UNSEEN)")
                            .map(|mb| mb.unseen.unwrap_or(0))
                            .unwrap_or(0)
                    }
                }
                None => session
                    .status(&name, "(UNSEEN)")
                    .map(|mb| mb.unseen.unwrap_or(0))
                    .unwrap_or(0),
            };
            out.push(FolderInfo {
                display_name: folder_display_name(&kind, &name),
                name,
                kind,
                unread,
                total,
            });
        }
        let order = |k: &str| match k {
            "inbox" => 0,
            "sent" => 1,
            "drafts" => 2,
            "archive" => 3,
            "spam" => 4,
            "trash" => 5,
            _ => 6,
        };
        out.sort_by_key(|f| order(&f.kind));
        Ok(out)
    })
}

fn do_sync(state: &SharedState, report: &dyn Fn(sync::SyncProgress)) -> Result<sync::SyncOutcome, String> {
    log::log("sync", "event=start");
    let t0 = Instant::now();
    // 存储目录必须在闭包内、用 with_session 给出的那份 creds 推导：
    // 在闭包外先算 root，就可能出现"凭据已是 B、目录却是 A 的"跨账号写入
    let result = with_session(state, |session, creds| {
        let root = current_root_with(&creds.email);
        store::ensure_dir_0700(&root).map_err(MailErr::new)?;
        let _index = state.index_updates.lock().map_err(|_| MailErr::new("本地索引锁不可用"))?;
        sync::sync_account_in_session(session, creds, &root, report)
    });
    match &result {
        Ok(o) => log::log("sync", &format!(
            "event=done result=ok new={} outbox_sent={} outbox_failed={} total_ms={}",
            o.new_messages, o.outbox_sent, o.outbox_failed, t0.elapsed().as_millis()
        )),
        Err(e) => {
            log::log("sync", &format!("event=done result=err total_ms={} msg={}", t0.elapsed().as_millis(), e));
            // 失败路径也要发 sync 事件（ok=false）。
            // 早前只有 sync_account_in_session 走完才发，连接失败/文件夹列举失败时
            // agent 盯着 `events --follow` 等同步结果会一直等下去。
            if let Ok(root) = current_root(state) {
                events::emit(
                    &root,
                    serde_json::json!({
                        "event": "sync", "ok": false, "error": e,
                        "duration_ms": t0.elapsed().as_millis() as u64,
                    }),
                );
            }
        }
    }
    result
}

/// 未读过滤 + 分页（先过滤再 offset/limit，保证每页满页）。可单测。
pub(crate) fn page_entries(
    entries: &[store::IndexEntry],
    unread_only: bool,
    offset: usize,
    limit: usize,
) -> Vec<store::IndexEntry> {
    entries
        .iter()
        .filter(|e| !unread_only || !e.seen)
        .skip(offset)
        .take(limit)
        .cloned()
        .collect()
}

/// 从本地 index.json 读取列表（不访问服务器）。
/// 列表行摘要懒回填：旧 index.json 没有 snippet 字段，读正文首行补齐一次，
/// 写回索引后命中 mtime 缓存，不再重复读文件。返回是否有改动。
fn backfill_snippets(dir: &std::path::Path, entries: &mut Vec<store::IndexEntry>) -> bool {
    let mut changed = false;
    for e in entries.iter_mut() {
        if !e.snippet.is_empty() {
            continue;
        }
        let path = dir.join(&e.file);
        if let Ok(text) = fs::read_to_string(&path) {
            let body = match text.find("\n\n") {
                Some(i) => &text[i + 2..],
                None => text.as_str(),
            };
            let snippet = store::row_snippet(body);
            if !snippet.is_empty() {
                e.snippet = snippet;
                changed = true;
            }
        }
    }
    if changed {
        let _ = store::write_index(dir, entries);
    }
    changed
}

fn do_fetch_messages(
    state: &SharedState,
    folder: String,
    offset: u32,
    limit: u32,
    unread_only: bool,
) -> Result<Vec<MessageMeta>, String> {
    let root = current_root(state)?;
    let slug = sync::slug_for_folder(&root, &folder);
    let dir = store::folder_dir(&root, &slug);
    let idx = read_index_cached(state, &dir);
    let mut entries = idx.as_ref().clone();
    backfill_snippets(&dir, &mut entries);
    let out = page_entries(&entries, unread_only, offset as usize, limit.min(50).max(1) as usize)
        .iter()
        .map(|e| MessageMeta {
            uid: e.uid,
            from_name: e.from_name.clone(),
            from_email: e.from_email.clone(),
            subject: e.subject.clone(),
            date_unix: e.date_unix,
            seen: e.seen,
            flagged: e.flagged,
            has_attachments: e.has_attachments,
            snippet: e.snippet.clone(),
        })
        .collect();
    Ok(out)
}

fn note_seen(root: &std::path::Path, folder: &str, uid: u32) -> Result<(), String> {
    let path = agentmail_lib::folders::seen_intent_path(root, folder, uid);
    store::write_file_0600(&path, b"")
}

fn update_local_flag(root: &std::path::Path, folder: &str, uid: u32, seen: Option<bool>, flagged: Option<bool>) {
    let slug = sync::slug_for_folder(root, folder);
    let dir = store::folder_dir(root, &slug);
    let mut idx = store::read_index(&dir);
    let mut changed = false;
    for e in idx.iter_mut() {
        if e.uid == uid {
            if let Some(s) = seen {
                e.seen = s;
                // 本地标已读 → 置待回推标记，下一轮同步补写服务器（见 IndexEntry::seen_pending）
                e.seen_pending = s;
            }
            if let Some(f) = flagged {
                e.flagged = f;
            }
            changed = true;
        }
    }
    if changed {
        let _ = store::write_index(&dir, &idx);
    }
}

fn remove_local_message(root: &std::path::Path, folder: &str, uid: u32) {
    let slug = sync::slug_for_folder(root, folder);
    let dir = store::folder_dir(root, &slug);
    let mut idx = store::read_index(&dir);
    let mut removed_file = None;
    idx.retain(|e| {
        if e.uid == uid {
            removed_file = Some(e.file.clone());
            false
        } else {
            true
        }
    });
    if let Some(f) = removed_file {
        store::remove_message_files(&dir, &f);
        let _ = store::write_index(&dir, &idx);
    }
}

/// 本地正文立即返回；旧 HTML 缓存由前端异步请求补齐。
fn do_fetch_message(state: &SharedState, folder: String, uid: u32, refresh_html: bool) -> Result<MessageFull, String> {
    let root = current_root(state)?;
    fetch_message_at(state, &root, folder, uid, refresh_html)
}

fn fetch_message_at(state: &SharedState, root: &std::path::Path, folder: String, uid: u32, refresh_html: bool) -> Result<MessageFull, String> {
    let slug = sync::slug_for_folder(root, &folder);
    let dir = store::folder_dir(root, &slug);
    let idx = store::read_index(&dir);
    if let Some(entry) = idx.iter().find(|e| e.uid == uid) {
        let full_text = fs::read_to_string(dir.join(&entry.file)).ok();
        if let Some(text) = full_text {
            let (head, body) = match text.find("\n\n") {
                Some(i) => (&text[..i], text[i + 2..].to_string()),
                None => ("", text),
            };
            let mut to = String::new();
            let mut cc = String::new();
            let mut message_id = String::new();
            let mut references: Vec<String> = Vec::new();
            for line in head.lines() {
                if let Some(v) = line.strip_prefix("To: ") {
                    to = v.trim().to_string();
                } else if let Some(v) = line.strip_prefix("Cc: ") {
                    cc = v.trim().to_string();
                } else if let Some(v) = line.strip_prefix("Message-ID: ") {
                    message_id = v.trim().to_string();
                } else if let Some(v) = line.strip_prefix("References: ") {
                    references = v.split_whitespace().map(|s| s.to_string()).collect();
                }
            }
            // Queue Seen for sync rather than waiting on the network before rendering.
            if !entry.seen {
                // A read remains responsive while sync holds the index. Persist intent separately.
                note_seen(root, &folder, uid)?;
                if let Ok(_index) = state.index_updates.try_lock() {
                    update_local_flag(root, &folder, uid, Some(true), None);
                }
            }
            let cached_html = store::read_message_html(&dir, &entry.file);
            let html_pending = cached_html.is_none();
            let body_html = if let Some(html) = cached_html {
                if html.trim().is_empty() {
                    html_escape(&body).replace('\n', "<br>")
                } else {
                    html
                }
            } else {
                if refresh_html {
                    let full = fetch_remote_message(state, &root, &folder, uid)?;
                    if !full.body_html.trim().is_empty() || !full.body_text.trim().is_empty() || body.trim().is_empty() {
                        store::write_message_html(&dir, &entry.file, &full.body_html)?;
                        return Ok(full);
                    }
                }
                html_escape(&body).replace('\n', "<br>")
            };
            return Ok(MessageFull {
                uid,
                from_name: entry.from_name.clone(),
                from_email: entry.from_email.clone(),
                to,
                cc,
                subject: entry.subject.clone(),
                date_unix: entry.date_unix,
                seen: true,
                flagged: entry.flagged,
                message_id,
                references,
                body_html,
                body_text: body,
                html_pending,
                attachments: entry
                    .attachments
                    .iter()
                    .map(|a| AttachmentMeta {
                        part: a.part.clone(),
                        filename: a.filename.clone(),
                        mime: a.mime.clone(),
                        size: a.size,
                    })
                    .collect(),
            });
        }
    }
    let full = fetch_remote_message(state, &root, &folder, uid)?;
    update_local_flag(&root, &folder, uid, Some(true), None);
    Ok(full)
}

fn fetch_remote_message(
    state: &SharedState,
    root: &std::path::Path,
    folder: &str,
    uid: u32,
) -> Result<MessageFull, String> {
    with_session_slot(state, &state.reader_session, |session, creds| {
        // Reject a response if the account changed after the local root was captured.
        if current_root_with(&creds.email) != root {
            return Err(MailErr::new("读取期间账号已切换，请重新打开邮件"));
        }
        session.select(folder).map_err(MailErr::from)?;
        let (meta, plan, flagged) = sync::read_message_plan(session, uid)?;
        let (body_text, body_html) = sync::read_message_bodies(session, uid, &plan)?;
        let parsed = MessageFull {
            uid, from_name: meta.from_name, from_email: meta.from_email,
            to: meta.to, cc: meta.cc, subject: meta.subject, date_unix: meta.date_unix,
            seen: true, flagged, message_id: meta.message_id, references: meta.references,
            body_text, body_html, html_pending: false,
            attachments: plan.attachments.into_iter().map(|a| AttachmentMeta {
                part: a.part, filename: a.filename, mime: a.mime, size: a.size,
            }).collect(),
        };
        let _ = session.uid_store(uid.to_string(), "+FLAGS.SILENT (\\Seen)");
        Ok(parsed)
    })
}

fn do_set_flag(
    state: &SharedState,
    folder: String,
    uid: u32,
    flag: String,
    value: bool,
) -> Result<(), String> {
    let flag_name = match flag.as_str() {
        "Seen" => "\\Seen",
        "Flagged" => "\\Flagged",
        _ => return Err("不支持的标记类型".into()),
    };
    with_session(state, |session, creds| {
        session.select(&folder).map_err(MailErr::from)?;
        let op = if value { "+" } else { "-" };
        let query = format!("{}FLAGS.SILENT ({})", op, flag_name);
        session.uid_store(uid.to_string(), query).map_err(MailErr::from)?;
        let root = current_root_with(&creds.email);
        match flag.as_str() {
            "Seen" => {
                if !value {
                    let _ = fs::remove_file(agentmail_lib::folders::seen_intent_path(&root, &folder, uid));
                    let _ = fs::remove_file(agentmail_lib::folders::seen_intent_dir(&root, &folder).join(uid.to_string()));
                }
                update_local_flag(&root, &folder, uid, Some(value), None);
            }
            "Flagged" => update_local_flag(&root, &folder, uid, None, Some(value)),
            _ => {}
        }
        Ok(())
    })
}

fn do_move_message(
    state: &SharedState,
    folder: String,
    uid: u32,
    target_folder: String,
) -> Result<(), String> {
    with_session(state, |session, creds| {
        let root = current_root_with(&creds.email);
        let caps = session.capabilities().map_err(MailErr::from)?;
        let scoped_delete = caps.has_str("UIDPLUS") || caps.has_str("IMAP4REV2");
        let native_move = caps.has_str("MOVE") || caps.has_str("IMAP4REV2");
        if target_folder == folder { return Ok(()); }
        session.select(&folder).map_err(MailErr::from)?;
        if target_folder == "__EXPUNGE__" {
            if !scoped_delete {
                return Err(MailErr::new("服务器不支持按邮件永久删除"));
            }
        } else if native_move {
            session.uid_mv(uid.to_string(), &target_folder)
                .map_err(|e| MailErr::new(format!("邮件移动失败，请刷新核对：{}", e)))?;
            remove_local_message(&root, &folder, uid);
            return Ok(());
        } else if scoped_delete {
            session.uid_copy(uid.to_string(), &target_folder)
                .map_err(|e| MailErr::new(format!("邮件复制失败，请刷新核对：{}", e)))?;
        } else {
            return Err(MailErr::new("服务器不支持安全移动邮件"));
        }
        scoped_delete_message(session, uid)
            .map_err(|e| MailErr::new(format!("删除操作未完成，请刷新核对：{}", e.msg)))?;
        remove_local_message(&root, &folder, uid);
        Ok(())
    })?;
    Ok(())
}

fn scoped_delete_message<T: Read + Write>(session: &mut Session<T>, uid: u32) -> MailResult<()> {
    session.uid_store(uid.to_string(), "+FLAGS.SILENT (\\Deleted)").map_err(MailErr::from)?;
    session.uid_expunge(uid.to_string()).map_err(MailErr::from)?;
    Ok(())
}

fn guess_mime(name: &str) -> lettre::message::header::ContentType {
    let ext = name.rsplit('.').next().unwrap_or("").to_lowercase();
    let mime = match ext.as_str() {
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "txt" | "md" => "text/plain",
        "doc" | "docx" => "application/msword",
        "xls" | "xlsx" => "application/vnd.ms-excel",
        "ppt" | "pptx" => "application/vnd.ms-powerpoint",
        _ => "application/octet-stream",
    };
    lettre::message::header::ContentType::parse(mime)
        .unwrap_or_else(|_| lettre::message::header::ContentType::parse("application/octet-stream").unwrap())
}

/// MIME 结构：无附件且无 HTML → 单段 text/plain；仅 HTML → multipart/alternative；
/// 有附件 → multipart/mixed 包裹（alternative 或纯文本段）+ 附件段。
pub(crate) fn build_rfc822(
    from_email: &str,
    to: &str,
    cc: &str,
    subject: &str,
    body_text: &str,
    body_html: Option<&str>,
    atts: &[(String, Vec<u8>)],
) -> Result<lettre::Message, String> {
    let from: lettre::message::Mailbox = from_email
        .parse()
        .map_err(|_| "发件人地址无效".to_string())?;
    let mut builder = lettre::Message::builder().from(from).subject(subject);
    let mut any_to = false;
    for addr in to.split(|c| c == ',' || c == ';' || c == '，' || c == '；') {
        let addr = addr.trim();
        if addr.is_empty() {
            continue;
        }
        let mb: lettre::message::Mailbox = addr
            .parse()
            .map_err(|_| format!("收件人地址无效：{}", addr))?;
        builder = builder.to(mb);
        any_to = true;
    }
    let _ = any_to; // 草稿允许无收件人；发信侧在 do_send_message 校验
    for addr in cc.split(|c| c == ',' || c == ';' || c == '，' || c == '；') {
        let addr = addr.trim();
        if addr.is_empty() {
            continue;
        }
        let mb: lettre::message::Mailbox = addr
            .parse()
            .map_err(|_| format!("抄送地址无效：{}", addr))?;
        builder = builder.cc(mb);
    }
    let log_err = |e: lettre::error::Error| {
        crate::log::log("send", &format!("event=build result=err msg={}", e));
        format!("构建邮件失败：{}", e)
    };
    if atts.is_empty() {
        match body_html {
            Some(html) => builder
                .multipart(lettre::message::MultiPart::alternative_plain_html(
                    body_text.to_string(),
                    html.to_string(),
                ))
                .map_err(log_err),
            None => builder
                .header(lettre::message::header::ContentType::TEXT_PLAIN)
                .body(body_text.to_string())
                .map_err(log_err),
        }
    } else {
        let mut mp = match body_html {
            Some(html) => lettre::message::MultiPart::mixed()
                .multipart(lettre::message::MultiPart::alternative_plain_html(
                    body_text.to_string(),
                    html.to_string(),
                )),
            None => lettre::message::MultiPart::mixed()
                .singlepart(lettre::message::SinglePart::plain(body_text.to_string())),
        };
        for (name, bytes) in atts {
            mp = mp.singlepart(
                lettre::message::Attachment::new(name.clone()).body(bytes.clone(), guess_mime(name)),
            );
        }
        builder.multipart(mp).map_err(log_err)
    }
}

#[derive(Serialize, Deserialize)]
struct AttachmentInput {
    name: String,
    data_base64: String,
}

fn decode_attachments(inputs: &[AttachmentInput]) -> Result<Vec<(String, Vec<u8>)>, String> {
    let mut out = Vec::new();
    for a in inputs {
        let bytes = mail_parser::decoders::base64::base64_decode(a.data_base64.as_bytes())
            .ok_or_else(|| {
                crate::log::log("send", &format!("event=attach_decode result=err name={}", a.name));
                format!("附件解码失败：{}", a.name)
            })?;
        out.push((a.name.clone(), bytes));
    }
    Ok(out)
}

/// 发信：先写 outbox 落盘（附件字节写到 outbox/<id>.att/），再尝试投递；失败保留队列条目由后台重试。
#[allow(clippy::too_many_arguments)]
fn do_send_message(
    state: &SharedState,
    to: String,
    cc: String,
    subject: String,
    body_text: String,
    body_html: String,
    in_reply_to: String,
    references: Vec<String>,
    attachments: Vec<AttachmentInput>,
    request_id: Option<String>,
) -> Result<SendOutcome, String> {
    let creds = {
        let guard = lock_creds(state)?;
        guard.clone().ok_or("尚未登录，请先登录")?
    };
    if !to.trim().is_empty() && store::parse_address_list(&to).is_empty() {
        return Err("请填写有效的收件人地址".into());
    }
    let root = current_root_with(&creds.email);
    let id = request_id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    if !approval::is_valid_entry_id(&id) { return Err("发件提交标识无效".into()); }
    {
        let _guard = store::lock_outbox(&root)?;
        if let Some(existing) = store::outbox_get(&root, &id) {
            return Ok(SendOutcome { queued: !existing.completed, error: existing.last_error });
        }
        let atts = decode_attachments(&attachments)?;
        build_rfc822(&creds.email, &to, &cc, &subject, &body_text,
            if body_html.is_empty() { None } else { Some(&body_html) }, &atts)?;
        let att_metas = store::outbox_write_attachments(&root, &id, &atts)?;
        let entry = store::OutboxEntry {
            id: id.clone(), to, cc, subject, body_text,
            created: chrono::Local::now().timestamp(),
            message_id: format!("<{}@agentmail.local>", id),
            attachments: att_metas, in_reply_to, references, body_html, ..Default::default()
        };
        store::outbox_write(&root, &entry)?;
    }
    let acct = creds.email.clone();
    let res = with_session(state, |session, c| {
        same_account(&acct, c)?;
        sync::try_send_entry(session, c, &root, &id, false)
    });
    match res {
        Ok(_) => Ok(SendOutcome { queued: false, error: String::new() }),
        Err(e) => {
            store::outbox_mark_failed(&root, &id, &e);
            Ok(SendOutcome { queued: true, error: e })
        }
    }
}

/// 保存草稿：带 cc/html/附件；replace_uid 存在时先删除旧草稿（服务器 + 本地索引）。
/// draft_id 作为草稿的 Message-ID，用于回查服务器分配的 UID（返回 0 表示未知）。
#[allow(clippy::too_many_arguments)]
fn do_save_draft(
    state: &SharedState,
    to: String,
    cc: String,
    subject: String,
    body_text: String,
    body_html: String,
    attachments: Vec<AttachmentInput>,
    replace_uid: Option<u32>,
    draft_id: String,
) -> Result<u32, String> {
    let creds = {
        let guard = lock_creds(state)?;
        guard.clone().ok_or("尚未登录，请先登录")?
    };
    let atts = decode_attachments(&attachments)?;
    let html = if body_html.is_empty() { None } else { Some(body_html.as_str()) };
    let message = build_rfc822(&creds.email, &to, &cc, &subject, &body_text, html, &atts)
        .map_err(|e| format!("构建草稿失败：{}", e))?;
    let draft_msg_id = format!("<draft-{}@agentmail.local>", sync::sanitize_header_value(&draft_id));
    let mut raw = format!("Message-ID: {}\r\n", draft_msg_id).into_bytes();
    raw.extend_from_slice(&message.formatted());

    let root = current_root(state)?;
    with_session(state, |session, current| {
        same_account(&creds.email, current)?;
        let drafts = find_folder_by_kind(session, "drafts")?
            .ok_or_else(|| MailErr::new("未找到草稿箱文件夹"))?;
        session.select(&drafts).map_err(MailErr::from)?;
        // 先写新草稿、再删旧草稿。
        // 反过来的话 append 一旦失败（断网/配额/服务器拒收），旧草稿已经被 expunge 掉，
        // 用户 10 秒自动保存的内容直接蒸发。
        session
            .append_with_flags(&drafts, &raw, &[imap::types::Flag::Draft, imap::types::Flag::Seen])
            .map_err(|e| MailErr::new(format!("服务器草稿保存未确认：{}", e)))?;
        // 回查新草稿 UID
        let uid = session
            .uid_search(format!("HEADER Message-ID \"{}\"", draft_msg_id))
            .ok()
            .and_then(|s| s.into_iter().max())
            .unwrap_or(0);
        // 替换旧草稿：服务器删除 + 本地移除（放在 append 之后，保证新草稿已落盘）
        if let Some(old_uid) = replace_uid {
            if old_uid > 0 && uid > 0 && old_uid != uid {
                let caps = session.capabilities().map_err(MailErr::from)?;
                if caps.has_str("UIDPLUS") || caps.has_str("IMAP4REV2") {
                    scoped_delete_message(session, old_uid)?;
                    remove_local_message(&root, &drafts, old_uid);
                }
            }
        }
        Ok(uid)
    })
}

fn tls_greeting(host: &str, port: u16) -> Result<String, String> {
    use std::io::BufRead;
    let tcp = tcp_connect(host, port)?;
    let connector = native_tls::TlsConnector::new().map_err(|e| format!("TLS 初始化失败：{e}"))?;
    let tls = connector.connect(host, tcp).map_err(|e| format!("TLS 握手失败：{e}"))?;
    let mut reader = std::io::BufReader::new(tls.take(4096));
    let mut line = String::new();
    reader.read_line(&mut line).map_err(|e| format!("读取服务器响应失败：{e}"))?;
    Ok(line)
}

fn imap_probe(host: &str, port: u16) -> Result<(), String> {
    // 143 是明文起步 + STARTTLS，隐式 TLS 探测会误判不可达
    if port == 143 {
        let tcp = tcp_connect(host, port)?;
        return imap_starttls(host, tcp).map(|_| ());
    }
    let greeting = tls_greeting(host, port)?;
    let mut tokens = greeting.split_ascii_whitespace();
    if tokens.next() == Some("*") && tokens.next().is_some_and(|state|
        state.eq_ignore_ascii_case("OK") || state.eq_ignore_ascii_case("PREAUTH")
    ) {
        return Ok(());
    }
    Err("TLS 握手完成，但没有收到有效的 IMAP 问候".into())
}

fn smtp_probe(host: &str, port: u16) -> Result<(), String> {
    if matches!(port, 25 | 587) { return starttls_probe_ok(host, port); }
    let greeting = tls_greeting(host, port)?;
    if greeting.as_bytes().get(..4).is_some_and(|prefix| matches!(prefix, b"220 " | b"220-")) {
        return Ok(());
    }
    Err("TLS 握手完成，但没有收到有效的 SMTP 问候".into())
}

/// STARTTLS 探测：读 banner → EHLO → STARTTLS → 再做 TLS 握手。
/// 逐行读 SMTP 状态行，多行回复读到 "CODE " 结尾的末行。
fn starttls_probe_ok(host: &str, port: u16) -> Result<(), String> {
    use std::io::BufRead;
    let tcp = tcp_connect(host, port)?;
    let mut reader = std::io::BufReader::new(
        tcp.try_clone().map_err(|e| format!("连接失败：{}", e))?,
    );
    let mut line = String::new();
    let mut read_code = |reader: &mut std::io::BufReader<TcpStream>| -> Result<u16, String> {
        loop {
            line.clear();
            let n = reader
                .read_line(&mut line)
                .map_err(|e| format!("读取服务器响应失败：{}", e))?;
            if n == 0 {
                return Err("服务器关闭了连接".into());
            }
            let b = line.as_bytes();
            if b.len() >= 4 && b[0].is_ascii_digit() && b[3] == b' ' {
                return Ok(line[..3].parse().unwrap_or(0));
            }
        }
    };
    if read_code(&mut reader)? != 220 {
        return Err("SMTP 服务未就绪（banner 非 220）".into());
    }
    (&tcp)
        .write_all(b"EHLO agentmail.local\r\n")
        .map_err(|e| format!("发送 EHLO 失败：{}", e))?;
    if read_code(&mut reader)? != 250 {
        return Err("EHLO 被拒绝".into());
    }
    (&tcp)
        .write_all(b"STARTTLS\r\n")
        .map_err(|e| format!("发送 STARTTLS 失败：{}", e))?;
    if read_code(&mut reader)? != 220 {
        return Err("服务器不支持 STARTTLS".into());
    }
    // EHLO 多行回复与 220 都已按行读完，缓冲区不会有属于 TLS 的字节
    let tcp2 = reader.into_inner();
    let connector = native_tls::TlsConnector::new().map_err(|e| format!("TLS 初始化失败：{}", e))?;
    let _ = connector
        .connect(host, tcp2)
        .map_err(|e| format!("STARTTLS 后 TLS 握手失败：{}", e))?;
    Ok(())
}

fn do_test_servers(
    imap_host: String,
    imap_port: u16,
    smtp_host: String,
    smtp_port: u16,
) -> ServerTestResult {
    let (imap_res, smtp_res) = std::thread::scope(|scope| {
        let imap = scope.spawn(|| imap_probe(&imap_host, imap_port));
        let smtp_res = smtp_probe(&smtp_host, smtp_port);
        (imap.join().unwrap_or_else(|_| Err("IMAP 测试未完成".into())), smtp_res)
    });
    ServerTestResult {
        imap_ok: imap_res.is_ok(),
        imap_error: imap_res.err().unwrap_or_default(),
        smtp_ok: smtp_res.is_ok(),
        smtp_error: smtp_res.err().unwrap_or_default(),
    }
}

/// 附件按需下载：只取单个 MIME section（BODY.PEEK[<part>] + [<part>.MIME] 取编码）。
/// part 为 "idx:<n>" 时走整封邮件回退（旧数据或未同步邮件）。
fn read_attachment_data(
    state: &SharedState,
    folder: String,
    uid: u32,
    part: String,
 ) -> Result<Vec<u8>, String> {
    if let Some(idx_str) = part.strip_prefix("idx:") {
        let n: usize = idx_str.parse().map_err(|_| "附件标识无效".to_string())?;
        let raw: Vec<u8> = with_session(state, |session, _creds| {
            session.select(&folder).map_err(MailErr::from)?;
            let fetches = session
                .uid_fetch(uid.to_string(), "(UID BODY.PEEK[])")
                .map_err(MailErr::from)?;
            let f = fetches.first().ok_or_else(|| MailErr::new("邮件不存在或已被删除"))?;
            let raw = f.body().ok_or_else(|| MailErr::new("无法读取邮件内容"))?;
            Ok(raw.to_vec())
        })?;
        let msg = mail_parser::MessageParser::default()
            .parse(&raw)
            .ok_or("无法解析邮件")?;
        let part_ref = msg.attachments().nth(n).ok_or("附件不存在")?;
        Ok(part_ref.contents().to_vec())
    } else {
        let path_parts: Vec<u32> = part
            .split('.')
            .filter_map(|s| s.parse().ok())
            .collect();
        if path_parts.is_empty() {
            return Err("附件标识无效".into());
        }
        with_session(state, |session, _creds| {
            session.select(&folder).map_err(MailErr::from)?;
            let query = format!("(UID BODY.PEEK[{p}] BODY.PEEK[{p}.MIME])", p = part);
            let fetches = session
                .uid_fetch(uid.to_string(), query)
                .map_err(MailErr::from)?;
            let f = fetches.first().ok_or_else(|| MailErr::new("邮件不存在或已被删除"))?;
            let sp = imap_proto::types::SectionPath::Part(path_parts.clone(), None);
            let raw = f
                .section(&sp)
                .ok_or_else(|| MailErr::new("附件内容不存在"))?;
            let sp_mime = imap_proto::types::SectionPath::Part(
                path_parts.clone(),
                Some(imap_proto::types::MessageSection::Mime),
            );
            let encoding = f
                .section(&sp_mime)
                .map(|m| {
                    let text = String::from_utf8_lossy(m).to_lowercase();
                    text.lines()
                        .find(|l| l.starts_with("content-transfer-encoding:"))
                        .map(|l| l.split(':').nth(1).unwrap_or("").trim().to_string())
                        .unwrap_or_else(|| "7bit".into())
                })
                .unwrap_or_else(|| "7bit".into());
            Ok(sync::decode_transfer(raw, &encoding))
        })
    }
}

fn do_download_attachment(
    state: &SharedState, folder: String, uid: u32, part: String, filename: String,
) -> Result<String, String> {
    let data = read_attachment_data(state, folder, uid, part)?;

    let safe_name = attachment_safe_name(&filename);
    let dir = dirs::download_dir().ok_or("无法定位下载目录")?;
    let path = save_attachment_file(&dir, &safe_name, &data)?;
    let canonical = simplified_canonical(&path)?;
    state.downloaded_files.lock().map_err(|_| "内部错误：附件状态锁损坏")?.insert(canonical.clone());
    Ok(canonical.to_string_lossy().to_string())
}

/// Windows 的 fs::canonicalize 返回带 \\?\ 前缀的 verbatim 路径，explorer 与界面展示都
/// 处理不了；对普通盘符路径剥掉前缀（UNC 路径保留原样）。下载登记与打开校验必须使用
/// 同一个规范化函数，否则前后两次 canonicalize 结果对不上，合法附件会被误判越界。
fn simplified_canonical(path: &std::path::Path) -> Result<PathBuf, String> {
    let c = fs::canonicalize(path).map_err(|e| format!("读取附件路径失败：{}", e))?;
    #[cfg(windows)]
    {
        let s = c.to_string_lossy();
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            if !rest.starts_with(r"UNC\") {
                return Ok(PathBuf::from(rest));
            }
        }
    }
    Ok(c)
}

fn attachment_safe_name(filename: &str) -> String {
    let name: String = filename.chars()
        .map(|c| if c == '/' || c == '\\' || c.is_control() { '_' } else { c })
        .collect();
    let name = name.trim().trim_start_matches('.').trim();
    if name.is_empty() { "attachment".into() } else { name.to_string() }
}

fn save_attachment_file(dir: &std::path::Path, name: &str, data: &[u8]) -> Result<PathBuf, String> {
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    for n in 0..10000 {
        let path = dir.join(if n == 0 { name.to_string() } else { format!("{} ({}){}", stem, n, ext) });
        match fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut file) => {
                if let Err(e) = file.write_all(data) {
                    let _ = fs::remove_file(&path);
                    return Err(format!("保存附件失败：{}", e));
                }
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("保存附件失败：{}", e)),
        }
    }
    Err("同名附件过多，请整理下载目录".into())
}

fn checked_downloaded_path(state: &SharedState, path: &str) -> Result<PathBuf, String> {
    let requested = PathBuf::from(path);
    let metadata = fs::symlink_metadata(&requested).map_err(|_| "附件已移动或删除，请重新下载")?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err("无法打开该附件路径".into());
    }
    let canonical = simplified_canonical(&requested).map_err(|_| "无法读取附件路径".to_string())?;
    if canonical != requested || !state.downloaded_files.lock()
        .map_err(|_| "内部错误：附件状态锁损坏")?.contains(&canonical) {
        return Err("只能打开本次运行中下载的附件".into());
    }
    Ok(canonical)
}

fn attachment_can_open(path: &std::path::Path) -> bool {
    matches!(path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase().as_str(),
        "pdf" | "txt" | "csv" | "rtf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx"
        | "odt" | "ods" | "odp" | "png" | "jpg" | "jpeg" | "gif" | "webp" | "heic" | "tif" | "tiff"
        | "mp3" | "mp4" | "m4a" | "mov" | "wav")
}

#[tauri::command]
fn downloaded_attachment_exists(state: tauri::State<'_, SharedState>, path: String) -> bool {
    checked_downloaded_path(&state, &path).is_ok()
}


fn do_retry_outbox(state: &SharedState, id: String, confirmed_unknown: bool) -> Result<(), String> {
    let creds = {
        let guard = lock_creds(state)?;
        guard.clone().ok_or("尚未登录，请先登录")?
    };
    let root = current_root_with(&creds.email);
    let mut confirmed_unknown = confirmed_unknown;
    with_session(state, |session, c| {
        same_account(&creds.email, c)?;
        if store::outbox_get(&root, &id).is_none() {
            return Err(MailErr::new("该邮件不在发件队列中"));
        }
        sync::try_send_entry(session, c, &root, &id, std::mem::take(&mut confirmed_unknown)).map(|_| ())
    }).inspect_err(|e| store::outbox_mark_failed(&root, &id, e))
}

fn do_open_store_dir(state: &SharedState) -> Result<(), String> {
    let root = current_root(state)?;
    store::ensure_dir_0700(&root)?;
    open_in_file_manager(&root, false)
}

/// 用系统文件管理器打开路径；reveal=true 时定位并选中文件而不是打开它。
/// explorer 即便成功也常返回非零退出码，因此只看 spawn 是否成功。
fn open_in_file_manager(path: &std::path::Path, reveal: bool) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    let mut command = {
        let mut c = std::process::Command::new("/usr/bin/open");
        if reveal { c.arg("-R"); }
        c.arg(path);
        c
    };
    #[cfg(target_os = "windows")]
    let mut command = {
        let mut c = std::process::Command::new("explorer");
        if reveal {
            c.arg(format!("/select,{}", path.display()));
        } else {
            c.arg(path);
        }
        c
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut command = {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(path);
        c
    };
    command
        .status()
        .map_err(|e| format!("打开 {} 失败：{}", path.display(), e))?;
    Ok(())
}

/// 会话视图：线程聚合 + 分页（过滤在分页前）。
fn do_fetch_threads(
    state: &SharedState,
    folder: String,
    offset: u32,
    limit: u32,
    unread_only: bool,
) -> Result<Vec<sync::ThreadMeta>, String> {
    let root = current_root(state)?;
    let slug = sync::slug_for_folder(&root, &folder);
    let dir = store::folder_dir(&root, &slug);
    let idx = read_index_cached(state, &dir);
    let mut entries = idx.as_ref().clone();
    backfill_snippets(&dir, &mut entries);
    Ok(sync::build_thread_metas(&entries, unread_only, offset as usize, limit.min(50).max(1) as usize))
}

// ============================== 全局搜索 ==============================

fn do_search(state: &SharedState, filter: SearchFilter, limit: u32) -> Result<Vec<SearchHit>, String> {
    let root = current_root(state)?;
    let hits = search::search_store_with(&root, &filter, limit, &|dir| read_index_cached(state, dir))?;
    log::log("search", &format!("result=ok q_len={} hits={}", filter.query.chars().count(), hits.len()));
    Ok(hits)
}

// ============================== 收件人联想 ==============================

#[derive(Serialize)]
struct Suggestion {
    name: String,
    email: String,
}

fn do_suggest(state: &SharedState, prefix: String) -> Result<Vec<Suggestion>, String> {
    let root = current_root(state)?;
    let p = prefix.trim().to_lowercase();
    let mut out: Vec<Suggestion> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    // 1) 通讯录（有频次）
    for c in store::read_contacts(&root) {
        if p.is_empty() || c.name.to_lowercase().contains(&p) || c.email.to_lowercase().contains(&p) {
            seen.insert(c.email.to_lowercase());
            out.push(Suggestion { name: c.name, email: c.email });
        }
    }
    // 2) 各文件夹 index.json 的发件人
    if let Ok(rd) = fs::read_dir(&root) {
        for ent in rd.flatten() {
            let dir = ent.path();
            if !dir.is_dir() {
                continue;
            }
            for e in read_index_cached(state, &dir).iter() {
                if e.from_email.is_empty() || seen.contains(&e.from_email.to_lowercase()) {
                    continue;
                }
                if p.is_empty()
                    || e.from_name.to_lowercase().contains(&p)
                    || e.from_email.to_lowercase().contains(&p)
                {
                    seen.insert(e.from_email.to_lowercase());
                    out.push(Suggestion { name: e.from_name.clone(), email: e.from_email.clone() });
                }
            }
        }
    }
    out.truncate(8);
    Ok(out)
}

// ============================== 全部标为已读 ==============================

fn do_mark_all_read(state: &SharedState, folder: String) -> Result<(), String> {
    with_session(state, |session, _creds| {
        session.select(&folder).map_err(MailErr::from)?;
        session
            .uid_store("1:*".to_string(), "+FLAGS.SILENT (\\Seen)")
            .map_err(MailErr::from)?;
        Ok(())
    })?;
    if let Ok(root) = current_root(state) {
        let slug = sync::slug_for_folder(&root, &folder);
        let dir = store::folder_dir(&root, &slug);
        let mut idx = store::read_index(&dir);
        for e in idx.iter_mut() {
            e.seen = true;
        }
        let _ = store::write_index(&dir, &idx);
    }
    Ok(())
}

// ============================== Tauri 命令包装 ==============================

macro_rules! cmd_blocking {
    ($name:ident, $state:ident, $body:expr) => {{
        let __st = $state.inner().clone();
        tauri::async_runtime::spawn_blocking(move || ($body)(__st))
            .await
            .map_err(|e| format!("内部错误：{}", e))?
    }};
}

#[tauri::command]
async fn login(
    state: tauri::State<'_, SharedState>,
    email: String,
    password: String,
    imap_host: String,
    imap_port: u16,
    smtp_host: String,
    smtp_port: u16,
    remember: bool,
) -> Result<AccountInfo, String> {
    cmd_blocking!(login, state, |st: SharedState| do_login(
        &st, email, password, imap_host, imap_port, smtp_host, smtp_port, remember
    ))
}

#[tauri::command]
async fn list_accounts() -> Result<Vec<AccountListItem>, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let s = read_settings().unwrap_or_default();
        let out = s
            .accounts
            .iter()
            .map(|a| AccountListItem {
                email: a.email.clone(),
                display_name: a.email.split('@').next().unwrap_or("").to_string(),
                imap_host: a.imap_host.clone(),
                imap_port: a.imap_port,
                smtp_host: a.smtp_host.clone(),
                smtp_port: a.smtp_port,
                signature: a.signature.clone(),
                has_password: match a.oauth_provider {
                    Some(kind) => oauth::has_saved(kind, &a.email),
                    None => keychain_get(&a.email).is_some(),
                },
                is_active: a.email == s.active,
            })
            .collect();
        Ok::<_, String>(out)
    })
    .await
    .map_err(|e| format!("内部错误：{}", e))?
}

#[tauri::command]
fn oauth_providers() -> Vec<OAuthProvider> { oauth::configured() }

#[tauri::command]
async fn login_with_oauth(state: tauri::State<'_, SharedState>, provider: OAuthProvider, email: String, remember: bool) -> Result<AccountInfo, String> {
    cmd_blocking!(login_with_oauth, state, |st: SharedState| {
        let _attempt = st.oauth_login.try_lock().map_err(|_| "已有一个浏览器授权正在进行")?;
        let mailbox: lettre::Address = email.trim().parse().map_err(|_| "请填写有效邮箱地址")?;
        let email = mailbox.to_string();
        let (imap, smtp) = oauth::hosts(provider)?;
        let authorization = oauth::authorize(provider, &email)?;
        finish_login(&st, Creds {
            email, password:String::new(), oauth:Some(authorization),
            imap_host:imap.into(), imap_port:993, smtp_host:smtp.into(), smtp_port:587,
        }, remember)
    })
}

#[tauri::command]
async fn auto_login(state: tauri::State<'_, SharedState>) -> Result<AccountInfo, String> {
    cmd_blocking!(auto_login, state, |st: SharedState| do_auto_login(&st))
}

#[tauri::command]
async fn switch_account(
    state: tauri::State<'_, SharedState>,
    email: String,
) -> Result<AccountInfo, String> {
    cmd_blocking!(switch_account, state, |st: SharedState| do_switch_account(&st, email))
}

#[tauri::command]
async fn remove_account(
    state: tauri::State<'_, SharedState>,
    email: String,
) -> Result<(), String> {
    cmd_blocking!(remove_account, state, |st: SharedState| do_remove_account(&st, email))
}

#[tauri::command]
async fn logout(state: tauri::State<'_, SharedState>) -> Result<(), String> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        clear_session_and_creds(&st);
        Ok::<_, String>(())
    })
    .await
    .map_err(|e| format!("内部错误：{}", e))?
}

/// 仅清除当前活跃账号的钥匙串条目；settings.json 与账号列表保留。
#[tauri::command]
async fn clear_saved_password(state: tauri::State<'_, SharedState>) -> Result<(), String> {
    cmd_blocking!(clear_saved_password, state, |st: SharedState| {
        let current = lock_creds(&st)?.as_ref().map(|creds| creds.email.clone());
        let email = current.or_else(|| read_settings().map(|settings| settings.active));
        if let Some(email) = email.filter(|email| !email.is_empty()) {
            forget_session_authorization(&st, &email)?;
            keychain_delete(&email);
            log::log("account", &format!("event=clear_password email={} result=ok", email));
        }
        Ok::<_, String>(())
    })
}

/// 保存设置：更新指定（活跃）账号的服务器字段 + 顶层存储路径。
#[tauri::command]
async fn save_settings(
    email: String,
    imap_host: String,
    imap_port: u16,
    smtp_host: String,
    smtp_port: u16,
    store_path: String,
    signature: String,
) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let mut s = read_settings().unwrap_or_default();
        let oauth_provider = s.accounts.iter().find(|a| a.email == email).and_then(|a| a.oauth_provider);
        let (imap_host, imap_port, smtp_host, smtp_port) = if let Some(kind) = oauth_provider {
            let (imap, smtp) = oauth::hosts(kind)?;
            (imap.into(), 993, smtp.into(), 587)
        } else {
            (imap_host, imap_port, smtp_host, smtp_port)
        };
        upsert_account(&mut s, AccountCfg { email: email.clone(), imap_host, imap_port, smtp_host, smtp_port, signature, oauth_provider });
        if s.active.is_empty() {
            s.active = email;
        }
        s.store_path = store_path;
        write_settings(&s)
    })
    .await
    .map_err(|e| format!("内部错误：{}", e))?
}

/// macOS Dock 未读角标（0 = 清除）。Windows/Linux 暂无角标，保持 no-op。
#[tauri::command]
async fn update_dock_badge(app: tauri::AppHandle, n: u32) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        use tauri::Manager;
        if let Some(w) = app.get_webview_window("main") {
            let _ = w.set_badge_count(if n > 0 { Some(n as i64) } else { None });
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (app, n);
    Ok(())
}

#[tauri::command]
async fn list_folders(state: tauri::State<'_, SharedState>) -> Result<Vec<FolderInfo>, String> {
    cmd_blocking!(list_folders, state, |st: SharedState| do_list_folders(&st))
}

#[tauri::command]
async fn sync(
    app: tauri::AppHandle,
    state: tauri::State<'_, SharedState>,
    notify: bool,
    request_id: Option<String>,
) -> Result<sync::SyncOutcome, String> {
    use tauri::Emitter;
    let progress_app = app.clone();
    let outcome = cmd_blocking!(sync, state, |st: SharedState| do_sync(&st, &|progress| {
        if let Some(id) = &request_id {
            let _ = progress_app.emit("mail-sync-progress", serde_json::json!({"id": id, "progress": progress}));
        }
    }))?;
    if notify && outcome.new_messages > 0 {
        use tauri_plugin_notification::NotificationExt;
        let body = if outcome.new_subjects.is_empty() {
            String::new()
        } else {
            outcome.new_subjects.join("\n")
        };
        let _ = app
            .notification()
            .builder()
            .title(format!("新邮件 {} 封", outcome.new_messages))
            .body(body)
            .show();
    }
    Ok(outcome)
}

#[tauri::command]
async fn fetch_messages(
    state: tauri::State<'_, SharedState>,
    folder: String,
    offset: u32,
    limit: u32,
    unread_only: bool,
) -> Result<Vec<MessageMeta>, String> {
    cmd_blocking!(fetch_messages, state, |st: SharedState| do_fetch_messages(&st, folder, offset, limit, unread_only))
}

#[tauri::command]
async fn fetch_message(
    state: tauri::State<'_, SharedState>,
    folder: String,
    uid: u32,
    refresh_html: Option<bool>,
) -> Result<MessageFull, String> {
    cmd_blocking!(fetch_message, state, |st: SharedState| do_fetch_message(&st, folder, uid, refresh_html.unwrap_or(false)))
}

#[tauri::command]
async fn set_flag(
    state: tauri::State<'_, SharedState>,
    folder: String,
    uid: u32,
    flag: String,
    value: bool,
) -> Result<(), String> {
    cmd_blocking!(set_flag, state, |st: SharedState| do_set_flag(&st, folder, uid, flag, value))
}

#[tauri::command]
async fn move_message(
    state: tauri::State<'_, SharedState>,
    folder: String,
    uid: u32,
    target_folder: String,
) -> Result<(), String> {
    cmd_blocking!(move_message, state, |st: SharedState| do_move_message(&st, folder, uid, target_folder))
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn send_message(
    state: tauri::State<'_, SharedState>,
    to: String,
    cc: String,
    subject: String,
    body_text: String,
    body_html: String,
    in_reply_to: String,
    references: Vec<String>,
    attachments: Vec<AttachmentInput>,
    request_id: Option<String>,
) -> Result<SendOutcome, String> {
    cmd_blocking!(send_message, state, |st: SharedState| do_send_message(
        &st, to, cc, subject, body_text, body_html, in_reply_to, references, attachments, request_id
    ))
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn save_draft(
    state: tauri::State<'_, SharedState>,
    to: String,
    cc: String,
    subject: String,
    body_text: String,
    body_html: String,
    attachments: Vec<AttachmentInput>,
    replace_uid: Option<u32>,
    draft_id: String,
) -> Result<u32, String> {
    cmd_blocking!(save_draft, state, |st: SharedState| do_save_draft(
        &st, to, cc, subject, body_text, body_html, attachments, replace_uid, draft_id
    ))
}

#[derive(Serialize, Deserialize)]
struct LocalDraft {
    id: String,
    to: String,
    cc: String,
    subject: String,
    body_html: String,
    attachments: Vec<AttachmentInput>,
    in_reply_to: String,
    references: Vec<String>,
    replace_uid: Option<u32>,
    #[serde(default)]
    updated: i64,
}

fn local_draft_path(state: &SharedState, id: &str) -> Result<PathBuf, String> {
    if !approval::is_valid_entry_id(id) { return Err("草稿标识无效".into()); }
    Ok(current_root(state)?.join("local-drafts").join(format!("{}.json", id)))
}

#[tauri::command]
async fn save_local_draft(state: tauri::State<'_, SharedState>, mut draft: LocalDraft) -> Result<(), String> {
    cmd_blocking!(save_local_draft, state, |st: SharedState| {
        let path = local_draft_path(&st, &draft.id)?;
        draft.updated = chrono::Utc::now().timestamp();
        let data = serde_json::to_vec(&draft).map_err(|e| e.to_string())?;
        store::write_file_0600(&path, &data)
    })
}

#[tauri::command]
async fn list_local_drafts(state: tauri::State<'_, SharedState>) -> Result<Vec<serde_json::Value>, String> {
    cmd_blocking!(list_local_drafts, state, |st: SharedState| {
        let dir = current_root(&st)?.join("local-drafts");
        let files = match fs::read_dir(dir) {
            Ok(files) => files,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e.to_string()),
        };
        let mut drafts: Vec<LocalDraft> = files.filter_map(|file| {
            let file = file.ok()?;
            let bytes = fs::read(file.path()).ok()?;
            serde_json::from_slice(&bytes).ok()
        }).collect();
        drafts.sort_unstable_by_key(|d| std::cmp::Reverse(d.updated));
        Ok(drafts.into_iter().map(|draft| serde_json::json!({
            "id": draft.id, "subject": draft.subject, "to": draft.to,
        })).collect())
    })
}

#[tauri::command]
async fn get_local_draft(state: tauri::State<'_, SharedState>, id: String) -> Result<LocalDraft, String> {
    cmd_blocking!(get_local_draft, state, |st: SharedState| {
        let bytes = fs::read(local_draft_path(&st, &id)?).map_err(|e| e.to_string())?;
        serde_json::from_slice(&bytes).map_err(|e| e.to_string())
    })
}

#[tauri::command]
async fn delete_local_draft(state: tauri::State<'_, SharedState>, id: String) -> Result<(), String> {
    cmd_blocking!(delete_local_draft, state, |st: SharedState| {
        match fs::remove_file(local_draft_path(&st, &id)?) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.to_string()),
        }
    })
}

#[tauri::command]
async fn read_draft_attachment(
    state: tauri::State<'_, SharedState>, folder: String, uid: u32, part: String,
) -> Result<String, String> {
    cmd_blocking!(read_draft_attachment, state, |st: SharedState| {
        use base64::Engine as _;
        read_attachment_data(&st, folder, uid, part).map(|bytes| base64::engine::general_purpose::STANDARD.encode(bytes))
    })
}

#[tauri::command]
async fn backfill_history(state: tauri::State<'_, SharedState>, folder: String) -> Result<u32, String> {
    cmd_blocking!(backfill_history, state, |st: SharedState| with_session(&st, |session, creds| {
        let _lock = st.index_updates.lock().map_err(|_| MailErr::new("本地索引锁不可用"))?;
        sync::backfill_history(session, &current_root_with(&creds.email), &folder)
    }))
}

#[tauri::command]
async fn fetch_threads(
    state: tauri::State<'_, SharedState>,
    folder: String,
    offset: u32,
    limit: u32,
    unread_only: bool,
) -> Result<Vec<sync::ThreadMeta>, String> {
    cmd_blocking!(fetch_threads, state, |st: SharedState| do_fetch_threads(&st, folder, offset, limit, unread_only))
}

#[tauri::command]
async fn search_messages(
    state: tauri::State<'_, SharedState>,
    filter: SearchFilter,
    limit: u32,
) -> Result<Vec<SearchHit>, String> {
    cmd_blocking!(search_messages, state, |st: SharedState| do_search(&st, filter, limit))
}

#[tauri::command]
async fn suggest_recipients(
    state: tauri::State<'_, SharedState>,
    prefix: String,
) -> Result<Vec<Suggestion>, String> {
    cmd_blocking!(suggest_recipients, state, |st: SharedState| do_suggest(&st, prefix))
}

#[tauri::command]
async fn mark_all_read(
    state: tauri::State<'_, SharedState>,
    folder: String,
) -> Result<(), String> {
    cmd_blocking!(mark_all_read, state, |st: SharedState| do_mark_all_read(&st, folder))
}

#[tauri::command]
async fn test_servers(
    imap_host: String,
    imap_port: u16,
    smtp_host: String,
    smtp_port: u16,
) -> Result<ServerTestResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        Ok::<_, String>(do_test_servers(imap_host, imap_port, smtp_host, smtp_port))
    })
    .await
    .map_err(|e| format!("内部错误：{}", e))?
}

#[tauri::command]
async fn open_downloaded_attachment(state: tauri::State<'_, SharedState>, path: String, reveal: bool) -> Result<String, String> {
    cmd_blocking!(open_downloaded_attachment, state, |st: SharedState| {
        let path = checked_downloaded_path(&st, &path)?;
        let reveal = reveal || !attachment_can_open(&path);
        open_in_file_manager(&path, reveal)?;
        Ok::<_, String>(if reveal { "revealed" } else { "opened" }.into())
    })
}

#[tauri::command]
async fn download_attachment(
    state: tauri::State<'_, SharedState>,
    folder: String,
    uid: u32,
    part: String,
    filename: String,
) -> Result<String, String> {
    cmd_blocking!(download_attachment, state, |st: SharedState| do_download_attachment(
        &st, folder, uid, part, filename
    ))
}

#[tauri::command]
async fn list_outbox(state: tauri::State<'_, SharedState>) -> Result<Vec<store::OutboxEntry>, String> {
    cmd_blocking!(list_outbox, state, |st: SharedState| {
        let root = current_root(&st)?;
        Ok::<_, String>(store::outbox_list(&root))
    })
}

#[tauri::command]
async fn retry_outbox(
    state: tauri::State<'_, SharedState>, id: String, confirmed_unknown: Option<bool>,
) -> Result<(), String> {
    cmd_blocking!(retry_outbox, state, |st: SharedState| do_retry_outbox(&st, id, confirmed_unknown.unwrap_or(false)))
}

#[tauri::command]
async fn delete_outbox(state: tauri::State<'_, SharedState>, id: String) -> Result<(), String> {
    cmd_blocking!(delete_outbox, state, |st: SharedState| {
        let root = current_root(&st)?;
        let _queue = store::lock_outbox(&root)?;
        store::outbox_finish(&root, &id)
    })
}

#[tauri::command]
async fn open_store_dir(state: tauri::State<'_, SharedState>) -> Result<(), String> {
    cmd_blocking!(open_store_dir, state, |st: SharedState| do_open_store_dir(&st))
}

// ============================== 草稿审批队列 ==============================

/// 列出待审批草稿（顺带拾取 drop/ 目录中的新投递并写事件）。
#[tauri::command]
async fn list_approvals(
    state: tauri::State<'_, SharedState>,
) -> Result<Vec<approval::ApprovalItem>, String> {
    cmd_blocking!(list_approvals, state, |st: SharedState| {
        let root = current_root(&st)?;
        let picked = approval::scan_drops(&root);
        for p in &picked {
            log::log("approval", &format!("event=draft_pending id={} subject={}", p.id, p.subject));
            events::emit(&root, serde_json::json!({
                "event": "draft_pending", "id": p.id, "subject": p.subject, "to": p.to, "source": p.source,
            }));
        }
        Ok::<_, String>(approval::list_approvals(&root))
    })
}

#[tauri::command]
async fn approval_source(state: tauri::State<'_, SharedState>, id: String, expect_sha: String) -> Result<String, String> {
    cmd_blocking!(approval_source, state, |st: SharedState| {
        let root = current_root(&st)?;
        let item = approval::approval_get(&root, &id).ok_or("审批条目不存在或已被处理")?;
        approval::approval_verify_sha(&item, &expect_sha)?;
        let source = item.req.source_message.ok_or("此草稿没有关联原邮件")?;
        source.read(&root)
    })
}

/// 批准：转入既有 outbox 发件管道（同样的可靠性保证），审批条目无论成败都被消费。
fn do_approve_draft(state: &SharedState, id: String, expect_sha: String) -> Result<(), String> {
    let creds = {
        let guard = lock_creds(state)?;
        guard.clone().ok_or("尚未登录，请先登录")?
    };
    let root = current_root_with(&creds.email);
    let (subject, to) = {
        let _guard = store::lock_outbox(&root)?;
        let item = approval::approval_get(&root, &id).ok_or("审批条目不存在或已被处理")?;
        let atts = approval::approval_read_attachments(&root, &item.req)?;
        approval::approval_verify_payload(&item.req, &atts, &expect_sha)?;
        let req = item.req;
        if store::outbox_get(&root, &id).is_none() {
            let (in_reply_to, references) = match &req.source_message {
                Some(msg) => {
                    let text = msg.read(&root)?;
                    let mut refs: Vec<String> = text.split_once("\n\n").map(|(headers, _)| headers)
                        .unwrap_or("").lines().find_map(|line| line.strip_prefix("References: "))
                        .unwrap_or("").split_whitespace().map(str::to_owned).collect();
                    refs.push(msg.message_id.clone());
                    (msg.message_id.clone(), refs)
                }
                None => (String::new(), Vec::new()),
            };
            build_rfc822(&creds.email, &req.to, &req.cc, &req.subject, &req.body_text,
                if req.body_html.is_empty() { None } else { Some(&req.body_html) }, &atts)?;
            let att_metas = store::outbox_write_attachments(&root, &id, &atts)?;
            let entry = store::OutboxEntry {
                id: id.clone(), to: req.to.clone(), cc: req.cc, subject: req.subject.clone(),
                body_text: req.body_text, body_html: req.body_html,
                created: chrono::Local::now().timestamp(),
                message_id: format!("<{}@agentmail.local>", id),
                attachments: att_metas, in_reply_to, references, ..Default::default()
            };
            store::outbox_write(&root, &entry)?;
        }
        approval::approval_delete(&root, &id);
        (req.subject, req.to)
    };
    if let Err(e) = with_session(state, |session, c| {
        same_account(&creds.email, c)?;
        sync::try_send_entry(session, c, &root, &id, false)
    }) {
        store::outbox_mark_failed(&root, &id, &e);
    }
    events::emit(&root, serde_json::json!({
        "event": "draft_approved", "id": id, "subject": subject, "to": to,
    }));
    Ok(())
}

/// 记录前端异常的发生，不保存原始文本。
#[tauri::command]
fn frontend_log(msg: String) {
    let msg: String = msg.chars().take(300).collect();
    log::log("frontend", &msg);
}

#[tauri::command]
async fn approve_draft(
    state: tauri::State<'_, SharedState>,
    id: String,
    expect_sha: String,
) -> Result<(), String> {
    cmd_blocking!(approve_draft, state, |st: SharedState| do_approve_draft(&st, id, expect_sha))
}

fn move_approval_to_drafts(root: &std::path::Path, id: &str, expected: &str) -> Result<LocalDraft, String> {
    use base64::Engine as _;
    let _guard = store::lock_outbox(root)?;
    let item = approval::approval_get(root, id).ok_or("审批条目不存在或已被处理")?;
    let attachments = approval::approval_read_attachments(root, &item.req)?;
    approval::approval_verify_payload(&item.req, &attachments, expected)?;
    let req = item.req;
    let in_reply_to = req.source_message.map(|source| source.message_id).unwrap_or_default();
    let draft = LocalDraft {
        id: uuid::Uuid::new_v4().to_string(),
        to: req.to, cc: req.cc, subject: req.subject,
        body_html: if req.body_html.is_empty() {
            req.body_text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('\n', "<br>")
        } else { req.body_html },
        attachments: attachments.into_iter().map(|(name, bytes)| AttachmentInput {
            name, data_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
        }).collect(),
        references: if in_reply_to.is_empty() { Vec::new() } else { vec![in_reply_to.clone()] },
        in_reply_to, replace_uid: None, updated: chrono::Utc::now().timestamp(),
    };
    let path = root.join("local-drafts").join(format!("{}.json", draft.id));
    store::write_file_0600(&path, &serde_json::to_vec(&draft).map_err(|e| e.to_string())?)?;
    // Remove the pending entry only after the editable copy and its attachments are on disk.
    let directory = approval::approval_dir(root);
    fs::remove_file(directory.join(format!("{id}.json"))).map_err(|e| e.to_string())?;
    let _ = fs::remove_dir_all(approval::att_dir_of(&directory, id));
    Ok(draft)
}

#[tauri::command]
async fn edit_approval_draft(state: tauri::State<'_, SharedState>, id: String, expect_sha: String) -> Result<LocalDraft, String> {
    cmd_blocking!(edit_approval_draft, state, |st: SharedState| move_approval_to_drafts(&current_root(&st)?, &id, &expect_sha))
}

#[tauri::command]
async fn reject_draft(state: tauri::State<'_, SharedState>, id: String, expect_sha: Option<String>) -> Result<(), String> {
    cmd_blocking!(reject_draft, state, |st: SharedState| {
        let root = current_root(&st)?;
        let _guard = store::lock_outbox(&root)?;
        let req = approval::approval_get(&root, &id);
        if let Some(expected) = expect_sha {
            let item = req.as_ref().ok_or("审批条目不存在或已被处理")?;
            // A draft with a missing attachment can still be discarded.
            if !expected.is_empty() || !item.sha256.is_empty() {
                approval::approval_verify_sha(item, &expected)?;
            }
        }
        approval::approval_delete(&root, &id);
        if let Some(item) = req {
            let r = item.req;
            log::log("approval", &format!("event=reject id={} subject={}", id, r.subject));
            events::emit(&root, serde_json::json!({
                "event": "draft_rejected", "id": id, "subject": r.subject, "to": r.to,
            }));
        }
        Ok::<_, String>(())
    })
}

#[tauri::command]
fn native_smoke_result(app: tauri::AppHandle, ok: bool) -> Result<(), String> {
    if !cfg!(feature = "native-smoke") { return Err("Native smoke build required".into()); }
    app.exit(i32::from(!ok));
    Ok(())
}

const UPDATE_KEY: Option<&str> = option_env!("AGENTMAIL_UPDATE_PUBLIC_KEY");

#[tauri::command]
fn updates_enabled() -> bool {
    UPDATE_KEY.is_some_and(|key| !key.trim().is_empty()) && !cfg!(feature = "native-smoke")
}

fn signed_updater(app: &tauri::AppHandle) -> Result<tauri_plugin_updater::Updater, String> {
    use tauri_plugin_updater::UpdaterExt;
    if !updates_enabled() { return Err("此版本未启用签名更新".into()); }
    let endpoint = option_env!("AGENTMAIL_UPDATE_ENDPOINT")
        .unwrap_or("https://github.com/xinggangw/AgentMail/releases/latest/download/latest.json");
    let endpoint = url::Url::parse(endpoint).map_err(|e| e.to_string())?;
    if endpoint.scheme() != "https" { return Err("更新地址必须使用 HTTPS".into()); }
    app.updater_builder().pubkey(UPDATE_KEY.unwrap_or_default().trim())
        .endpoints(vec![endpoint]).map_err(|e| e.to_string())?
        .timeout(std::time::Duration::from_secs(90))
        .build().map_err(|e| e.to_string())
}

#[tauri::command]
async fn check_app_update(app: tauri::AppHandle) -> Result<Option<String>, String> {
    signed_updater(&app)?.check().await.map(|update| update.map(|u| u.version)).map_err(|e| e.to_string())
}

#[tauri::command]
async fn install_app_update(app: tauri::AppHandle, version: String) -> Result<(), String> {
    let update = signed_updater(&app)?.check().await.map_err(|e| e.to_string())?
        .filter(|u| u.version == version).ok_or("可用版本已变更，请重新检查")?;
    if update.download_url.scheme() != "https" { return Err("更新包地址必须使用 HTTPS".into()); }
    update.download_and_install(|_, _| {}, || {}).await.map_err(|e| e.to_string())
}

// ============================== 入口 ==============================

fn main() {
    if !cfg!(feature = "native-smoke") { run_migrations(); }
    tauri::Builder::default()
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(SharedState::new(AppState::default()))
        .setup(|app| {
            // 统一标题栏观感：Windows 去掉原生边框（前端自绘 min/max/close），
            // macOS 保留红绿灯但隐藏标题文字（Overlay），两端共用同一个应用内标题栏。
            // 默认尺寸钳制到工作区：小屏/高缩放下 1280x800 可能比屏幕还宽，
            // 窗口右缘（含自绘的关闭按钮）会被切到屏幕外。
            let (mut w, mut h) = (1280.0_f64, 800.0_f64);
            if let Ok(Some(monitor)) = app.primary_monitor() {
                let scale = monitor.scale_factor();
                let work = monitor.work_area();
                let work_w = work.size.width as f64 / scale;
                let work_h = work.size.height as f64 / scale;
                w = w.min((work_w - 40.0).max(1024.0));
                h = h.min((work_h - 40.0).max(640.0));
            }
            #[allow(unused_mut)]
            let mut builder = tauri::WebviewWindowBuilder::new(
                app,
                "main",
                tauri::WebviewUrl::App("index.html".into()),
            )
            .title("AgentMail")
            .inner_size(w, h)
            .min_inner_size(1024.0, 640.0)
            .center();
            #[cfg(target_os = "windows")]
            {
                builder = builder.decorations(false);
            }
            #[cfg(target_os = "macos")]
            {
                builder = builder
                    .title_bar_style(tauri::TitleBarStyle::Overlay)
                    .traffic_light_position(tauri::LogicalPosition::new(16.0, 22.0))
                    .hidden_title(true);
            }
            #[cfg(feature = "native-smoke")]
            {
                builder = builder.initialization_script("window.__AGENTMAIL_NATIVE_SMOKE__ = true;");
            }
            let window = builder.build()?;
            // 关闭 = 最小化到托盘：webview 保持存活，前端的周期同步照常运行；
            // 真正的退出走托盘菜单。
            {
                let w = window.clone();
                window.on_window_event(move |event| {
                    if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                        api.prevent_close();
                        let _ = w.hide();
                    }
                });
            }
            // 系统托盘：显示窗口 / 立即同步 / 退出。左键点图标直接显示窗口。
            {
                use tauri::menu::{Menu, MenuItem};
                use tauri::tray::{MouseButton, MouseButtonState, TrayIconEvent};
                let show = MenuItem::with_id(app, "tray-show", "显示窗口", true, None::<&str>)?;
                let sync_now = MenuItem::with_id(app, "tray-sync", "立即同步", true, None::<&str>)?;
                let quit = MenuItem::with_id(app, "tray-quit", "退出", true, None::<&str>)?;
                let menu = Menu::with_items(app, &[&show, &sync_now, &quit])?;
                use tauri::Manager;
                let show_window = |app: &tauri::AppHandle| {
                    if let Some(w) = app.get_webview_window("main") {
                        let _ = w.show();
                        let _ = w.unminimize();
                        let _ = w.set_focus();
                    }
                };
                let mut tray_builder = tauri::tray::TrayIconBuilder::new()
                    .menu(&menu)
                    .tooltip("AgentMail")
                    .show_menu_on_left_click(false)
                    .on_menu_event(move |app, event| match event.id.as_ref() {
                        "tray-show" => show_window(app),
                        "tray-sync" => {
                            let state = app.state::<SharedState>().inner().clone();
                            std::thread::spawn(move || {
                                let _ = do_sync(&state, &|_| {});
                            });
                        }
                        "tray-quit" => app.exit(0),
                        _ => {}
                    })
                    .on_tray_icon_event(|tray, event| {
                        if let TrayIconEvent::Click {
                            button: MouseButton::Left,
                            button_state: MouseButtonState::Up,
                            ..
                        } = event
                        {
                            if let Some(w) = tray.app_handle().get_webview_window("main") {
                                let _ = w.show();
                                let _ = w.unminimize();
                                let _ = w.set_focus();
                            }
                        }
                    });
                if let Some(icon) = app.default_window_icon() {
                    tray_builder = tray_builder.icon(icon.clone());
                }
                tray_builder.build(app)?;
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            native_smoke_result,
            updates_enabled,
            check_app_update,
            install_app_update,
            login,
            oauth_providers,
            login_with_oauth,
            frontend_log,
            list_accounts,
            auto_login,
            switch_account,
            remove_account,
            logout,
            clear_saved_password,
            save_settings,
            list_folders,
            sync,
            fetch_messages,
            fetch_message,
            fetch_threads,
            set_flag,
            move_message,
            send_message,
            save_draft,
            save_local_draft,
            list_local_drafts,
            get_local_draft,
            delete_local_draft,
            read_draft_attachment,
            backfill_history,
            test_servers,
            download_attachment,
            downloaded_attachment_exists,
            open_downloaded_attachment,
            list_outbox,
            retry_outbox,
            delete_outbox,
            open_store_dir,
            search_messages,
            suggest_recipients,
            mark_all_read,
            update_dock_badge,
            list_approvals,
            approve_draft,
            approval_source,
            reject_draft,
            edit_approval_draft,
        ])
        .build(tauri::generate_context!())
        .expect("error while building AgentMail")
        .run(|app_handle, event| {
            // macOS：点 Dock 图标重新显示被隐藏到托盘的窗口
            #[cfg(target_os = "macos")]
            {
                use tauri::Manager;
                if let tauri::RunEvent::Reopen { .. } = event {
                    if let Some(w) = app_handle.get_webview_window("main") {
                        let _ = w.show();
                        let _ = w.set_focus();
                    }
                }
            }
            #[cfg(not(target_os = "macos"))]
            let _ = (app_handle, event);
        });
}

// ============================== 测试 ==============================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editing_an_approval_preserves_attachments_and_survives_save_failure() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let file = root.join("agenda.txt");
        fs::write(&file, b"agenda").unwrap();
        let req = approval::write_drop(root, "team@example.invalid", "", "Review", "A < B", "",
            &[file.to_string_lossy().into_owned()], "fixture").unwrap();
        approval::scan_drops(root);
        let shown = approval::approval_get(root, &req.id).unwrap();
        assert!(move_approval_to_drafts(root, &req.id, "stale").is_err());
        fs::write(root.join("local-drafts"), b"fixture").unwrap();
        assert!(move_approval_to_drafts(root, &req.id, &shown.sha256).is_err());
        assert!(approval::approval_get(root, &req.id).is_some());
        fs::remove_file(root.join("local-drafts")).unwrap();
        let draft = move_approval_to_drafts(root, &req.id, &shown.sha256).unwrap();
        let bytes = fs::read(root.join("local-drafts").join(format!("{}.json", draft.id))).unwrap();
        let saved: LocalDraft = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(saved.body_html, "A &lt; B");
        assert_eq!(saved.attachments[0].name, "agenda.txt");
        assert_eq!(saved.attachments[0].data_base64, "YWdlbmRh");
        assert!(approval::approval_get(root, &req.id).is_none());
    }

    #[test]
    fn permanent_delete_issues_only_a_uid_scoped_expunge() {
        struct Transcript {
            input: std::io::Cursor<&'static [u8]>,
            output: Arc<Mutex<Vec<u8>>>,
        }
        impl Read for Transcript {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> { self.input.read(buf) }
        }
        impl Write for Transcript {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> { self.output.lock().unwrap().write(buf) }
            fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
        }
        let output = Arc::new(Mutex::new(Vec::new()));
        let input = b"* OK ready\r\na1 OK logged in\r\na2 OK marked\r\n* 3 EXPUNGE\r\na3 OK done\r\n";
        let mut client = imap::Client::new(Transcript { input: std::io::Cursor::new(input.as_slice()), output: output.clone() });
        client.read_greeting().unwrap();
        let mut session = client.login("fixture", "test").map_err(|(error, _)| error).unwrap();
        scoped_delete_message(&mut session, 37).unwrap();
        let bytes = output.lock().unwrap();
        let transcript = std::str::from_utf8(&bytes).unwrap();
        assert!(transcript.contains("UID STORE 37 +FLAGS.SILENT (\\Deleted)"));
        assert!(transcript.contains("UID EXPUNGE 37"));
        assert!(!transcript.lines().any(|line| line.ends_with(" EXPUNGE")));
    }

    #[test]
    fn test_read_index_cached_invalidation() {
        let root = std::env::temp_dir().join(format!("agentmail-idxcache-{}", uuid::Uuid::new_v4()));
        store::ensure_dir_0700(&root).unwrap();
        let dir = store::folder_dir(&root, "inbox");
        let st: SharedState = Arc::new(AppState::default());
        // index.json 不存在：返回空且不写入缓存
        assert!(read_index_cached(&st, &dir).is_empty());
        let mk = |uid: u32| store::IndexEntry {
            uid,
            file: format!("{}.txt", uid),
            ..Default::default()
        };
        store::write_index(&dir, &[mk(1)]).unwrap();
        assert_eq!(read_index_cached(&st, &dir).len(), 1);
        assert_eq!(read_index_cached(&st, &dir).len(), 1, "未变更时应命中缓存");
        // 索引被写回（同步/标记已读）→ mtime 变化 → 缓存必须失效
        std::thread::sleep(Duration::from_millis(20));
        store::write_index(&dir, &[mk(1), mk(2)]).unwrap();
        assert_eq!(
            read_index_cached(&st, &dir).len(),
            2,
            "index.json 变更后缓存必须失效"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cached_body_does_not_wait_for_network_sessions() {
        let root = std::env::temp_dir().join(format!("agentmail-reading-{}", uuid::Uuid::new_v4()));
        store::ensure_dir_0700(&root).unwrap();
        let dir = store::folder_dir(&root, "inbox");
        store::ensure_dir_0700(&dir).unwrap();
        fs::write(dir.join("m.txt"), "To: fictional@example.test\n\nLocal cached body").unwrap();
        store::write_index(&dir, &[store::IndexEntry { uid: 7, file: "m.txt".into(), ..Default::default() }]).unwrap();
        let state = Arc::new(AppState::default());
        // Both network slots are busy: legacy text must still be returned immediately.
        let sync_guard = state.session.lock().unwrap();
        let reader_guard = state.reader_session.lock().unwrap();
        let (send, recv) = std::sync::mpsc::channel();
        let worker_state = state.clone(); let worker_root = root.clone();
        let worker = std::thread::spawn(move || {
            send.send(fetch_message_at(&worker_state, &worker_root, "inbox".into(), 7, false)).unwrap();
        });
        let result = recv.recv_timeout(Duration::from_secs(2));
        drop(reader_guard); drop(sync_guard);
        worker.join().unwrap();
        let full = result.expect("Local reading waited for network locks").unwrap();
        assert_eq!(full.body_text, "Local cached body");
        assert!(full.html_pending);
        store::write_message_html(&dir, "m.txt", "<p>Cached HTML</p>").unwrap();
        let full = fetch_message_at(&state, &root, "inbox".into(), 7, false).unwrap();
        assert!(!full.html_pending); assert_eq!(full.body_html, "<p>Cached HTML</p>");
        store::write_message_html(&dir, "m.txt", "").unwrap();
        assert!(!fetch_message_at(&state, &root, "inbox".into(), 7, false).unwrap().html_pending);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn attachment_save_and_open_scope() {
        let dir = std::env::temp_dir().join(format!("agentmail-attachment-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        assert_eq!(attachment_safe_name("../a.pdf"), "_a.pdf");
        assert_eq!(attachment_safe_name(".."), "attachment");
        let first = save_attachment_file(&dir, "sample.pdf", b"first").unwrap();
        let second = save_attachment_file(&dir, "sample.pdf", b"second").unwrap();
        assert_ne!(first, second);
        assert_eq!(fs::read(&first).unwrap(), b"first");
        let state = Arc::new(AppState::default());
        let path = simplified_canonical(&first).unwrap();
        assert!(checked_downloaded_path(&state, path.to_str().unwrap()).is_err());
        state.downloaded_files.lock().unwrap().insert(path.clone());
        assert_eq!(checked_downloaded_path(&state, path.to_str().unwrap()).unwrap(), path);
        assert!(attachment_can_open(&path));
        for name in ["script.command", "installer.app", "page.html", "macro.docm", "archive.zip", "unknown"] {
            assert!(!attachment_can_open(std::path::Path::new(name)));
        }
        #[cfg(unix)] {
            let link = dir.join("link.pdf");
            std::os::unix::fs::symlink(&path, &link).unwrap();
            assert!(checked_downloaded_path(&state, link.to_str().unwrap()).is_err());
        }
        fs::remove_file(&first).unwrap();
        assert!(checked_downloaded_path(&state, path.to_str().unwrap()).is_err());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn test_multipart_contains_attachment() {
        let msg = build_rfc822(
            "me@hust.edu.cn",
            "you@example.com",
            "",
            "带附件",
            "正文",
            None,
            &[("报表.pdf".to_string(), b"%PDF-1.4".to_vec())],
        )
        .unwrap();
        let raw = msg.formatted();
        let text = String::from_utf8_lossy(&raw);
        assert!(text.contains("multipart/mixed"), "应为 multipart/mixed");
        assert!(text.contains("attachment"), "应含 attachment disposition");
        // 文件名（可能被 RFC2047 编码，检查 disposition filename 参数存在）
        assert!(text.contains("filename"), "应含 filename 参数");
        assert!(text.contains("%PDF-1.4") || text.contains("JVBERi0xLjQ"), "应含附件内容（原文或 base64）");
    }

    #[test]
    fn test_singlepart_without_attachment() {
        let msg = build_rfc822("me@hust.edu.cn", "you@example.com", "", "主题", "正文", None, &[]).unwrap();
        let formatted = msg.formatted();
        let text = String::from_utf8_lossy(&formatted);
        assert!(!text.contains("multipart/mixed"));
        assert!(text.contains("text/plain"));
    }

    #[test]
    fn test_alternative_structure() {
        // 无附件 + HTML → multipart/alternative（text/plain + text/html）
        let msg = build_rfc822(
            "me@hust.edu.cn", "you@example.com", "", "主题", "纯文本",
            Some("<p><b>富文本</b></p>"), &[],
        ).unwrap();
        let formatted = msg.formatted();
        let text = String::from_utf8_lossy(&formatted);
        assert!(text.contains("multipart/alternative"));
        assert!(!text.contains("multipart/mixed"));
        assert!(text.contains("text/plain"));
        assert!(text.contains("text/html"));
    }

    #[test]
    fn test_mixed_wraps_alternative_with_attachment() {
        // 附件 + HTML → multipart/mixed 包裹 alternative + 附件段
        let msg = build_rfc822(
            "me@hust.edu.cn", "you@example.com", "", "主题", "纯文本",
            Some("<p>富文本</p>"), &[("a.pdf".to_string(), b"%PDF".to_vec())],
        ).unwrap();
        let formatted = msg.formatted();
        let text = String::from_utf8_lossy(&formatted);
        assert!(text.contains("multipart/mixed"));
        assert!(text.contains("multipart/alternative"));
        assert!(text.contains("filename"));
        let mixed_pos = text.find("multipart/mixed").unwrap();
        let alt_pos = text.find("multipart/alternative").unwrap();
        assert!(mixed_pos < alt_pos, "mixed 应在 alternative 外层");
    }


    #[test]
    fn test_page_entries_unread_filter() {
        let mk = |uid: u32, seen: bool| store::IndexEntry {
            uid, seen, file: format!("{}.txt", uid), ..Default::default()
        };
        // uid 降序：5(已读) 4(未读) 3(未读) 2(已读) 1(未读)
        let idx = vec![mk(5, true), mk(4, false), mk(3, false), mk(2, true), mk(1, false)];
        // 不过滤：正常分页
        let all = page_entries(&idx, false, 0, 3);
        assert_eq!(all.iter().map(|e| e.uid).collect::<Vec<_>>(), vec![5, 4, 3]);
        // 未读过滤：先过滤再分页，满页
        let unread = page_entries(&idx, true, 0, 2);
        assert_eq!(unread.iter().map(|e| e.uid).collect::<Vec<_>>(), vec![4, 3]);
        // 第二页
        let page2 = page_entries(&idx, true, 2, 2);
        assert_eq!(page2.iter().map(|e| e.uid).collect::<Vec<_>>(), vec![1]);
        // 超出范围
        assert!(page_entries(&idx, true, 5, 2).is_empty());
    }



    #[test]
    fn test_switch_account_rollback_on_failure() {
        let dir = std::env::temp_dir().join(format!("hust-mail-sw-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let p = dir.join("settings.json");
        let mk = |e: &str| AccountCfg {
            email: e.into(), imap_host: "127.0.0.1".into(), imap_port: 1,
            smtp_host: "127.0.0.1".into(), smtp_port: 1, signature: String::new(), oauth_provider: None,
        };
        let s = Settings {
            active: "old@x.com".into(),
            store_path: String::new(),
            accounts: vec![mk("old@x.com"), mk("new@x.com")],
        };
        settings::write_settings_to(&p, &s).unwrap();
        let st: SharedState = Arc::new(AppState::default());
        // 钥匙串中没有 new@x.com 的密码 → 失败；active 必须保持 old@x.com
        let r = do_switch_account_with(&st, &p, "new@x.com".to_string());
        assert!(r.is_err());
        let after = settings::read_settings_from(&p).unwrap();
        assert_eq!(after.active, "old@x.com");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_migrate_dir() {
        let base = std::env::temp_dir().join(format!("agentmail-mig-{}", std::process::id()));
        let old = base.join("old");
        let new = base.join("new");
        let _ = fs::remove_dir_all(&base);
        // 都不存在
        assert!(matches!(migrate_dir(&old, &new), DirMigration::Nothing));
        // 旧存在新不存在 → 重命名
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join("settings.json"), "{}").unwrap();
        assert!(matches!(migrate_dir(&old, &new), DirMigration::Renamed));
        assert!(!old.exists() && new.join("settings.json").exists());
        // 幂等：再跑一次 → KeptNew
        assert!(matches!(migrate_dir(&old, &new), DirMigration::KeptNew));
        // 两者都在 → 合并缺失条目，app.log 拼接
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join("marker.txt"), "old").unwrap();
        fs::write(old.join("app.log"), "old-log\n").unwrap();
        fs::write(new.join("app.log"), "new-log\n").unwrap();
        assert!(matches!(migrate_dir(&old, &new), DirMigration::Merged));
        assert!(!old.join("marker.txt").exists());
        assert_eq!(fs::read_to_string(new.join("marker.txt")).unwrap(), "old");
        let log = fs::read_to_string(new.join("app.log")).unwrap();
        assert!(log.contains("new-log") && log.contains("old-log"));
        assert!(!old.join("app.log").exists());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn test_should_migrate_mailstore() {
        assert!(should_migrate_mailstore(""));
        assert!(should_migrate_mailstore("   "));
        assert!(!should_migrate_mailstore("~/my-store"));
        assert!(!should_migrate_mailstore("/data/mail"));
    }

    #[test]
    fn test_pick_credential() {
        let (p, m) = pick_credential(Some("new".into()), Some("old".into()));
        assert_eq!(p.as_deref(), Some("new"));
        assert!(!m);
        let (p, m) = pick_credential(None, Some("old".into()));
        assert_eq!(p.as_deref(), Some("old"));
        assert!(m);
        let (p, m) = pick_credential(None, None);
        assert!(p.is_none());
        assert!(!m);
        let (p, m) = pick_credential(Some("new".into()), None);
        assert_eq!(p.as_deref(), Some("new"));
        assert!(!m);
    }

    /// 回归（astra 复核 P2 新引入问题）：本地读信只置 seen 是不够的——
    /// 早前用 `server_seen || local_seen` 防"已读被改回未读"，副作用是本地一旦读过
    /// 就永远不接受服务器的未读状态，其他客户端的"标为未读"再也同步不回来。
    /// 正确模型：置 seen_pending，由下一轮同步把 +FLAGS \\Seen 回推给服务器。
    #[test]
    fn test_reading_locally_sets_seen_pending() {
        let dir = std::env::temp_dir().join(format!("agentmail-seenp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        store::ensure_dir_0700(&dir).unwrap();
        let slug = "inbox";
        let fdir = store::folder_dir(&dir, slug);
        let e = store::IndexEntry {
            uid: 7, file: "m.txt".into(), from_name: "a".into(), from_email: "a@b.c".into(),
            subject: "s".into(), date_unix: 1, seen: false, flagged: false,
            has_attachments: false, attachments: vec![], message_id: String::new(),
            in_reply_to: None, seen_pending: false, snippet: String::new(),
        };
        store::write_index(&fdir, &[e.clone()]).unwrap();

        // 用户在本地读了信
        update_local_flag(&dir, "inbox", 7, Some(true), None);
        let got = store::read_index(&fdir);
        assert!(got[0].seen, "本地应标为已读");
        assert!(got[0].seen_pending, "本地已读必须置待回推标记，否则同步后会被服务器旧值改回未读");

        // 同步成功回推后清标记，此后服务器的新状态可以自由覆盖
        let mut after_sync = got.clone();
        after_sync[0].seen_pending = false;
        after_sync[0].seen = false; // 模拟其他客户端把它标回未读，同步如实采纳
        store::write_index(&fdir, &after_sync).unwrap();
        let back = store::read_index(&fdir);
        assert!(!back[0].seen, "回推完成后，服务器的未读状态应能同步回来");
        assert!(!back[0].seen_pending);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_count_unseen() {
        let mk = |uid: u32, seen: bool| store::IndexEntry {
            uid, seen, file: format!("{}.txt", uid), ..Default::default()
        };
        let idx = vec![mk(1, false), mk(2, true), mk(3, false), mk(4, false)];
        assert_eq!(count_unseen(&idx), 3);
        assert_eq!(count_unseen(&[]), 0);
        assert_eq!(count_unseen(&[mk(1, true)]), 0);
    }


}
