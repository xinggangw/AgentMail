// 增量 UID 同步引擎 + 附件按需取回 + 可靠发件队列
//
// 接收：SELECT 比较 UIDVALIDITY（变化则清空本地文件夹存储并全量重同步），
// UID FETCH <last_uid+1>:* 拉新（headers + BODYSTRUCTURE + 仅文本 MIME section），
// 并刷新最近 ~200 封的 FLAGS；每 30 分钟再做一次覆盖整个本地索引的全量 FLAGS 刷新，
// 让窗口外旧邮件在别处的已读/删除也能收敛。服务器的结构响应不可解析时，兼容模式逐封读取原始邮件。
//
// 发送：先写 outbox 落盘，再 SMTP；成功后追加 Sent 并写本地 sent 文件。
// SMTP 成功与 Sent 追加之间崩溃时，重试会再次 SMTP 投递（at-least-once，
// 收件人侧可能收到重复邮件，属标准取舍）；Sent 追加前用 Message-ID SEARCH 去重。

use agentmail_lib::folders::{self, FolderRecord};
use agentmail_lib::store::{self, AttMeta, IndexEntry, MessageRecord, OutboxEntry};
use agentmail_lib::{approval, events, log};
use crate::{list_folder_names, Creds, ImapSession, MailErr, MailResult};
use imap_proto::types::{BodyStructure, SectionPath};
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::path::Path;
use std::time::Instant;
use serde::Serialize;

const COMPATIBLE_INDEX_QUERY: &str = "(UID FLAGS)";
const BACKFILL_COUNT: u32 = 200;
const FLAG_REFRESH_WINDOW: u32 = 200;
/// 每隔多久做一次全量 FLAGS 刷新：窗口外的旧邮件在别处已读/删除后，本地也能收敛
const DEEP_FLAG_REFRESH_SECS: i64 = 30 * 60;
const HEADER_QUERY: &str =
    "(UID FLAGS BODY.PEEK[HEADER.FIELDS (FROM TO CC SUBJECT DATE MESSAGE-ID IN-REPLY-TO REFERENCES)] BODYSTRUCTURE)";

// ============================== BODYSTRUCTURE 分析 ==============================

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PartRef {
    pub section: String, // "" 表示非 multipart 整体（取 TEXT）
    pub encoding: String,
    pub charset: Option<String>,
}

#[derive(Default, Debug)]
pub struct PartPlan {
    pub plain: Option<PartRef>,
    pub html: Option<PartRef>,
    pub attachments: Vec<AttMeta>,
}

fn encoding_str(e: &imap_proto::types::ContentEncoding) -> String {
    use imap_proto::types::ContentEncoding::*;
    match e {
        SevenBit => "7bit".into(),
        EightBit => "8bit".into(),
        Binary => "binary".into(),
        Base64 => "base64".into(),
        QuotedPrintable => "quoted-printable".into(),
        Other(s) => s.to_string(),
    }
}

fn params_get<'a>(params: &imap_proto::types::BodyParams<'a>, key: &str) -> Option<&'a str> {
    params.as_ref()?.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)).map(|(_, v)| *v)
}

fn section_string(path: &[u32]) -> String {
    path.iter().map(|n| n.to_string()).collect::<Vec<_>>().join(".")
}

fn handle_leaf(
    common: &imap_proto::types::BodyContentCommon,
    other: &imap_proto::types::BodyContentSinglePart,
    path: &[u32],
    plan: &mut PartPlan,
) {
    let mime = format!("{}/{}", common.ty.ty.to_lowercase(), common.ty.subtype.to_lowercase());
    let filename = common
        .disposition
        .as_ref()
        .and_then(|d| params_get(&d.params, "filename"))
        .or_else(|| params_get(&common.ty.params, "name"))
        .map(|f| store::rfc2047_decode(f));
    let is_attachment = common
        .disposition
        .as_ref()
        .map(|d| d.ty.eq_ignore_ascii_case("attachment"))
        .unwrap_or(false)
        || filename.is_some();
    let section = section_string(path);

    if is_attachment {
        plan.attachments.push(AttMeta {
            part: section.clone(),
            filename: filename.unwrap_or_else(|| format!("附件 {}", plan.attachments.len() + 1)),
            mime,
            size: other.octets as usize,
        });
        return;
    }
    let pref = PartRef {
        section,
        encoding: encoding_str(&other.transfer_encoding),
        charset: params_get(&common.ty.params, "charset").map(|s| s.to_string()),
    };
    if mime == "text/plain" {
        if plan.plain.is_none() {
            plan.plain = Some(pref);
        }
    } else if mime == "text/html" {
        if plan.html.is_none() {
            plan.html = Some(pref);
        }
    } else if !mime.starts_with("text/") && !mime.starts_with("multipart/") {
        // 内联图片等：仅记录元数据
        plan.attachments.push(AttMeta {
            part: pref.section.clone(),
            filename: filename.unwrap_or_else(|| format!("附件 {}", plan.attachments.len() + 1)),
            mime,
            size: other.octets as usize,
        });
    }
}

fn walk_bs(bs: &BodyStructure, path: &mut Vec<u32>, plan: &mut PartPlan) {
    match bs {
        BodyStructure::Multipart { bodies, .. } => {
            for (i, child) in bodies.iter().enumerate() {
                path.push(i as u32 + 1);
                walk_bs(child, path, plan);
                path.pop();
            }
        }
        BodyStructure::Message { common, other, .. } => {
            // message/rfc822（转发附件邮件）整体视作附件
            handle_leaf(common, other, path, plan);
        }
        BodyStructure::Basic { common, other, .. } | BodyStructure::Text { common, other, .. } => {
            handle_leaf(common, other, path, plan);
        }
    }
}

pub fn analyze_bodystructure(bs: &BodyStructure) -> PartPlan {
    let mut plan = PartPlan::default();
    let mut path = Vec::new();
    walk_bs(bs, &mut path, &mut plan);
    plan
}

// ============================== 文本解码 ==============================

pub fn decode_transfer(bytes: &[u8], encoding: &str) -> Vec<u8> {
    if encoding.eq_ignore_ascii_case("base64") {
        mail_parser::decoders::base64::base64_decode(bytes).unwrap_or_else(|| bytes.to_vec())
    } else if encoding.eq_ignore_ascii_case("quoted-printable") {
        mail_parser::decoders::quoted_printable::quoted_printable_decode(bytes)
            .unwrap_or_else(|| bytes.to_vec())
    } else {
        bytes.to_vec()
    }
}

pub fn decode_text_part(bytes: &[u8], encoding: &str, charset: Option<&str>) -> String {
    let raw = decode_transfer(bytes, encoding);
    match charset {
        Some(cs) => match mail_parser::decoders::charsets::map::charset_decoder(cs.as_bytes()) {
            Some(f) => f(&raw),
            None => String::from_utf8_lossy(&raw).into_owned(),
        },
        None => String::from_utf8_lossy(&raw).into_owned(),
    }
}

fn section_path_for(section: &str) -> Option<SectionPath> {
    if section.is_empty() {
        return None; // 用 Fetch::text()
    }
    let parts: Vec<u32> = section.split('.').filter_map(|s| s.parse().ok()).collect();
    if parts.is_empty() {
        None
    } else {
        Some(SectionPath::Part(parts, None))
    }
}

/// fetch 查询中的 section 写法："" -> TEXT；"2" -> "2"
fn section_spec(section: &str) -> String {
    if section.is_empty() { "TEXT".into() } else { section.to_string() }
}

// ============================== 头部解析 ==============================

#[derive(Default, Clone)]
pub struct HeaderMeta {
    pub from_name: String,
    pub from_email: String,
    pub to: String,
    pub cc: String,
    pub subject: String,
    pub date_unix: i64,
    pub message_id: String,
    pub references: Vec<String>,
    pub in_reply_to: Option<String>,
}

fn fmt_addr(a: &mail_parser::Addr) -> String {
    let email = a.address().unwrap_or("");
    match a.name() {
        Some(n) if !n.is_empty() => format!("{} <{}>", n, email),
        _ => email.to_string(),
    }
}

pub(crate) fn fmt_address_list(addr: Option<&mail_parser::Address>) -> String {
    let mut parts: Vec<String> = Vec::new();
    match addr {
        Some(mail_parser::Address::List(list)) => {
            for a in list {
                parts.push(fmt_addr(a));
            }
        }
        Some(mail_parser::Address::Group(groups)) => {
            for g in groups {
                for a in &g.addresses {
                    parts.push(fmt_addr(a));
                }
            }
        }
        None => {}
    }
    parts.join(", ")
}

pub fn parse_headers(header: &[u8]) -> HeaderMeta {
    mail_parser::MessageParser::default().parse(header)
        .as_ref().map(header_meta).unwrap_or_default()
}

