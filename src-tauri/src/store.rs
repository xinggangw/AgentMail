// 本地明文邮件存储（供外部 agent 用纯文件工具读取）
// 布局：
//   <base>/<email>/sync-state.json
//   <base>/<email>/outbox/<uuid>.json
//   <base>/<email>/<folder-slug>/index.json
//   <base>/<email>/<folder-slug>/<uid>_<yyyymmdd-HHMM>_<subject-slug>.txt
//   <uid>_<yyyymmdd-HHMM>_<subject-slug>.txt.html（阅读排版缓存）
// 目录 0700，文件 0600（仅 unix 生效；Windows 依赖用户配置目录的 ACL 默认即为仅本人可访问）。

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

// ============================== 数据类型 ==============================

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
pub struct AttMeta {
    pub part: String, // IMAP MIME section id（如 "2"）；回退路径用 "idx:<n>"
    pub filename: String,
    pub mime: String,
    pub size: usize,
}

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
pub struct IndexEntry {
    pub uid: u32,
    pub file: String,
    pub from_name: String,
    pub from_email: String,
    pub subject: String,
    pub date_unix: i64,
    pub seen: bool,
    pub flagged: bool,
    pub has_attachments: bool,
    #[serde(default)]
    pub attachments: Vec<AttMeta>,
    /// 会话线程用；旧条目缺省为空（退化为仅按主题聚合）
    #[serde(default)]
    pub message_id: String,
    #[serde(default)]
    pub in_reply_to: Option<String>,
    /// 本地已读但尚未确认写回服务器的标记。
    ///
    /// 早前为了避免"已读被同步改回未读"直接写成 `e.seen = server_seen || e.seen`，
    /// 副作用是一旦本地读过就永远不接受服务器的未读状态，其他客户端的"标为未读"
    /// 再也同步不回来。正确做法是把本地意图**回推**给服务器：读信时置本标记，
    /// 下一轮同步把 `+FLAGS \Seen` 补写到服务器，成功后清标记；
    /// 这样本地的已读最终会收敛，而服务器侧的后续变更仍能正常同步。
    #[serde(default)]
    pub seen_pending: bool,
    /// 列表行摘要（正文首行预览），同步落盘时生成；旧条目缺省为空，读取时懒回填。
    #[serde(default)]
    pub snippet: String,
}

/// 列表行摘要：全部空白折叠为单个空格，取前 120 个字符（字符边界安全），截断加省略号。
pub fn row_snippet(body: &str) -> String {
    let collapsed: String = body
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(120)
        .collect();
    if collapsed.chars().count() >= 120 {
        let mut s = collapsed;
        s.push('…');
        s
    } else {
        collapsed
    }
}

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
pub struct FolderSyncState {
    pub uidvalidity: u32,
    pub last_uid: u32,
    /// 上次全量 FLAGS 刷新（覆盖整个本地索引）的 Unix 时间戳；0 表示从未做过
    #[serde(default)]
    pub flags_deep_synced_at: i64,
}

pub type SyncState = HashMap<String, FolderSyncState>;

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
pub struct OutboxAtt {
    pub name: String,
    pub size: usize,
}

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
pub struct OutboxEntry {
    pub id: String,
    pub to: String,
    pub cc: String,
    pub subject: String,
    pub body_text: String,
    pub created: i64,
    pub attempts: u32,
    pub last_error: String,
    pub message_id: String,
    /// SMTP 已成功投递（追加 Sent 前崩溃时用，重试不再重复 SMTP）
    #[serde(default)]
    pub smtp_done: bool,
    /// 已开始尝试 SMTP，但尚未确认结果。该状态禁止自动重试。
    #[serde(default)]
    pub smtp_inflight: bool,
    /// 保留提交 ID，避免重复 IPC 提交再次投递。
    #[serde(default)]
    pub completed: bool,
    /// 附件元数据（字节在 outbox/<id>.att/ 目录）
    #[serde(default)]
    pub attachments: Vec<OutboxAtt>,
    /// 线程头（回复时）：原邮件 Message-ID 与 References 链
    #[serde(default)]
    pub in_reply_to: String,
    #[serde(default)]
    pub references: Vec<String>,
    /// HTML 正文（空串表示纯文本邮件）
    #[serde(default)]
    pub body_html: String,
}

// ============================== 路径与权限 ==============================

pub fn default_base_dir() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("/tmp"))
        .join("agent")
        .join("agentmail-data")
}

/// 旧默认存储根（迁移用）。
pub fn default_base_dir_old() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("/tmp"))
        .join("agent")
        .join("hust-mail-data")
}

/// store_path_setting 为空时用默认 base；账号根目录 = base/<email>。
pub fn account_root(store_path_setting: &str, email: &str) -> PathBuf {
    let base = if store_path_setting.trim().is_empty() {
        default_base_dir()
    } else {
        let p = store_path_setting.trim();
        // 支持 ~ 开头
        if let Some(rest) = p.strip_prefix("~/") {
            dirs::home_dir().unwrap_or_else(|| PathBuf::from("/tmp")).join(rest)
        } else {
            PathBuf::from(p)
        }
    };
    base.join(email)
}

pub fn ensure_dir_0700(path: &Path) -> Result<(), String> {
    fs::create_dir_all(path).map_err(|e| format!("创建目录失败 {}：{}", path.display(), e))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

pub fn write_file_0600(path: &Path, data: &[u8]) -> Result<(), String> {
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    ensure_dir_0700(parent)?;
    let write = || -> std::io::Result<()> {
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        file.write_all(data)?;
        file.as_file().sync_all()?;
        file.persist(path).map_err(|e| e.error)?;
        Ok(())
    };
    write().map_err(|e| format!("写入文件失败 {}：{}", path.display(), e))
}

/// 把已存在文件的权限收紧到 0600。
/// OpenOptions::mode 只在"创建文件"那一刻生效，umask 造出来的老文件仍是 0644，
/// 所以追加写打开后必须再 chmod 一次。
pub fn tighten_file_0600(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// 以 0600 权限追加写。事件流与文件日志共用，保证与邮件库同一套权限约定。
pub fn open_append_0600(path: &Path) -> std::io::Result<std::fs::File> {
    let mut opts = OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    opts.mode(0o600);
    let f = opts.open(path)?;
    tighten_file_0600(path);
    Ok(f)
}

// ============================== slug ==============================

/// 文件夹 slug：已知 kind 用英文固定名；其他文件夹取解码后名字的清洗版。
pub fn folder_slug(kind: &str, decoded_name: &str) -> String {
    match kind {
        "inbox" => "inbox".into(),
        "sent" => "sent".into(),
        "drafts" => "drafts".into(),
        "trash" => "trash".into(),
        "spam" => "spam".into(),
        "archive" => "archive".into(),
        _ => {
            let s = slugify(decoded_name, 40);
            if s.is_empty() { "other".into() } else { s }
        }
    }
}

/// 主题 slug：最多保留 40 个字符，仅保留字母数字与 CJK，其余删除；连续处理为空则用 no-subject。
pub fn subject_slug(subject: &str) -> String {
    let s = slugify(subject, 40);
    if s.is_empty() { "no-subject".into() } else { s }
}

fn slugify(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if out.chars().count() >= max_chars {
            break;
        }
        if c.is_alphanumeric() {
            out.push(c);
        } else if c == ' ' || c == '-' || c == '_' || c == '.' {
            // 折叠为单个连字符
            if !out.ends_with('-') && !out.is_empty() {
                out.push('-');
            }
        }
    }
    out.trim_matches('-').to_string()
}

// ============================== 时间格式 ==============================

pub fn fmt_datetime(unix: i64) -> String {
    let dt = chrono::DateTime::from_timestamp(unix, 0)
        .map(|d| d.with_timezone(&chrono::Local));
    match dt {
        Some(d) => d.format("%Y-%m-%d %H:%M:%S %z").to_string(),
        None => String::new(),
    }
}

pub fn fmt_filename_time(unix: i64) -> String {
    let dt = chrono::DateTime::from_timestamp(unix, 0)
        .map(|d| d.with_timezone(&chrono::Local));
    match dt {
        Some(d) => d.format("%Y%m%d-%H%M").to_string(),
        None => "00000000-0000".into(),
    }
}

pub fn fmt_size(n: usize) -> String {
    if n < 1024 {
        format!("{} B", n)
    } else if n < 1024 * 1024 {
        format!("{:.1} KB", n as f64 / 1024.0)
    } else {
        format!("{:.1} MB", n as f64 / 1024.0 / 1024.0)
    }
}

// ============================== index.json ==============================

pub fn folder_dir(root: &Path, slug: &str) -> PathBuf {
    root.join(slug)
}

pub fn read_index(dir: &Path) -> Vec<IndexEntry> {
    let data = match fs::read(dir.join("index.json")) {
        Ok(d) => d,
        Err(_) => return Vec::new(),
    };
    serde_json::from_slice(&data).unwrap_or_default()
}

pub fn write_index(dir: &Path, entries: &[IndexEntry]) -> Result<(), String> {
    let data = serde_json::to_vec_pretty(entries).map_err(|e| e.to_string())?;
    write_file_0600(&dir.join("index.json"), &data)
}

// ============================== sync-state.json ==============================

pub fn read_sync_state(root: &Path) -> SyncState {
    let data = match fs::read(root.join("sync-state.json")) {
        Ok(d) => d,
        Err(_) => return SyncState::new(),
    };
    serde_json::from_slice(&data).unwrap_or_default()
}

pub fn write_sync_state(root: &Path, state: &SyncState) -> Result<(), String> {
    let data = serde_json::to_vec_pretty(state).map_err(|e| e.to_string())?;
    write_file_0600(&root.join("sync-state.json"), &data)
}

// ============================== 邮件文件 ==============================

pub struct MessageRecord<'a> {
    pub uid: u32,
    pub from: &'a str,
    pub to: &'a str,
    pub cc: &'a str,
    pub date_unix: i64,
    pub subject: &'a str,
    pub folder_raw: &'a str,
    pub message_id: &'a str,
    pub references: &'a [String],
    pub seen: bool,
    pub flagged: bool,
    pub attachments: &'a [AttMeta],
    pub body_text: &'a str,
}