fn header_meta(msg: &mail_parser::Message<'_>) -> HeaderMeta {
    let mut m = HeaderMeta::default();
    if let Some(f) = msg.from().and_then(|a| a.first()) {
        m.from_email = f.address().unwrap_or("").to_string();
        m.from_name = f.name().unwrap_or("").to_string();
        if m.from_name.is_empty() {
            m.from_name = m.from_email.clone();
        }
    }
    m.to = fmt_address_list(msg.to());
    m.cc = fmt_address_list(msg.cc());
    m.subject = msg.subject().unwrap_or("").to_string();
    if m.subject.is_empty() {
        m.subject = "（无主题）".into();
    }
    m.date_unix = msg.date().map(|d| d.to_timestamp()).unwrap_or(0);
    m.message_id = msg.message_id().unwrap_or("").to_string();
    m.references = msg
        .header("References")
        .and_then(|h| h.as_text_list())
        .map(|l| l.iter().map(|s| s.to_string()).collect())
        .unwrap_or_default();
    m.in_reply_to = msg
        .header("In-Reply-To")
        .and_then(|h| h.as_text_list())
        .and_then(|l| l.first().map(|s| s.to_string()));
    m
}

// ============================== 文件夹同步 ==============================

// FolderRecord / folders.json 映射在 agentmail_lib::folders 中（CLI 共享）。
pub use agentmail_lib::folders::slug_for_folder;

struct NewMsg {
    uid: u32,
    seen: bool,
    flagged: bool,
    meta: HeaderMeta,
    plan: PartPlan,
}

fn structured_fetch_error(error: imap::error::Error) -> MailErr {
    let parse_failed = matches!(error, imap::error::Error::Parse(_));
    let mut error = MailErr::from(error).at_stage("读取邮件结构或正文片段");
    error.use_compatible_fetch = parse_failed;
    error
}

fn missing_section_error() -> MailErr {
    let mut error = MailErr::new("服务器未返回邮件正文片段");
    error.use_compatible_fetch = true;
    error
}

struct CompatibleMessage {
    meta: HeaderMeta,
    body_text: String,
    body_html: String,
    attachments: Vec<AttMeta>,
    flagged: bool,
    seen: bool,
}

/// One message at a time, and only after the structured request proved incompatible.
/// BODY.PEEK[] leaves the server's Seen flag untouched.
fn read_compatible_message<T: Read + Write>(
    session: &mut imap::Session<T>, uid: u32,
) -> MailResult<Option<CompatibleMessage>> {
    use mail_parser::MimeHeaders;
    let uids = uid.to_string();
    let result = session.uid_fetch(&uids, "(UID FLAGS BODY.PEEK[])")
        .map_err(|e| MailErr::from(e).at_stage("兼容模式读取邮件"))?;
    let Some(row) = result.iter().find(|f| f.uid == Some(uid) && f.body().is_some()) else {
        let present = session.uid_search(format!("UID {}", uid)).map_err(MailErr::from)?;
        if !present.contains(&uid) { return Ok(None); }
        return Err(MailErr::new(format!("兼容模式未收到邮件正文，UID {}", uid)));
    };
    let msg = mail_parser::MessageParser::default().parse(row.body().unwrap_or_default())
        .ok_or_else(|| MailErr::new(format!("兼容模式无法解析邮件，UID {}", uid)))?;
    let attachments = msg.attachments().enumerate().map(|(i, att)| {
        let mime = att.content_type().map(|t| format!("{}/{}", t.c_type, t.c_subtype.as_deref().unwrap_or("octet-stream")))
            .unwrap_or_else(|| "application/octet-stream".into());
        AttMeta {
            part: format!("idx:{}", i),
            filename: att.attachment_name().filter(|s| !s.is_empty()).map(str::to_string)
                .unwrap_or_else(|| format!("attachment-{}", i + 1)),
            mime,
            size: att.contents().len(),
            ..Default::default()
        }
    }).collect();
    Ok(Some(CompatibleMessage {
        meta: header_meta(&msg),
        body_text: msg.body_text(0).unwrap_or_default().into_owned(),
        body_html: msg.body_html(0).unwrap_or_default().into_owned(),
        attachments,
        flagged: row.flags().iter().any(|flag| matches!(flag, imap::types::Flag::Flagged)),
        seen: row.flags().iter().any(|flag| matches!(flag, imap::types::Flag::Seen)),
    }))
}

/// Fetch only headers/structure and the selected text sections, never attachment payloads.
pub(crate) fn read_message_plan(session: &mut ImapSession, uid: u32) -> MailResult<(HeaderMeta, PartPlan, bool)> {
    let fetches = session.uid_fetch(uid.to_string(), HEADER_QUERY).map_err(MailErr::from)?;
    let f = fetches.first().ok_or_else(|| MailErr::new("邮件不存在或已被删除"))?;
    let header = f.header().ok_or_else(|| MailErr::new("无法读取邮件头"))?;
    let bs = f.bodystructure().ok_or_else(|| MailErr::new("无法读取邮件结构"))?;
    let flagged = f.flags().iter().any(|fl| matches!(fl, imap::types::Flag::Flagged));
    Ok((parse_headers(header), analyze_bodystructure(bs), flagged))
}

fn message_body_query(plan: &PartPlan) -> Option<String> {
    let sections: Vec<String> = plan.plain.iter().chain(plan.html.iter())
        .map(|p| format!("BODY.PEEK[{}]", section_spec(&p.section))).collect();
    if sections.is_empty() { None } else { Some(format!("(UID {})", sections.join(" "))) }
}

pub(crate) fn read_message_bodies(session: &mut ImapSession, uid: u32, plan: &PartPlan) -> MailResult<(String, String)> {
    let query = match message_body_query(plan) { Some(query) => query, None => return Ok((String::new(), String::new())) };
    let fetches = session.uid_fetch(uid.to_string(), query).map_err(MailErr::from)?;
    let f = fetches.first().ok_or_else(|| MailErr::new("无法读取邮件正文"))?;
    let extract = |pref: &PartRef| -> MailResult<String> {
        let bytes = if pref.section.is_empty() { f.text() }
            else { section_path_for(&pref.section).and_then(|sp| f.section(&sp)) };
        let bytes = bytes.ok_or_else(|| MailErr::new("邮件正文片段缺失，请重试"))?;
        Ok(decode_text_part(bytes, &pref.encoding, pref.charset.as_deref()))
    };
    let html = plan.html.as_ref().map(extract).transpose()?.unwrap_or_default();
    let plain = plan.plain.as_ref().map(extract).transpose()?.unwrap_or_else(|| mail_parser::decoders::html::html_to_text(&html));
    Ok((plain, html))
}

fn process_batch<T: Read + Write>(
    session: &mut imap::Session<T>,
    dir: &Path,
    folder_raw: &str,
    batch: &[NewMsg],
    index: &mut Vec<IndexEntry>,
) -> MailResult<()> {
    if batch.is_empty() {
        return Ok(());
    }
    // 按所需 section 组合分组，同组一次 uid_fetch
    let mut groups: HashMap<(Option<String>, Option<String>), Vec<u32>> = HashMap::new();
    for m in batch {
        let key = (
            m.plan.plain.as_ref().map(|p| p.section.clone()),
            m.plan.html.as_ref().map(|p| p.section.clone()),
        );
        groups.entry(key).or_default().push(m.uid);
    }
    // uid -> (plain_text, html_text)
    let mut texts: HashMap<u32, (Option<String>, Option<String>)> = HashMap::new();
    for ((ps, hs), uids) in groups {
        if ps.is_none() && hs.is_none() {
            continue;
        }
        let mut sections: Vec<String> = Vec::new();
        if let Some(s) = &ps {
            sections.push(format!("BODY.PEEK[{}]", section_spec(s)));
        }
        if let Some(s) = &hs {
            sections.push(format!("BODY.PEEK[{}]", section_spec(s)));
        }
        let uid_set = uids.iter().map(|u| u.to_string()).collect::<Vec<_>>().join(",");
        let query = format!("(UID {})", sections.join(" "));
        let fetches = session.uid_fetch(uid_set, &query).map_err(structured_fetch_error)?;
        let plan_by_uid: HashMap<u32, &NewMsg> = batch.iter().map(|m| (m.uid, m)).collect();
        for f in fetches.iter() {
            let uid = match f.uid {
                Some(u) => u,
                None => continue,
            };
            let m = match plan_by_uid.get(&uid) {
                Some(m) => *m,
                None => continue,
            };
            let extract = |pref: &PartRef| -> Option<String> {
                let bytes: Option<&[u8]> = if pref.section.is_empty() {
                    f.text()
                } else {
                    section_path_for(&pref.section).and_then(|sp| f.section(&sp))
                };
                bytes.map(|b| decode_text_part(b, &pref.encoding, pref.charset.as_deref()))
            };
            let plain = m.plan.plain.as_ref().and_then(extract);
            let html = m.plan.html.as_ref().and_then(extract);
            let (cached_plain, cached_html) = texts.entry(uid).or_default();
            if plain.is_some() { *cached_plain = plain; }
            if html.is_some() { *cached_html = html; }
        }
    }
    // 写文件 + index（uid 升序写，最后统一排序）
    for m in batch {
        let (plain, html) = texts.remove(&m.uid).unwrap_or((None, None));
        if (m.plan.plain.is_some() && plain.is_none()) || (m.plan.html.is_some() && html.is_none()) {
            return Err(missing_section_error().at_stage(&format!("UID {}", m.uid)));
        }
        let body_text = match plain {
            Some(t) if !t.trim().is_empty() => t,
            _ => html.as_ref()
                .map(|h| mail_parser::decoders::html::html_to_text(&h))
                .unwrap_or_default(),
        };
        persist_synced_message(dir, folder_raw, m, index, &body_text, html.as_deref().unwrap_or(""))?;
    }
    Ok(())
}