/// 写单封邮件文件，返回文件名（不含目录）。
pub fn write_message_file(dir: &Path, rec: &MessageRecord) -> Result<String, String> {
    let filename = format!(
        "{}_{}_{}.txt",
        if rec.uid > 0 { rec.uid.to_string() } else { format!("local-{}", &rec.message_id.trim_matches(|c| c == '<' || c == '>').replace(['@', '.'], "-")) },
        fmt_filename_time(rec.date_unix),
        subject_slug(rec.subject)
    );
    let mut flags = String::new();
    if rec.seen {
        flags.push_str("Seen ");
    }
    if rec.flagged {
        flags.push_str("Flagged");
    }
    let flags = flags.trim();
    let att_line = if rec.attachments.is_empty() {
        String::new()
    } else {
        rec.attachments
            .iter()
            .map(|a| format!("{} ({}, part {})", a.filename, fmt_size(a.size), a.part))
            .collect::<Vec<_>>()
            .join("; ")
    };
    let content = format!(
        "From: {from}\nTo: {to}\nCc: {cc}\nDate: {date}\nSubject: {subject}\nFolder: {folder}\nUID: {uid}\nMessage-ID: {mid}\nReferences: {refs}\nFlags: {flags}\nAttachments: {att}\n\n{body}",
        from = rec.from,
        to = rec.to,
        cc = rec.cc,
        date = fmt_datetime(rec.date_unix),
        subject = rec.subject,
        folder = rec.folder_raw,
        uid = rec.uid,
        mid = rec.message_id,
        refs = rec.references.join(" "),
        flags = flags,
        att = att_line,
        body = rec.body_text,
    );
    write_file_0600(&dir.join(&filename), content.as_bytes())?;
    Ok(filename)
}

/// HTML is a presentation cache; the .txt export remains plain text.
pub fn write_message_html(dir: &Path, file: &str, html: &str) -> Result<(), String> {
    write_file_0600(&dir.join(format!("{}.html", file)), html.as_bytes())
}

pub fn read_message_html(dir: &Path, file: &str) -> Option<String> {
    fs::read_to_string(dir.join(format!("{}.html", file))).ok()
}

pub fn remove_message_files(dir: &Path, file: &str) {
    let _ = fs::remove_file(dir.join(file));
    let _ = fs::remove_file(dir.join(format!("{}.html", file)));
}

// ============================== outbox ==============================

fn outbox_dir(root: &Path) -> PathBuf {
    root.join("outbox")
}

/// Serialize queue mutations across app processes as well as within the GUI.
pub fn lock_outbox(root: &Path) -> Result<std::fs::File, String> {
    let dir = outbox_dir(root);
    ensure_dir_0700(&dir)?;
    let mut options = OpenOptions::new();
    options.create(true).read(true).write(true).truncate(false);
    #[cfg(unix)]
    options.mode(0o600);
    let lock = options.open(dir.join(".lock")).map_err(|e| format!("打开队列锁失败：{}", e))?;
    lock.lock().map_err(|e| format!("锁定发件队列失败：{}", e))?;
    Ok(lock)
}

pub fn outbox_list(root: &Path) -> Vec<OutboxEntry> {
    let dir = outbox_dir(root);
    let rd = match fs::read_dir(&dir) {
        Ok(r) => r,
        Err(_) => return Vec::new(),
    };
    let mut out = Vec::new();
    for e in rd.flatten() {
        let p = e.path();
        if p.extension().map(|x| x == "json").unwrap_or(false) {
            if let Ok(data) = fs::read(&p) {
                if let Ok(entry) = serde_json::from_slice::<OutboxEntry>(&data) {
                    if !entry.completed && p.file_stem().and_then(|s| s.to_str()) == Some(entry.id.as_str())
                        && crate::approval::is_valid_entry_id(&entry.id) {
                        out.push(entry);
                    }
                }
            }
        }
    }
    out.sort_by_key(|e| e.created);
    out
}

pub fn outbox_write(root: &Path, entry: &OutboxEntry) -> Result<(), String> {
    let data = serde_json::to_vec_pretty(entry).map_err(|e| e.to_string())?;
    write_file_0600(&outbox_dir(root).join(format!("{}.json", entry.id)), &data)
}

pub fn outbox_finish(root: &Path, id: &str) -> Result<(), String> {
    if !crate::approval::is_valid_entry_id(id) { return Err("发件条目标识无效".into()); }
    outbox_write(root, &OutboxEntry { id: id.into(), completed: true, ..Default::default() })?;
    let _ = fs::remove_dir_all(outbox_att_dir(root, id));
    Ok(())
}

pub fn outbox_get(root: &Path, id: &str) -> Option<OutboxEntry> {
    if !crate::approval::is_valid_entry_id(id) { return None; }
    let data = fs::read(outbox_dir(root).join(format!("{}.json", id))).ok()?;
    serde_json::from_slice(&data).ok()
}

/// 标记一次发送失败：attempts+1、记录错误。
///
/// 必须从磁盘重读当前条目再写回，**不能**拿调用方手里的旧快照覆盖。
/// 快照里 smtp_done 恒为 false，而 SMTP 成功之后 try_send_entry 已经把磁盘上的
/// smtp_done 写成 true 了；用旧快照回写会把这个标记抹掉，下一轮重试就会把同一封
/// 邮件真的再发一遍（已发送文件夹的 append 恰好是这条路径上最容易失败的环节）。
pub fn outbox_mark_failed(root: &Path, id: &str, err: &str) {
    let Ok(_lock) = lock_outbox(root) else { return };
    if let Some(mut cur) = outbox_get(root, id).filter(|e| !e.completed) {
        cur.attempts += 1;
        cur.last_error = err.to_string();
        let _ = outbox_write(root, &cur);
    }
}