fn persist_synced_message(
    dir: &Path, folder_raw: &str, m: &NewMsg, index: &mut Vec<IndexEntry>,
    body_text: &str, body_html: &str,
) -> MailResult<()> {
    let from = format!(
        "{} <{}>",
        m.meta.from_name, m.meta.from_email
    );
    let rec = MessageRecord {
        uid: m.uid,
        from: &from,
        to: &m.meta.to,
        cc: &m.meta.cc,
        date_unix: m.meta.date_unix,
        subject: &m.meta.subject,
        folder_raw,
        message_id: &m.meta.message_id,
        references: &m.meta.references,
        seen: m.seen,
        flagged: m.flagged,
        attachments: &m.plan.attachments,
        body_text,
    };
    {
        let file = store::write_message_file(dir, &rec).map_err(MailErr::new)?;
        // Cache an empty HTML value too: plain-only messages need no remote retry.
        if let Err(e) = store::write_message_html(dir, &file, body_html) {
            crate::log::log("warn", &format!("缓存邮件排版失败：{}", e));
        }
        if !index.iter().any(|e| e.uid == m.uid) {
            index.push(IndexEntry {
                uid: m.uid,
                file,
                from_name: m.meta.from_name.clone(),
                from_email: m.meta.from_email.clone(),
                subject: m.meta.subject.clone(),
                date_unix: m.meta.date_unix,
                seen: m.seen,
                seen_pending: false,
                flagged: m.flagged,
                has_attachments: !m.plan.attachments.is_empty(),
                attachments: m.plan.attachments.clone(),
                message_id: m.meta.message_id.clone(),
                in_reply_to: m.meta.in_reply_to.clone(),
                snippet: store::row_snippet(body_text),
            });
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Serialize)]
pub struct SyncProgress {
    pub folder_index: usize,
    pub folder_total: usize,
    pub examined: usize,
    pub messages: usize,
    pub compatible: bool,
    pub inbox: bool,
    pub committed: bool,
    pub elapsed_ms: u64,
}

fn commit_folder(
    root: &Path, dir: &Path, folder: &str, uidvalidity: u32, last_uid: u32,
    index: &mut [IndexEntry], state: &mut store::SyncState,
) -> MailResult<()> {
    index.sort_unstable_by(|a, b| b.uid.cmp(&a.uid));
    // Index first: on a failed cursor write the next run may reread, but cannot skip data.
    store::write_index(dir, index).map_err(MailErr::new)?;
    let flags_deep_synced_at = state.get(folder).map_or(0, |c| c.flags_deep_synced_at);
    state.insert(folder.to_owned(), store::FolderSyncState { uidvalidity, last_uid, flags_deep_synced_at });
    store::write_sync_state(root, state).map_err(MailErr::new)
}

/// 同步单个文件夹，返回 (新增数, 新邮件主题列表)（仅增量阶段计数；首次回填不计）。
fn sync_folder<T: Read + Write>(
    session: &mut imap::Session<T>,
    root: &Path,
    folder_raw: &str,
    kind: &str,
    compatible: bool,
    report: &dyn Fn(usize, usize, bool, bool),
) -> MailResult<(u32, Vec<String>)> {
    let mb = session.select(folder_raw).map_err(|e| MailErr::from(e).at_stage("打开邮件文件夹"))?;
    let uidvalidity = mb.uid_validity.unwrap_or(0);
    let slug = folders::stable_folder_slug(folder_raw, kind);
    let dir = store::folder_dir(root, &slug);
    store::ensure_dir_0700(&dir).map_err(MailErr::new)?;

    let mut sync_state = store::read_sync_state(root);
    let prev = sync_state.get(folder_raw).cloned().unwrap_or_default();
    let mut index = store::read_index(&dir);

    let new_generation = prev.uidvalidity != 0 && prev.uidvalidity != uidvalidity;
    let mut previous_files = if new_generation {
        std::mem::take(&mut index).into_iter().map(|e| e.file).collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    let last_uid = if new_generation { 0 } else { prev.last_uid };
    let legacy_intents = folders::seen_intent_dir(root, folder_raw);
    let intents = legacy_intents.join(format!("uidv-{uidvalidity}"));
    if new_generation {
        if let Ok(files) = std::fs::read_dir(&legacy_intents) {
            for file in files.flatten().filter(|file| file.file_name().to_string_lossy().parse::<u32>().is_ok()) {
                std::fs::remove_file(file.path()).map_err(|e| MailErr::new(format!("清除旧邮件标记失败：{e}")))?;
            }
        }
    }
    let cleanup_replaced = |index: &[IndexEntry], old: &mut Vec<String>| {
        if old.is_empty() { return; }
        let live_files: HashSet<_> = index.iter().map(|e| e.file.as_str()).collect();
        for file in old.drain(..) {
            if !live_files.contains(file.as_str()) { store::remove_message_files(&dir, &file); }
        }
    };

    let query = if compatible { COMPATIBLE_INDEX_QUERY } else { HEADER_QUERY };
    let map_fetch_error = |e| {
        if compatible { MailErr::from(e).at_stage("兼容模式获取邮件 UID") }
        else { structured_fetch_error(e) }
    };

    let fetched = if last_uid == 0 {
        let first = mb.exists.saturating_sub(BACKFILL_COUNT - 1).max(1);
        session.fetch(if mb.exists > 0 { format!("{}:{}", first, mb.exists) } else { String::new() }, query)
    } else {
        session.uid_fetch(format!("{}:*", last_uid.saturating_add(1)), query)
    }.map_err(map_fetch_error)?;

    let mut collected = Vec::new();
    let mut announced = 0;
    let mut announce = |messages: &[NewMsg]| {
        if last_uid == 0 { return; }
        for m in messages.iter().take(20).skip(announced) {
            events::emit(root, serde_json::json!({
                "event": "new_mail", "folder": slug, "uid": m.uid,
                "subject": m.meta.subject, "from": m.meta.from_email,
            }));
            announced += 1;
        }
    };
    if compatible {
        let mut uids: Vec<_> = fetched.iter().filter_map(|f| f.uid).filter(|&uid| uid > last_uid).collect();
        uids.sort_unstable();
        uids.dedup();
        let total = uids.len();
        report(0, total, true, false);
        let mut checkpoint_uid = last_uid;
        for (position, uid) in uids.into_iter().enumerate() {
            if let Some(mail) = read_compatible_message(session, uid)? {
                let m = NewMsg { uid, seen: mail.seen, flagged: mail.flagged, meta: mail.meta,
                    plan: PartPlan { attachments: mail.attachments, ..Default::default() } };
                persist_synced_message(&dir, folder_raw, &m, &mut index, &mail.body_text, &mail.body_html)?;
                collected.push(m);
            }
            let examined = position + 1;
            if examined == 1 || examined % 25 == 0 || examined == total {
                let uid = collected.last().map_or(last_uid, |m| m.uid);
                let committed = uid > checkpoint_uid;
                if committed {
                    commit_folder(root, &dir, folder_raw, uidvalidity, uid, &mut index, &mut sync_state)?;
                    cleanup_replaced(&index, &mut previous_files);
                    checkpoint_uid = uid;
                    announce(&collected);
                }
                report(examined, total, true, committed);
            }
        }
    } else {
        let mut expected = HashSet::new();
        for f in fetched.iter().filter(|f| f.uid.is_some_and(|uid| uid > last_uid)) {
            expected.extend(f.uid);
            if f.header().is_some() && f.bodystructure().is_some() {
                if let Some(m) = fetch_to_newmsg(f) { collected.push(m); }
            }
        }
        collected.sort_unstable_by_key(|m| m.uid);
        collected.dedup_by_key(|m| m.uid);
        // A separate unsolicited FLAGS update can be interleaved with the requested FETCH.
        if collected.len() != expected.len() {
            return Err(missing_section_error().at_stage("读取邮件元数据"));
        }
        let total = collected.len();
        report(0, total, false, false);
        let mut examined = 0;
        for chunk in collected.chunks(25) {
            process_batch(session, &dir, folder_raw, chunk, &mut index)?;
            examined += chunk.len();
            let uid = chunk.last().map_or(last_uid, |m| m.uid);
            commit_folder(root, &dir, folder_raw, uidvalidity, uid, &mut index, &mut sync_state)?;
            cleanup_replaced(&index, &mut previous_files);
            announce(&collected[..examined]);
            report(examined, total, false, true);
        }
    }
    let max_uid = collected.last().map_or(last_uid, |m| m.uid);
    let new_for_toast = if last_uid == 0 { 0 } else { collected.len() as u32 };
    let new_subjects = if last_uid == 0 { Vec::new() }
        else { collected.iter().map(|m| m.meta.subject.clone()).collect() };

    // ---- FLAGS 刷新（最近窗口），并剔除服务器已删除的本地条目 ----
    // 窗口只覆盖最近 FLAG_REFRESH_WINDOW 封；窗口外的旧邮件若在别处已读/删除，
    // 本地永远不会收敛。因此每 DEEP_FLAG_REFRESH_SECS 做一次覆盖整个索引的全量刷新。
    let mut index_changed = false;
    let mut deep_refreshed = false;
    if max_uid > 0 {
        let now = chrono::Local::now().timestamp();
        let deep_due = sync_state.get(folder_raw)
            .is_none_or(|c| now - c.flags_deep_synced_at >= DEEP_FLAG_REFRESH_SECS);
        let window_low = if max_uid > FLAG_REFRESH_WINDOW { max_uid - FLAG_REFRESH_WINDOW } else { 1 };
        let low = if deep_due { 1 } else { window_low };
        let fetches = match session.uid_fetch(format!("{}:*", low), "(UID FLAGS)") {
            Ok(f) => {
                deep_refreshed = deep_due;
                f
            }
            // 全量刷新失败时退回窗口刷新，避免大文件夹的一次抖动拖垮整个同步；
            // 不记录完成时间，下个周期重试全量刷新
            Err(e) if deep_due => {
                log::log("sync", &format!("folder={} event=deep_flags_fallback msg={}", folder_raw, MailErr::from(e).msg));
                session.uid_fetch(format!("{}:*", window_low), "(UID FLAGS)")
                    .map_err(|e| MailErr::from(e).at_stage("刷新邮件标记"))?
            }
            Err(e) => return Err(MailErr::from(e).at_stage("刷新邮件标记")),
        };
        if deep_refreshed {
            sync_state.entry(folder_raw.to_owned()).or_default().flags_deep_synced_at = now;
        }
        let mut present: HashSet<u32> = HashSet::new();
        let mut flags_map: HashMap<u32, (bool, bool)> = HashMap::new();
        for f in fetches.iter() {
            if let Some(uid) = f.uid {
                present.insert(uid);
                let seen = f.flags().iter().any(|fl| matches!(fl, imap::types::Flag::Seen));
                let flagged = f.flags().iter().any(|fl| matches!(fl, imap::types::Flag::Flagged));
                flags_map.insert(uid, (seen, flagged));
            }
        }
        let mut dropped_files: Vec<String> = Vec::new();
        index.retain(|e| {
            if e.uid >= low && !present.contains(&e.uid) {
                dropped_files.push(e.file.clone());
                false
            } else {
                true
            }
        });
        index_changed |= !dropped_files.is_empty();
        previous_files.extend(dropped_files);
        // 先把本地已读意图回推给服务器，再让服务器值自由覆盖。
        //
        // 只在 FLAGS 刷新窗口内处理不够：读信可能发生在任意时刻，条目也可能早于窗口。
        // 因此这里对全量索引里带 seen_pending 的条目补写 +FLAGS \Seen，
        // 写成功才清标记 —— 这样本地已读会最终收敛，而服务器侧后续被别的客户端
        // 改成未读时仍能正常同步下来（不再像 `server_seen || local_seen` 那样永久锁死）。
        let mut pending_seen: HashSet<_> = index.iter()
            .filter(|e| e.seen_pending && e.uid > 0).map(|e| e.uid).collect();
        for dir in [&intents, &legacy_intents] {
            if let Ok(files) = std::fs::read_dir(dir) {
                pending_seen.extend(files.flatten().filter_map(|f| f.file_name().to_str()?.parse::<u32>().ok()));
            }
        }
        for e in index.iter_mut().filter(|e| pending_seen.contains(&e.uid)) {
            let was = (e.seen, e.seen_pending);
            e.seen = true;
            match session.uid_store(e.uid.to_string(), "+FLAGS.SILENT (\\Seen)") {
                Ok(_) => {
                    e.seen_pending = false;
                    flags_map.entry(e.uid).and_modify(|flags| flags.0 = true);
                    let _ = std::fs::remove_file(intents.join(e.uid.to_string()));
                    let _ = std::fs::remove_file(legacy_intents.join(e.uid.to_string()));
                }
                Err(_) => e.seen_pending = true,
            }
            index_changed |= was != (e.seen, e.seen_pending);
        }

        for e in index.iter_mut() {
            if let Some((seen, flagged)) = flags_map.get(&e.uid) {
                // 带待回推标记的条目本地已读是权威值（刚写完服务器或还没写成功），
                // 不被这一轮读到的旧值覆盖
                if !e.seen_pending {
                    index_changed |= e.seen != *seen;
                    e.seen = *seen;
                }
                index_changed |= e.flagged != *flagged;
                e.flagged = *flagged;
            }
        }
    }

    let cursor_changed = sync_state.get(folder_raw).is_none_or(|cursor|
        cursor.uidvalidity != uidvalidity || cursor.last_uid != max_uid);
    // Preserve index.json's timestamp when polling finds no changes so search can reuse its cache.
    if cursor_changed || index_changed || deep_refreshed || !dir.join("index.json").is_file() {
        commit_folder(root, &dir, folder_raw, uidvalidity, max_uid, &mut index, &mut sync_state)?;
    }
    cleanup_replaced(&index, &mut previous_files);
    if last_uid != 0 && collected.len() > 20 {
        events::emit(root, serde_json::json!({
            "event": "new_mail_batch", "folder": slug, "count": collected.len(),
        }));
    }

    Ok((new_for_toast, new_subjects))
}

fn sync_folder_with_compatible_fetch<T: Read + Write>(
    session: &mut imap::Session<T>, root: &Path, name: &str, kind: &str,
    reconnect: impl FnOnce() -> MailResult<imap::Session<T>>,
    report: &dyn Fn(usize, usize, bool, bool),
) -> MailResult<(u32, Vec<String>)> {
    match sync_folder(session, root, name, kind, false, report) {
        Err(e) if e.use_compatible_fetch => {
            log::log("sync", &format!("folder={} event=compatible_fetch reason={}", name, e.msg));
            // A parse failure may leave the failed command's response unread.
            report(0, 0, true, false);
            *session = reconnect()?;
            sync_folder(session, root, name, kind, true, report)
        }
        result => result,
    }
}

/// Fill one bounded page of missing history without moving the incremental cursor.
pub fn backfill_history(session: &mut ImapSession, root: &Path, folder: &str) -> MailResult<u32> {
    let mailbox = session.select(folder).map_err(MailErr::from)?;
    let previous = store::read_sync_state(root);
    if previous.get(folder).map(|f| f.uidvalidity) != mailbox.uid_validity {
        return Err(MailErr::new("文件夹需要先完成普通同步，再补同步历史邮件"));
    }
    let dir = store::folder_dir(root, &folders::slug_for_folder(root, folder));
    let mut index = store::read_index(&dir);
    let cached: HashSet<_> = index.iter().map(|e| e.uid).collect();
    let mut missing: Vec<_> = session.uid_search("ALL").map_err(MailErr::from)?
        .into_iter().filter(|uid| !cached.contains(uid)).collect();
    missing.sort_unstable_by(|a, b| b.cmp(a));
    missing.truncate(BACKFILL_COUNT as usize);
    let before = index.len();
    for group in missing.chunks(50) {
        let uids = group.iter().map(u32::to_string).collect::<Vec<_>>().join(",");
        let fetched = session.uid_fetch(uids, HEADER_QUERY).map_err(MailErr::from)?;
        let batch = fetched.iter().filter_map(fetch_to_newmsg).collect::<Vec<_>>();
        process_batch(session, &dir, folder, &batch, &mut index)?;
    }
    index.sort_unstable_by(|a, b| b.uid.cmp(&a.uid));
    store::write_index(&dir, &index).map_err(MailErr::new)?;
    Ok((index.len() - before) as u32)
}

fn fetch_to_newmsg(f: &imap::types::Fetch) -> Option<NewMsg> {
    let uid = f.uid?;
    let flags = f.flags();
    let seen = flags.iter().any(|fl| matches!(fl, imap::types::Flag::Seen));
    let flagged = flags.iter().any(|fl| matches!(fl, imap::types::Flag::Flagged));
    let meta = parse_headers(f.header().unwrap_or(&[]));
    let plan = f
        .bodystructure()
        .map(analyze_bodystructure)
        .unwrap_or_default();
    Some(NewMsg { uid, seen, flagged, meta, plan })
}

// ============================== 发件队列 ==============================

/// 头字段值安全化（防 CRLF 注入）。
pub fn sanitize_header_value(s: &str) -> String {
    s.replace(['\r', '\n'], "")
}

fn build_message_raw(creds: &Creds, entry: &OutboxEntry, atts: &[(String, Vec<u8>)]) -> Result<Vec<u8>, String> {
    let html = if entry.body_html.is_empty() { None } else { Some(entry.body_html.as_str()) };
    let message = crate::build_rfc822(&creds.email, &entry.to, &entry.cc, &entry.subject, &entry.body_text, html, atts)?;
    let formatted = message.formatted();
    let mut head = format!("Message-ID: {}\r\n", sanitize_header_value(&entry.message_id));
    if !entry.in_reply_to.is_empty() {
        head.push_str(&format!("In-Reply-To: {}\r\n", sanitize_header_value(&entry.in_reply_to)));
    }
    if !entry.references.is_empty() {
        let refs = entry.references.iter().map(|r| sanitize_header_value(r)).collect::<Vec<_>>().join(" ");
        head.push_str(&format!("References: {}\r\n", refs));
    }
    let mut raw = head.into_bytes();
    raw.extend_from_slice(&formatted);
    Ok(raw)
}

fn smtp_send(creds: &Creds, envelope: &lettre::address::Envelope, raw: &[u8]) -> Result<(), (String, bool)> {
    use lettre::transport::smtp::authentication::Credentials;
    use lettre::{SmtpTransport, Transport};
    let password = match &creds.oauth {
        Some(auth) => auth.access().map_err(|e| (e, true))?,
        None => creds.password.clone(),
    };
    let smtp_creds = Credentials::new(creds.email.clone(), password);
    let tls = lettre::transport::smtp::client::TlsParameters::new(creds.smtp_host.clone())
        .map_err(|e| (format!("TLS 初始化失败：{}", e), true))?;
    // 465 等端口是隐式 TLS；25/587 先建立连接再通过 STARTTLS 升级。
    let tls_kind = if matches!(creds.smtp_port, 25 | 587) {
        lettre::transport::smtp::client::Tls::Required(tls)
    } else {
        lettre::transport::smtp::client::Tls::Wrapper(tls)
    };
    let mut builder = SmtpTransport::builder_dangerous(&creds.smtp_host)
        .port(creds.smtp_port)
        .tls(tls_kind)
        .credentials(smtp_creds)
        .timeout(Some(crate::IO_TIMEOUT));
    if creds.oauth.is_some() {
        builder = builder.authentication(vec![lettre::transport::smtp::authentication::Mechanism::Xoauth2]);
    }
    let mailer = builder.build();
    mailer.send_raw(envelope, raw).map_err(|e| {
        let s = e.to_string();
        let message = if s.contains("535") || s.to_lowercase().contains("auth") {
            "认证失败：SMTP 登录被拒绝".to_string()
        } else if e.is_permanent() || e.is_transient() {
            format!("SMTP 服务器拒绝发送：{}", s)
        } else {
            format!("SMTP 投递结果未知，请核对后再操作：{}", s)
        };
        (message, e.is_permanent() || e.is_transient())
    })?;
    Ok(())
}

fn persist_smtp_attempt(
    root: &Path,
    entry: &OutboxEntry,
    send: impl FnOnce() -> Result<(), (String, bool)>,
) -> MailResult<bool> {
    if entry.smtp_done { return Ok(false); }
    if entry.smtp_inflight { return Err(MailErr::new("SMTP 投递结果未知，请先核对发件记录")); }
    let mut updated = entry.clone();
    updated.smtp_inflight = true;
    store::outbox_write(root, &updated).map_err(MailErr::new)?;
    if let Err((error, rejected)) = send() {
        if rejected {
            updated.smtp_inflight = false;
            store::outbox_write(root, &updated).map_err(MailErr::new)?;
        }
        log::log("send", &format!("event=smtp result=err id={} msg={}", entry.id, error));
        return Err(MailErr::new(error));
    }
    updated.smtp_done = true;
    updated.smtp_inflight = false;
    store::outbox_write(root, &updated).map_err(MailErr::new)?;
    Ok(true)
}

/// 在 IMAP 会话锁内从磁盘认领当前条目，避免使用等待期间已失效的快照。
pub fn try_send_entry(
    session: &mut ImapSession,
    creds: &Creds,
    root: &Path,
    id: &str,
    confirmed_unknown: bool,
) -> Result<bool, MailErr> {
    let _queue = store::lock_outbox(root).map_err(MailErr::new)?;
    let Some(mut entry) = store::outbox_get(root, id) else { return Ok(false) };
    if entry.completed { return Ok(false); }
    if entry.smtp_inflight && !entry.smtp_done {
        if !confirmed_unknown {
            return Err(MailErr::new("SMTP 投递结果未知，请先核对发件记录"));
        }
        entry.smtp_inflight = false; // Persist the new attempt only when SMTP is ready.
    }
    let entry = &entry;
    // 附件字节从磁盘恢复（后台重试不丢附件）
    let atts = store::outbox_read_attachments(root, entry).map_err(|e| {
        log::log("send", &format!("event=attach_load result=err id={} msg={}", entry.id, e));
        MailErr::new(e)
    })?;
    let html = if entry.body_html.is_empty() { None } else { Some(entry.body_html.as_str()) };
    let message = crate::build_rfc822(&creds.email, &entry.to, &entry.cc, &entry.subject, &entry.body_text, html, &atts)
        .map_err(MailErr::new)?;
    let envelope = message.envelope().clone();
    let raw = build_message_raw(creds, entry, &atts).map_err(MailErr::new)?;

    if persist_smtp_attempt(root, entry, || smtp_send(creds, &envelope, &raw))? {
        store::record_sent_contacts(root, &entry.to, &entry.cc);
    }

    // 追加到已发送（带去重）
    let sent_folder = crate::find_folder_by_kind(session, "sent")?;
    if let Some(sent) = sent_folder {
        session.select(&sent).map_err(MailErr::from)?;
        let query = format!("HEADER Message-ID \"{}\"", entry.message_id);
        // 一次 SEARCH 同时用于去重与取 UID：命中就复用其最大 UID，不必再查第二遍
        let found = session.uid_search(&query).map_err(MailErr::from)?;
        if found.is_empty() {
            session.append_with_flags(&sent, &raw, &[imap::types::Flag::Seen])
                .map_err(MailErr::from)?;
        }
        // 已发送目录由普通同步写入，保留实际附件元数据和游标顺序。
    }
    store::outbox_finish(root, id).map_err(MailErr::new)?;
    // 事件：发送成功
    events::emit(root, serde_json::json!({
        "event": "sent", "to": entry.to, "subject": entry.subject, "message_id": entry.message_id,
    }));
    Ok(true)
}

/// 处理全部待发条目，返回 (成功数, 失败数)。
pub fn process_outbox(session: &mut ImapSession, creds: &Creds, root: &Path) -> (u32, u32) {
    let mut sent = 0u32;
    let mut failed = 0u32;
    for entry in store::outbox_list(root) {
        if entry.smtp_inflight && !entry.smtp_done { continue; }
        match try_send_entry(session, creds, root, &entry.id, false) {
            Ok(true) => { sent += 1; }
            Ok(false) => {}
            Err(e) => {
                // 只能从磁盘重读后标记失败：用 entry 旧快照回写会把
                // try_send_entry 已置位的 smtp_done 抹成 false，导致重试时重复发信
                store::outbox_mark_failed(root, &entry.id, &e.msg);
                failed += 1;
                // 失败也要发事件：早前只有成功路径有信号，agent 盯着
                // `events --follow` 等发送结果时，失败的条目完全静默。
                // attempts 从磁盘重读后的条目取，反映累计失败次数。
                let attempts = store::outbox_get(root, &entry.id).map(|x| x.attempts).unwrap_or(entry.attempts + 1);
                events::emit(root, serde_json::json!({
                    "event": "send_failed", "to": entry.to, "subject": entry.subject,
                    "attempts": attempts, "error": e.msg,
                }));
            }
        }
    }
    (sent, failed)
}

// ============================== 会话线程聚合 ==============================

/// 主题归一化：循环剥离 Re:/Fwd:/回复:/转发: 等前缀（中英文、冒号全半角），小写。
pub fn normalize_subject(s: &str) -> String {
    let mut t = s.trim().to_lowercase();
    loop {
        let before = t.clone();
        for p in ["re:", "fwd:", "fw:", "回复:", "转发:", "答复:", "回复：", "转发：", "答复：", "复："] {
            if let Some(rest) = t.strip_prefix(p) {
                t = rest.trim().to_string();
            }
        }
        if t == before {
            break;
        }
    }
    t
}

/// 线程分组：message_id/in_reply_to 链优先，其次归一化主题。并查集实现。
/// 返回：每组内部按时间升序；组间按组内最新消息时间降序。
pub fn group_threads(entries: &[IndexEntry]) -> Vec<Vec<IndexEntry>> {
    let n = entries.len();
    if n == 0 {
        return Vec::new();
    }
    let mut parent: Vec<usize> = (0..n).collect();
    fn find(parent: &mut Vec<usize>, i: usize) -> usize {
        let mut r = i;
        while parent[r] != r {
            r = parent[r];
        }
        let mut c = i;
        while parent[c] != r {
            let nx = parent[c];
            parent[c] = r;
            c = nx;
        }
        r
    }
    fn union(parent: &mut Vec<usize>, a: usize, b: usize) {
        let ra = find(parent, a);
        let rb = find(parent, b);
        if ra != rb {
            parent[rb] = ra;
        }
    }
    let mut id_map: HashMap<&str, usize> = HashMap::new();
    let mut subj_map: HashMap<String, usize> = HashMap::new();
    // 先把 message_id → 下标 全量建好再 union。
    // 单遍写法下，id_map 只含"已处理过"的条目；而 index 是 UID 降序（新邮件在前），
    // 于是 e[i] 指向的父邮件（更旧、在 i 之后）必然查不到，In-Reply-To 链整条丢失。
    for (i, e) in entries.iter().enumerate() {
        if !e.message_id.is_empty() {
            id_map.entry(e.message_id.as_str()).or_insert(i);
        }
    }
    for (i, e) in entries.iter().enumerate() {
        if !e.message_id.is_empty() {
            if let Some(&p) = id_map.get(e.message_id.as_str()) {
                if p != i {
                    union(&mut parent, i, p);
                }
            }
        }
        if let Some(irt) = &e.in_reply_to {
            if let Some(&p) = id_map.get(irt.as_str()) {
                if p != i {
                    union(&mut parent, i, p);
                }
            }
        }
        let norm = normalize_subject(&e.subject);
        if !norm.is_empty() {
            if let Some(&p) = subj_map.get(&norm) {
                union(&mut parent, i, p);
            } else {
                subj_map.insert(norm, i);
            }
        }
    }
    let mut groups: HashMap<usize, Vec<IndexEntry>> = HashMap::new();
    for (i, e) in entries.iter().enumerate() {
        let r = find(&mut parent, i);
        groups.entry(r).or_default().push(e.clone());
    }
    let mut out: Vec<Vec<IndexEntry>> = groups.into_values().collect();
    for g in out.iter_mut() {
        g.sort_by(|a, b| a.date_unix.cmp(&b.date_unix).then(a.uid.cmp(&b.uid)));
    }
    out.sort_by(|a, b| {
        let ka = a.last().map(|e| (e.date_unix, e.uid)).unwrap_or((0, 0));
        let kb = b.last().map(|e| (e.date_unix, e.uid)).unwrap_or((0, 0));
        kb.cmp(&ka)
    });
    out
}

#[derive(Serialize)]
pub struct ThreadMeta {
    pub thread_key: String,
    pub count: usize,
    pub uid: u32,
    pub from_name: String,
    pub from_email: String,
    pub subject: String,
    pub date_unix: i64,
    pub participants: Vec<String>,
    pub has_unread: bool,
    pub seen: bool,
    pub flagged: bool,
    pub uids: Vec<u32>,
    /// 列表行摘要（正文首行预览），取线程最新一封
    pub snippet: String,
}

/// 分组 →（可选未读过滤）→ 线程级分页 → ThreadMeta。
pub fn build_thread_metas(
    entries: &[IndexEntry],
    unread_only: bool,
    offset: usize,
    limit: usize,
) -> Vec<ThreadMeta> {
    let mut groups = group_threads(entries);
    if unread_only {
        groups.retain(|g| g.iter().any(|e| !e.seen));
    }
    groups
        .into_iter()
        .skip(offset)
        .take(limit)
        .map(|g| {
            let latest = g.last().unwrap();
            let mut participants: Vec<String> = Vec::new();
            for e in &g {
                let name = if e.from_name.is_empty() { e.from_email.clone() } else { e.from_name.clone() };
                if !name.is_empty() && !participants.contains(&name) {
                    participants.push(name);
                }
            }
            if participants.len() > 3 {
                let extra = participants.len() - 3;
                participants.truncate(3);
                participants.push(format!("等{}人", extra));
            }
            let key = g
                .iter()
                .find(|e| !e.message_id.is_empty())
                .map(|e| e.message_id.clone())
                .unwrap_or_else(|| format!("subj:{}", normalize_subject(&latest.subject)));
            ThreadMeta {
                thread_key: key,
                count: g.len(),
                uid: latest.uid,
                from_name: latest.from_name.clone(),
                from_email: latest.from_email.clone(),
                subject: latest.subject.clone(),
                date_unix: latest.date_unix,
                participants,
                has_unread: g.iter().any(|e| !e.seen),
                seen: g.iter().all(|e| e.seen),
                flagged: g.iter().any(|e| e.flagged),
                uids: g.iter().map(|e| e.uid).collect(),
                snippet: latest.snippet.clone(),
            }
        })
        .collect()
}

// ============================== 账号级同步 ==============================

#[derive(Serialize)]
pub struct SyncOutcome {
    pub new_messages: u32,
    pub outbox_sent: u32,
    pub outbox_failed: u32,
    pub synced_at: i64,
    pub new_subjects: Vec<String>,
    pub failed_folders: Vec<String>,
}

pub fn sync_account_in_session(
    session: &mut ImapSession,
    creds: &Creds,
    root: &Path,
    report: &dyn Fn(SyncProgress),
) -> MailResult<SyncOutcome> {
    let sync_t0 = Instant::now();
    let folders = list_folder_names(session)?;
    // 更新文件夹映射（raw name -> slug/kind/display）
    let recs: Vec<FolderRecord> = folders
        .iter()
        .map(|(name, kind, _)| FolderRecord {
            name: name.clone(),
            kind: kind.clone(),
            display_name: folders::folder_display_name(kind, name),
            slug: folders::stable_folder_slug(name, kind),
        })
        .collect();
    folders::migrate_folder_map(root, &recs).map_err(MailErr::new)?;

    let mut new_total = 0u32;
    let mut failed_folders = Vec::new();
    let mut new_subjects: Vec<String> = Vec::new();
    let mut selectable: Vec<_> = folders.iter().filter(|(_, kind, _)| kind != "virtual").collect();
    selectable.sort_by_key(|(_, kind, _)| kind != "inbox");
    let mut outbox = None;
    let mut first_inbox_logged = false;
    let folder_total = selectable.len();
    for (position, (name, kind, _)) in selectable.into_iter().enumerate() {
        if position == 1 { outbox = Some(process_outbox(session, creds, root)); }
        let t = Instant::now();
        let first_batch = std::cell::Cell::new(false);
        let report_folder = |examined, messages, compatible, committed| {
            let elapsed_ms = sync_t0.elapsed().as_millis() as u64;
            let inbox = kind == "inbox";
            if inbox && committed && !first_batch.replace(true) && !first_inbox_logged {
                log::log("sync", &format!("event=first_inbox_batch elapsed_ms={}", elapsed_ms));
            }
            report(SyncProgress {
                folder_index: position + 1, folder_total, examined, messages,
                compatible, inbox, committed, elapsed_ms,
            });
        };
        report_folder(0, 0, false, false);
        match sync_folder_with_compatible_fetch(session, root, name, kind, || {
            crate::imap_connect(creds).map_err(MailErr::new)
        }, &report_folder) {
            Ok((n, subjects)) => {
                log::log("sync", &format!("folder={} result=ok new={} elapsed_ms={}", name, n, t.elapsed().as_millis()));
                new_total += n;
                new_subjects.extend(subjects);
            }
            Err(e) => {
                log::log("sync", &format!("folder={} result=err elapsed_ms={} msg={}", name, t.elapsed().as_millis(), e.msg));
                if e.retryable {
                    return Err(e); // 交给外层重连重试
                }
                failed_folders.push(name.clone());
            }
        }
        first_inbox_logged |= first_batch.get();
    }
    let (outbox_sent, outbox_failed) = outbox.unwrap_or_else(|| process_outbox(session, creds, root));
    log::log("sync", &format!("event=outbox sent={} failed={}", outbox_sent, outbox_failed));

    // 拾取 agent 投递的草稿（drop → approval）；应用未运行时投递累积，此处统一接管
    let picked = approval::scan_drops(root);
    for p in &picked {
        log::log("approval", &format!("event=draft_pending id={} subject={}", p.id, p.subject));
        events::emit(root, serde_json::json!({
            "event": "draft_pending", "id": p.id, "subject": p.subject, "to": p.to, "source": p.source,
        }));
    }

    events::emit(root, serde_json::json!({
        "event": "sync", "ok": failed_folders.is_empty(), "failed_folders": failed_folders, "new": new_total, "outbox_sent": outbox_sent,
        "outbox_failed": outbox_failed, "drafts_pending": picked.len(),
        "duration_ms": sync_t0.elapsed().as_millis() as u64,
    }));
    Ok(SyncOutcome {
        new_messages: new_total,
        outbox_sent,
        outbox_failed,
        synced_at: chrono::Local::now().timestamp(),
        new_subjects: new_subjects.into_iter().take(3).collect(),
        failed_folders,
    })
}

// ============================== 测试 ==============================

#[cfg(test)]
mod tests {
    use super::*;
    use imap_proto::types::{BodyContentCommon, BodyContentSinglePart, ContentEncoding, ContentType};

    struct ImapTranscript {
        response: std::io::Cursor<Vec<u8>>,
        commands: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
    }

    impl Read for ImapTranscript {
        fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> { self.response.read(bytes) }
    }

    impl Write for ImapTranscript {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.commands.lock().unwrap().write(bytes)
        }
        fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
    }

    fn inbox_session(transcript: &str) -> (imap::Session<ImapTranscript>, std::sync::Arc<std::sync::Mutex<Vec<u8>>>) {
        let responses = format!("* OK ready\r\na1 OK login\r\n* 1 EXISTS\r\n* OK [UIDVALIDITY 1] valid\r\na2 OK selected\r\n{}", transcript);
        let commands = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut client = imap::Client::new(ImapTranscript {
            response: std::io::Cursor::new(responses.into_bytes()), commands: commands.clone(),
        });
        client.read_greeting().unwrap();
        (client.login("fixture", "fixture").map_err(|(e, _)| e).unwrap(), commands)
    }

    fn inbox_watermark(root: &Path) -> u32 {
        store::read_sync_state(root)["INBOX"].last_uid
    }

    #[test]
    fn invalid_bodystructure_falls_back_to_read_only_mime_fetch() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let state = HashMap::from([("INBOX".into(), store::FolderSyncState { uidvalidity: 1, last_uid: 40, flags_deep_synced_at: i64::MAX })]);
        store::write_sync_state(root, &state).unwrap();

        let (mut structured, commands) = inbox_session("* 1 FETCH (UID 41 BODYSTRUCTURE (invalid))\r\na3 OK finished\r\n");
        let body = concat!(
            "From: Test Sender <fixture@example.invalid>\r\n",
            "Subject: New mail fixture\r\n",
            "MIME-Version: 1.0\r\n",
            "Content-Type: multipart/mixed; boundary=example\r\n\r\n",
            "--example\r\nContent-Type: text/plain\r\n\r\nRecovered message\r\n",
            "--example\r\nContent-Type: application/octet-stream\r\n",
            "Content-Disposition: attachment; filename=sample.bin\r\n",
            "Content-Transfer-Encoding: base64\r\n\r\neHl6\r\n--example--\r\n"
        );
        let response = format!(
            "* 1 FETCH (UID 41 FLAGS ())\r\na3 OK index\r\n* 1 FETCH (UID 41 FLAGS () BODY[] {{{}}}\r\n{})\r\na4 OK message\r\n* 1 FETCH (UID 41 FLAGS ())\r\na5 OK flags\r\n",
            body.len(), body,
        );
        let (compatible, compat_commands) = inbox_session(&response);
        let progress = std::cell::RefCell::new(Vec::new());
        let (count, _) = sync_folder_with_compatible_fetch(
            &mut structured, root, "INBOX", "inbox", || Ok(compatible),
            &|done, total, compatible, committed| progress.borrow_mut().push((done, total, compatible, committed)),
        ).unwrap();
        assert_eq!(*progress.borrow(), vec![(0, 0, true, false), (0, 1, true, false), (1, 1, true, true)]);
        assert_eq!(count, 1);
        assert_eq!(inbox_watermark(root), 41);
        let index = store::read_index(&root.join("inbox"));
        assert_eq!(index.len(), 1);
        assert!(!index[0].seen);
        assert_eq!(index[0].attachments[0].part, "idx:0");
        assert_eq!(index[0].attachments[0].filename, "sample.bin");
        assert!(std::fs::read_to_string(root.join("inbox").join(&index[0].file)).unwrap().contains("Recovered message"));
        assert!(String::from_utf8_lossy(&commands.lock().unwrap()).contains("BODYSTRUCTURE"));
        let bytes = compat_commands.lock().unwrap();
        let requests = String::from_utf8_lossy(&bytes);
        assert!(requests.contains("UID FETCH 41 (UID FLAGS BODY.PEEK[])"));
        assert!(!requests.contains("UID STORE"));
    }

    #[test]
    fn compatible_fetch_failure_keeps_the_saved_watermark() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let state = HashMap::from([("INBOX".into(), store::FolderSyncState { uidvalidity: 1, last_uid: 40, flags_deep_synced_at: i64::MAX })]);
        store::write_sync_state(root, &state).unwrap();
        let (mut original, _) = inbox_session("* 1 FETCH (UID 41 BODYSTRUCTURE (invalid))\r\na3 OK finished\r\n");
        let (replacement, _) = inbox_session("* 1 FETCH (UID 41 FLAGS ())\r\na3 OK index\r\na4 NO read failed\r\n");
        assert!(sync_folder_with_compatible_fetch(&mut original, root, "INBOX", "inbox", || Ok(replacement), &|_, _, _, _| {}).is_err());
        assert_eq!(inbox_watermark(root), 40);
    }

    #[test]
    fn interrupted_inbox_resumes_after_the_first_durable_message() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let state = HashMap::from([("INBOX".into(), store::FolderSyncState { uidvalidity: 1, last_uid: 40, flags_deep_synced_at: i64::MAX })]);
        store::write_sync_state(root, &state).unwrap();
        let body = "From: Tester <tester@example.invalid>\r\nSubject: Fixture\r\n\r\nBody\r\n";
        let message = |uid| format!("* 1 FETCH (UID {uid} FLAGS () BODY[] {{{}}}\r\n{body})\r\na4 OK message\r\n", body.len());
        let first = format!("* 1 FETCH (UID 41 FLAGS ())\r\n* 2 FETCH (UID 42 FLAGS ())\r\na3 OK index\r\n{}a5 NO read failed\r\n", message(41));
        let (mut interrupted, _) = inbox_session(&first);
        let saved = std::cell::Cell::new(0);
        assert!(sync_folder(&mut interrupted, root, "INBOX", "inbox", true, &|_, _, _, committed| {
            if committed { saved.set(inbox_watermark(root)); }
        }).is_err());
        assert_eq!(saved.get(), 41);
        let journal = std::fs::read_to_string(events::events_path(root)).unwrap();
        assert!(journal.contains("\"event\":\"new_mail\"") && journal.contains("\"uid\":41"));
        assert_eq!(store::read_index(&root.join("inbox")).iter().map(|e| e.uid).collect::<Vec<_>>(), vec![41]);

        let next = format!("* 2 FETCH (UID 42 FLAGS ())\r\na3 OK index\r\n{}* 1 FETCH (UID 41 FLAGS ())\r\n* 2 FETCH (UID 42 FLAGS ())\r\na5 OK flags\r\n", message(42));
        let (mut resumed, commands) = inbox_session(&next);
        sync_folder(&mut resumed, root, "INBOX", "inbox", true, &|_, _, _, _| {}).unwrap();
        assert_eq!(inbox_watermark(root), 42);
        assert_eq!(store::read_index(&root.join("inbox")).iter().map(|e| e.uid).collect::<Vec<_>>(), vec![42, 41]);
        assert!(String::from_utf8_lossy(&commands.lock().unwrap()).contains("UID FETCH 42:*"));
    }

    #[test]
    fn smtp_disconnect_does_not_replay_unconfirmed_delivery() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let id = uuid::Uuid::new_v4().to_string();
        let entry = OutboxEntry { id: id.clone(), ..Default::default() };
        let result = persist_smtp_attempt(root, &entry, || {
            assert!(store::outbox_get(root, &id).unwrap().smtp_inflight);
            Err(("server disconnected after DATA".into(), false))
        });
        assert!(result.is_err());
        let queued = store::outbox_get(root, &id).unwrap();
        assert!(queued.smtp_inflight && !queued.smtp_done);
        assert!(persist_smtp_attempt(root, &queued, || panic!("delivery must not be replayed")).is_err());
    }

    #[test]
    fn smtp_rejected_can_retry_but_smtp_accepted_only_retries_sent_copy() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let id = uuid::Uuid::new_v4().to_string();
        let entry = OutboxEntry { id: id.clone(), ..Default::default() };
        assert!(persist_smtp_attempt(root, &entry, || Err(("451 try later".into(), true))).is_err());
        let retry = store::outbox_get(root, &id).unwrap();
        assert!(!retry.smtp_inflight && !retry.smtp_done);
        assert!(persist_smtp_attempt(root, &retry, || Ok(())).unwrap());
        let accepted = store::outbox_get(root, &id).unwrap();
        assert!(accepted.smtp_done && !accepted.smtp_inflight);
        assert!(!persist_smtp_attempt(root, &accepted, || panic!("SMTP already accepted the message")).unwrap());
    }

    fn leaf(ty: &'static str, subtype: &'static str, octets: u32, enc: ContentEncoding<'static>) -> BodyStructure<'static> {
        BodyStructure::Basic {
            common: BodyContentCommon {
                ty: ContentType { ty, subtype, params: None },
                disposition: None,
                language: None,
                location: None,
            },
            other: BodyContentSinglePart {
                id: None,
                md5: None,
                description: None,
                transfer_encoding: enc,
                octets,
            },
            extension: None,
        }
    }

    fn multipart(children: Vec<BodyStructure<'static>>) -> BodyStructure<'static> {
        BodyStructure::Multipart {
            common: BodyContentCommon {
                ty: ContentType { ty: "multipart", subtype: "mixed", params: None },
                disposition: None,
                language: None,
                location: None,
            },
            bodies: children,
            extension: None,
        }
    }

    fn attach(name: &'static str, octets: u32) -> BodyStructure<'static> {
        BodyStructure::Basic {
            common: BodyContentCommon {
                ty: ContentType { ty: "application", subtype: "pdf", params: None },
                disposition: Some(imap_proto::types::ContentDisposition {
                    ty: "attachment",
                    params: Some(vec![("filename", name)]),
                }),
                language: None,
                location: None,
            },
            other: BodyContentSinglePart {
                id: None,
                md5: None,
                description: None,
                transfer_encoding: ContentEncoding::Base64,
                octets,
            },
            extension: None,
        }
    }

    #[test]
    fn test_singlepart_text() {
        let bs = leaf("text", "plain", 100, ContentEncoding::SevenBit);
        let plan = analyze_bodystructure(&bs);
        assert_eq!(plan.plain.as_ref().unwrap().section, "");
        assert!(plan.html.is_none());
        assert!(plan.attachments.is_empty());
        assert_eq!(message_body_query(&plan).unwrap(), "(UID BODY.PEEK[TEXT])");
    }

    #[test]
    fn test_multipart_alternative() {
        let bs = multipart(vec![
            leaf("text", "plain", 100, ContentEncoding::SevenBit),
            leaf("text", "html", 200, ContentEncoding::QuotedPrintable),
        ]);
        let plan = analyze_bodystructure(&bs);
        assert_eq!(plan.plain.as_ref().unwrap().section, "1");
        assert_eq!(plan.html.as_ref().unwrap().section, "2");
        assert_eq!(plan.html.as_ref().unwrap().encoding, "quoted-printable");
    }

    #[test]
    fn test_mixed_with_attachment() {
        let bs = multipart(vec![
            multipart(vec![
                leaf("text", "plain", 100, ContentEncoding::SevenBit),
                leaf("text", "html", 200, ContentEncoding::SevenBit),
            ]),
            attach("report.pdf", 2400000),
        ]);
        let plan = analyze_bodystructure(&bs);
        assert_eq!(plan.plain.as_ref().unwrap().section, "1.1");
        assert_eq!(plan.html.as_ref().unwrap().section, "1.2");
        assert_eq!(plan.attachments.len(), 1);
        assert_eq!(plan.attachments[0].part, "2");
        assert_eq!(plan.attachments[0].filename, "report.pdf");
        assert_eq!(plan.attachments[0].size, 2400000);
        // Reading this large-attachment mail must request only its tiny text sections.
        assert_eq!(message_body_query(&plan).unwrap(), "(UID BODY.PEEK[1.1] BODY.PEEK[1.2])");
    }

    #[test]
    fn test_decode_transfer_base64() {
        // "hello" base64 = aGVsbG8=
        let out = decode_transfer(b"aGVsbG8=", "base64");
        assert_eq!(out, b"hello");
    }

    #[test]
    fn test_threading_headers() {
        let creds = crate::Creds {
            email: "me@hust.edu.cn".into(), password: "x".into(), oauth: None,
            imap_host: "h".into(), imap_port: 993, smtp_host: "s".into(), smtp_port: 465,
        };
        let entry = OutboxEntry {
            id: "t".into(),
            to: "a@b.com".into(),
            subject: "Re: x".into(),
            body_text: "正文".into(),
            message_id: "<m2@agentmail.local>".into(),
            in_reply_to: "<m1@host>".into(),
            references: vec!["<m0@host>".into(), "<m1@host>".into()],
            ..Default::default()
        };
        let raw = build_message_raw(&creds, &entry, &[]).unwrap();
        let text = String::from_utf8_lossy(&raw);
        assert!(text.contains("In-Reply-To: <m1@host>"));
        assert!(text.contains("References: <m0@host> <m1@host>"));
        assert!(text.contains("Message-ID: <m2@agentmail.local>"));
        // CRLF 注入防护：不得出现独立的 Bcc 头行
        let mut bad = entry.clone();
        bad.in_reply_to = "<m1>\r\nBcc: evil@x.com".into();
        let raw2 = build_message_raw(&creds, &bad, &[]).unwrap();
        let text2 = String::from_utf8_lossy(&raw2);
        assert!(!text2.lines().any(|l| l.starts_with("Bcc:")));
    }

    #[test]
    fn test_sanitize_header_value() {
        assert_eq!(sanitize_header_value("a\r\nb"), "ab");
    }

    #[test]
    fn test_decode_text_part_gbk() {
        // GBK 编码的 "你好" = C4 E3 BA C3, base64: xOO6ww==
        let s = decode_text_part(b"xOO6ww==", "base64", Some("gbk"));
        assert_eq!(s, "你好");
    }

    // ---- 会话线程 ----

    fn mk(uid: u32, subject: &str, mid: &str, irt: Option<&str>, date: i64) -> IndexEntry {
        IndexEntry {
            uid,
            subject: subject.into(),
            date_unix: date,
            file: format!("{}.txt", uid),
            message_id: mid.into(),
            in_reply_to: irt.map(|s| s.to_string()),
            ..Default::default()
        }
    }

    #[test]
    fn test_normalize_subject() {
        assert_eq!(normalize_subject("Re: 你好"), "你好");
        assert_eq!(normalize_subject("回复: 你好"), "你好");
        assert_eq!(normalize_subject("回复：Re: Fwd: 项目进展"), "项目进展");
        assert_eq!(normalize_subject("  转发: notice  "), "notice");
        assert_eq!(normalize_subject("原始主题"), "原始主题");
    }

    #[test]
    fn test_group_threads_references_chain() {
        // m1 <- m2 <- m3 通过 in_reply_to 链聚合（主题各异也应聚合）
        let entries = vec![
            mk(1, "立项讨论", "<m1@x>", None, 100),
            mk(2, "Re: 立项讨论", "<m2@x>", Some("<m1@x>"), 200),
            mk(3, "最终方案（回复上文）", "<m3@x>", Some("<m2@x>"), 300),
            mk(4, "无关邮件", "<m4@x>", None, 400),
        ];
        let groups = group_threads(&entries);
        assert_eq!(groups.len(), 2);
        let thread = groups.iter().find(|g| g.len() == 3).unwrap();
        assert_eq!(thread.iter().map(|e| e.uid).collect::<Vec<_>>(), vec![1, 2, 3]); // 组内时间升序
        // 组间按最新消息降序：无关邮件(400) 在前
        assert_eq!(groups[0][0].uid, 4);
    }

    #[test]
    fn test_group_threads_forward_reference_in_desc_order() {
        // 回归：生产里 index.json 是 UID 降序（新邮件在前），父邮件必然排在后面。
        // 早前的单遍写法里 id_map 只收录"已处理过"的条目，于是 m3→m2、m2→m1
        // 两次 union 都查不到，整条 In-Reply-To 链被丢弃。
        let entries = vec![
            mk(3, "最终方案", "<m3@x>", Some("<m2@x>"), 300),
            mk(2, "Re: 立项讨论", "<m2@x>", Some("<m1@x>"), 200),
            mk(1, "立项讨论", "<m1@x>", None, 100),
        ];
        let groups = group_threads(&entries);
        assert_eq!(groups.len(), 1, "降序输入下也应聚成一条会话，实际 {:?}", groups.len());
        // 组内按时间升序
        assert_eq!(groups[0].iter().map(|e| e.uid).collect::<Vec<_>>(), vec![1, 2, 3]);
    }

    #[test]
    fn test_group_threads_subject_fallback_and_singleton() {
        // 旧数据无 message_id → 仅按归一化主题聚合；单封不成会话
        let entries = vec![
            mk(1, "【周报】缺陷检测进展", "", None, 100),
            mk(2, "回复: 【周报】缺陷检测进展", "", None, 200),
            mk(3, "单独一封", "", None, 300),
        ];
        let groups = group_threads(&entries);
        assert_eq!(groups.len(), 2);
        assert!(groups.iter().any(|g| g.len() == 2 && g[0].uid == 1 && g[1].uid == 2));
        assert!(groups.iter().any(|g| g.len() == 1 && g[0].uid == 3));
    }

    #[test]
    fn test_build_thread_metas_unread_filter() {
        let mut e1 = mk(1, "主题A", "<a1>", None, 100);
        e1.seen = true;
        e1.from_name = "张三".into();
        let mut e2 = mk(2, "Re: 主题A", "<a2>", Some("<a1>"), 200);
        e2.seen = false;
        e2.from_name = "李四".into();
        let mut e3 = mk(3, "主题B", "<b1>", None, 300);
        e3.seen = true;
        e3.from_name = "张三".into();
        let all = build_thread_metas(&[e1.clone(), e2.clone(), e3.clone()], false, 0, 10);
        assert_eq!(all.len(), 2);
        let t = all.iter().find(|t| t.count == 2).unwrap();
        assert_eq!(t.uid, 2); // latest
        assert!(t.has_unread && !t.seen);
        assert_eq!(t.participants, vec!["张三", "李四"]);
        assert_eq!(t.uids, vec![1, 2]);
        // 未读过滤：只剩含未读的线程
        let unread = build_thread_metas(&[e1, e2, e3], true, 0, 10);
        assert_eq!(unread.len(), 1);
        assert_eq!(unread[0].count, 2);
    }
}