// ---- outbox 附件持久化：outbox/<id>.att/<index>_<sanitized-name> ----

pub fn outbox_att_dir(root: &Path, id: &str) -> PathBuf {
    outbox_dir(root).join(format!("{}.att", id))
}

pub fn sanitize_filename(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| if c == '/' || c == '\\' || c == '\0' { '_' } else { c })
        .collect();
    let s = s.trim().to_string();
    if s.is_empty() { "attachment".into() } else { s }
}

pub fn outbox_write_attachments(
    root: &Path,
    id: &str,
    files: &[(String, Vec<u8>)],
) -> Result<Vec<OutboxAtt>, String> {
    let mut metas = Vec::new();
    if files.is_empty() {
        return Ok(metas);
    }
    let dir = outbox_att_dir(root, id);
    for (i, (name, bytes)) in files.iter().enumerate() {
        let fname = format!("{}_{}", i, sanitize_filename(name));
        write_file_0600(&dir.join(&fname), bytes)?;
        metas.push(OutboxAtt { name: name.clone(), size: bytes.len() });
    }
    Ok(metas)
}

pub fn outbox_read_attachments(root: &Path, entry: &OutboxEntry) -> Result<Vec<(String, Vec<u8>)>, String> {
    let mut out = Vec::new();
    let dir = outbox_att_dir(root, &entry.id);
    for (i, meta) in entry.attachments.iter().enumerate() {
        let fname = format!("{}_{}", i, sanitize_filename(&meta.name));
        let data = fs::read(dir.join(&fname))
            .map_err(|e| format!("读取待发附件失败 {}：{}", meta.name, e))?;
        out.push((meta.name.clone(), data));
    }
    Ok(out)
}

// ============================== 通讯录（自动收集收件人） ==============================

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
pub struct Contact {
    pub name: String,
    pub email: String,
    pub count: u32,
}

fn contacts_path(root: &Path) -> PathBuf {
    root.join("contacts.json")
}

pub fn read_contacts(root: &Path) -> Vec<Contact> {
    let data = match fs::read(contacts_path(root)) {
        Ok(d) => d,
        Err(_) => return Vec::new(),
    };
    serde_json::from_slice(&data).unwrap_or_default()
}

pub fn write_contacts(root: &Path, contacts: &[Contact]) -> Result<(), String> {
    let data = serde_json::to_vec_pretty(contacts).map_err(|e| e.to_string())?;
    write_file_0600(&contacts_path(root), &data)
}

/// 解析 "张三 <a@b.c>, d@e.f" 形式为 (name, email) 列表。
pub fn parse_address_list(s: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for tok in s.split(|c| c == ',' || c == ';' || c == '，' || c == '；') {
        let tok = tok.trim().trim_matches('"');
        if tok.is_empty() {
            continue;
        }
        let (name, email) = if let (Some(l), Some(r)) = (tok.find('<'), tok.rfind('>')) {
            let name = tok[..l].trim().trim_matches('\'').to_string();
            (name, tok[l + 1..r].trim().to_string())
        } else {
            (String::new(), tok.to_string())
        };
        if !email.contains('@') {
            continue;
        }
        let name = if name.is_empty() {
            email.split('@').next().unwrap_or("").to_string()
        } else {
            name
        };
        out.push((name, email));
    }
    out
}

/// 成功发送后记录收件人，按 email 去重累计频次，上限 500。
pub fn record_sent_contacts(root: &Path, to: &str, cc: &str) {
    let mut contacts = read_contacts(root);
    for (name, email) in parse_address_list(to).into_iter().chain(parse_address_list(cc)) {
        let key = email.to_lowercase();
        if let Some(c) = contacts.iter_mut().find(|c| c.email.to_lowercase() == key) {
            c.count += 1;
            if !name.is_empty() && c.name != name {
                c.name = name;
            }
        } else {
            contacts.push(Contact { name, email, count: 1 });
        }
    }
    contacts.sort_by(|a, b| b.count.cmp(&a.count));
    contacts.truncate(500);
    let _ = write_contacts(root, &contacts);
}

// ============================== RFC2047 解码（用于 BODYSTRUCTURE 中的附件文件名） ==============================

pub fn rfc2047_decode(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(start) = rest.find("=?") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let q1 = match after.find('?') {
            Some(i) => i,
            None => {
                out.push_str(&rest[start..]);
                return out;
            }
        };
        let charset = &after[..q1];
        let after2 = &after[q1 + 1..];
        let q2 = match after2.find('?') {
            Some(i) => i,
            None => {
                out.push_str(&rest[start..]);
                return out;
            }
        };
        let enc = &after2[..q2];
        let after3 = &after2[q2 + 1..];
        let end = match after3.find("?=") {
            Some(i) => i,
            None => {
                out.push_str(&rest[start..]);
                return out;
            }
        };
        let payload = &after3[..end];
        let bytes: Option<Vec<u8>> = if enc.eq_ignore_ascii_case("B") {
            mail_parser::decoders::base64::base64_decode(payload.as_bytes())
        } else if enc.eq_ignore_ascii_case("Q") {
            let q = payload.replace('_', " ");
            mail_parser::decoders::quoted_printable::quoted_printable_decode(q.as_bytes())
        } else {
            None
        };
        match bytes {
            Some(b) => {
                let decoded = match mail_parser::decoders::charsets::map::charset_decoder(charset.as_bytes()) {
                    Some(f) => f(&b),
                    None => String::from_utf8_lossy(&b).into_owned(),
                };
                out.push_str(&decoded);
            }
            None => out.push_str(&rest[start..start + 2 + q1 + 1 + q2 + 1 + end + 2]),
        }
        rest = &after3[end + 2..];
    }
    out.push_str(rest);
    out
}

// ============================== 测试 ==============================

#[cfg(test)]
mod tests {
    use super::*;

    /// 回归：事件流与文件日志早前走 umask 默认权限（0644），
    /// 与本文件头声明的"目录 0700，文件 0600"约定不符。
    #[cfg(unix)]
    #[test]
    fn html_cache_roundtrip_and_cleanup() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("agentmail-html-{}", std::process::id()));
        ensure_dir_0700(&dir).unwrap();
        let file = "42_test.txt";
        write_file_0600(&dir.join(file), b"plain text").unwrap();
        let html = "<table><tr><td style=\"color:#222\">中文排版</td></tr></table>";
        assert!(read_message_html(&dir, file).is_none());
        write_message_html(&dir, file, html).unwrap();
        assert_eq!(read_message_html(&dir, file).as_deref(), Some(html));
        assert_eq!(fs::read_to_string(dir.join(file)).unwrap(), "plain text");
        assert_eq!(fs::metadata(dir.join(format!("{}.html", file))).unwrap().permissions().mode() & 0o777, 0o600);
        write_message_html(&dir, file, "").unwrap();
        assert_eq!(read_message_html(&dir, file), Some(String::new()));
        remove_message_files(&dir, file);
        assert!(!dir.join(file).exists());
        assert!(read_message_html(&dir, file).is_none());
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn test_append_and_write_are_0600() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("agentmail-perm-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let ap = dir.join("append.txt");
        // 先手工造一个 0644 的老文件，验证 mode 只在建文件时生效、之后仍要 chmod
        fs::write(&ap, "old").unwrap();
        fs::set_permissions(&ap, fs::Permissions::from_mode(0o644)).unwrap();
        let mut f = open_append_0600(&ap).unwrap();
        f.write_all(b"new").unwrap();
        drop(f);
        let mode = fs::metadata(&ap).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "已存在的 0644 文件也应被收紧到 0600，实际 {:o}", mode);
        // 新建文件同样是 0600
        let np = dir.join("fresh.txt");
        let mut f2 = open_append_0600(&np).unwrap();
        f2.write_all(b"x").unwrap();
        drop(f2);
        let mode2 = fs::metadata(&np).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode2, 0o600, "新建文件应为 0600，实际 {:o}", mode2);
        // write_file_0600 同样
        let wp = dir.join("w.txt");
        write_file_0600(&wp, b"data").unwrap();
        assert_eq!(fs::metadata(&wp).unwrap().permissions().mode() & 0o777, 0o600);
        let _ = fs::remove_dir_all(&dir);
    }

    /// 回归（astra 复核，最严重的一条）：SMTP 成功后 try_send_entry 已把磁盘上的
    /// smtp_done 置为 true；随后"追加到已发送"失败时，调用方若拿旧快照回写，
    /// 会把该标记抹成 false —— 下一轮重试就会把同一封邮件真的再发一遍。
    /// 这里直接验证 outbox_mark_failed 的行为：只动 attempts/last_error，
    /// 绝不回退 smtp_done。
    #[test]
    fn test_outbox_mark_failed_preserves_smtp_done() {
        let dir = std::env::temp_dir().join(format!("agentmail-smtp-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let entry = OutboxEntry {
            id: "11111111-1111-4111-8111-111111111111".into(), to: "a@b.com".into(), cc: String::new(), subject: "s".into(),
            body_text: "b".into(), body_html: String::new(), created: 1, attempts: 0,
            last_error: String::new(), message_id: "<m@x>".into(), smtp_done: false, smtp_inflight: false, completed: false,
            attachments: vec![], in_reply_to: String::new(), references: vec![],
        };
        outbox_write(&dir, &entry).unwrap();
        // 模拟 SMTP 成功后的落盘
        let mut sent = outbox_get(&dir, &entry.id).unwrap();
        sent.smtp_done = true;
        outbox_write(&dir, &sent).unwrap();
        // 随后"追加已发送"失败：用**旧快照**语义（attempts+1、记录错误）去标记
        outbox_mark_failed(&dir, &entry.id, "append to Sent failed");
        let after = outbox_get(&dir, &entry.id).unwrap();
        assert!(after.smtp_done, "smtp_done 必须保留为 true，否则重试会重复发信");
        assert_eq!(after.attempts, 1);
        assert_eq!(after.last_error, "append to Sent failed");
        // 再失败一次，标记仍在
        outbox_mark_failed(&dir, &entry.id, "again");
        let after2 = outbox_get(&dir, &entry.id).unwrap();
        assert!(after2.smtp_done);
        assert_eq!(after2.attempts, 2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_subject_slug() {
        assert_eq!(subject_slug("关于2027年度国家自然科学基金项目指南发布的预通知"), "关于2027年度国家自然科学基金项目指南发布的预通知");
        assert_eq!(subject_slug("[T-PAMI] Review Invitation: TPAMI-2026-09-3841"), "T-PAMI-Review-Invitation-TPAMI-2026-09-3");
        assert_eq!(subject_slug("!!! ???"), "no-subject");
        let long = "a".repeat(100);
        assert_eq!(subject_slug(&long).chars().count(), 40);
        assert_eq!(subject_slug(""), "no-subject");
        assert_eq!(subject_slug("Re: 你好 世界"), "Re-你好-世界");
    }

    #[test]
    fn test_folder_slug() {
        assert_eq!(folder_slug("inbox", "INBOX"), "inbox");
        assert_eq!(folder_slug("sent", "已发送"), "sent");
        assert_eq!(folder_slug("other", "论文 评审"), "论文-评审");
        assert_eq!(folder_slug("other", "***"), "other");
    }

    #[test]
    fn test_rfc2047() {
        // =?UTF-8?B?5rWL6K+V?= = 测试
        assert_eq!(rfc2047_decode("=?UTF-8?B?5rWL6K+V?=.pdf"), "测试.pdf");
        // Q encoding: =?UTF-8?Q?=E6=B5=8B=E8=AF=95?=
        assert_eq!(rfc2047_decode("=?UTF-8?Q?=E6=B5=8B=E8=AF=95?= report.txt"), "测试 report.txt");
        assert_eq!(rfc2047_decode("plain.txt"), "plain.txt");
        // 未知编码保持原样
        assert_eq!(rfc2047_decode("=?UTF-8?X?abcd?="), "=?UTF-8?X?abcd?=");
        // GBK base64: 附件 = uL28/g==
        assert_eq!(rfc2047_decode("=?GBK?B?uL28/g==?=.zip"), "附件.zip");
    }

    #[test]
    fn test_row_snippet() {
        assert_eq!(row_snippet("第一行\n第二行  第三行"), "第一行 第二行 第三行");
        assert_eq!(row_snippet("\n\n  \n"), "");
        let long = "a".repeat(200);
        let s = row_snippet(&long);
        assert!(s.ends_with('…'));
        assert_eq!(s.chars().count(), 121);
        // 多字节字符不截断
        let cjk = "中".repeat(200);
        let s2 = row_snippet(&cjk);
        assert_eq!(s2.chars().count(), 121);
    }

    #[test]
    fn test_fmt() {
        assert_eq!(fmt_size(500), "500 B");
        assert_eq!(fmt_size(2048), "2.0 KB");
        assert_eq!(fmt_size(10 * 1024 * 1024), "10.0 MB");
        assert!(!fmt_filename_time(0).is_empty());
    }

    #[test]
    fn test_outbox_attachment_roundtrip() {
        let dir = std::env::temp_dir().join(format!("hust-mail-outbox-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let entry = OutboxEntry {
            id: "11111111-1111-4111-8111-111111111111".into(),
            to: "a@b.com".into(),
            subject: "t".into(),
            attachments: vec![OutboxAtt { name: "报表 v1.pdf".into(), size: 4 }],
            ..Default::default()
        };
        let metas = outbox_write_attachments(&dir, &entry.id, &[("报表 v1.pdf".into(), vec![1, 2, 3, 4])]).unwrap();
        assert_eq!(metas.len(), 1);
        assert_eq!(metas[0].name, "报表 v1.pdf");
        let back = outbox_read_attachments(&dir, &entry).unwrap();
        assert_eq!(back, vec![("报表 v1.pdf".to_string(), vec![1, 2, 3, 4])]);
        outbox_finish(&dir, &entry.id).unwrap();
        assert!(outbox_get(&dir, &entry.id).unwrap().completed);
        assert!(outbox_list(&dir).is_empty());
        assert!(!outbox_att_dir(&dir, &entry.id).exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_parse_address_list() {
        let v = parse_address_list("张三 <zhang@example.invalid>, reviewer@example.invalid；lisi@x.com");
        assert!(v.contains(&("张三".to_string(), "zhang@example.invalid".to_string())));
        assert!(v.contains(&("reviewer".to_string(), "reviewer@example.invalid".to_string())));
        assert!(v.contains(&("lisi".to_string(), "lisi@x.com".to_string())));
        assert!(parse_address_list("not-an-email").is_empty());
    }

    #[test]
    fn test_contacts_dedup_count() {
        let dir = std::env::temp_dir().join(format!("hust-mail-contacts-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        record_sent_contacts(&dir, "a@b.com", "");
        record_sent_contacts(&dir, "张三 <a@b.com>", "c@d.com");
        let cs = read_contacts(&dir);
        assert_eq!(cs.len(), 2);
        let a = cs.iter().find(|c| c.email == "a@b.com").unwrap();
        assert_eq!(a.count, 2);
        assert_eq!(a.name, "张三");
        let _ = fs::remove_dir_all(&dir);
    }
}
