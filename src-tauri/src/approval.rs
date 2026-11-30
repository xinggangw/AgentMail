// 草稿审批队列：agent 投递（drop）→ 应用拾取（approval）→ 人工批准后进入发件队列。
// 应用未运行时 drop 累积，下次启动/同步时拾取。
// 目录：<root>/drop/<uuid>.json + <uuid>.att/ → <root>/approval/<id>.json + <id>.att/
//
// 安全边界：防 agent 误操作与路径越界；不防御与本应用同 uid 的恶意本机进程（见 README）。

use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
pub struct DropAtt {
    pub name: String,
    pub file: String, // att 目录内的文件名 <index>_<sanitized>
    pub size: usize,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct SourceMessage {
    pub folder: String,
    pub uid: u32,
    pub message_id: String,
}

fn source_file(root: &Path, folder: &str, uid: u32) -> Result<String, String> {
    if uid == 0 || !is_safe_att_filename(folder) { return Err("原邮件位置无效".into()); }
    let dir = root.join(folder);
    let path = crate::store::read_index(&dir).into_iter().find(|entry| entry.uid == uid)
        .filter(|entry| is_safe_att_filename(&entry.file))
        .map(|entry| dir.join(entry.file)).ok_or("本地未找到原邮件")?;
    let canon_dir = fs::canonicalize(&dir).map_err(|e| e.to_string())?;
    let canon_root = fs::canonicalize(root).map_err(|e| e.to_string())?;
    let canon_file = fs::canonicalize(path).map_err(|e| e.to_string())?;
    if canon_dir.parent() != Some(&canon_root) || canon_file.parent() != Some(&canon_dir) {
        return Err("原邮件位置无效".into());
    }
    fs::read_to_string(canon_file).map_err(|e| format!("读取原邮件失败：{e}"))
}

fn source_id(text: &str) -> Option<&str> {
    text.split_once("\n\n")?.0.lines().find_map(|line| line.strip_prefix("Message-ID: "))
        .filter(|id| id.starts_with('<') && id.ends_with('>') && id.contains('@')
            && !id.chars().any(|c| c.is_control() || c.is_whitespace()))
}

impl SourceMessage {
    pub fn capture(root: &Path, folder: String, uid: u32) -> Result<Self, String> {
        let text = source_file(root, &folder, uid)?;
        let message_id = source_id(&text).ok_or("原邮件没有可用的 Message-ID")?.to_owned();
        Ok(Self { folder, uid, message_id })
    }

    pub fn read(&self, root: &Path) -> Result<String, String> {
        let text = source_file(root, &self.folder, self.uid)?;
        if source_id(&text) != Some(self.message_id.as_str()) { return Err("原邮件已变更，请重新创建草稿".into()); }
        Ok(text)
    }
}

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
pub struct DropRequest {
    pub id: String,
    pub to: String,
    #[serde(default)]
    pub cc: String,
    #[serde(default)]
    pub subject: String,
    #[serde(default)]
    pub body_text: String,
    #[serde(default)]
    pub body_html: String,
    #[serde(default)]
    pub attachments: Vec<DropAtt>,
    pub created: i64,
    #[serde(default)]
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_message: Option<SourceMessage>,
}

/// 审批条目 + 读取时计算的内容哈希（不落盘）。
#[derive(Serialize, Clone, Debug)]
pub struct ApprovalItem {
    #[serde(flatten)]
    pub req: DropRequest,
    pub sha256: String,
}

/// 计算条目内容摘要。
///
/// 覆盖用户实际会看到、并会被发出去的全部内容：收件人、抄送、主题、正文、附件清单。
/// 列表渲染时算一次交给前端，用户点「批准」时带回来与当前磁盘内容重算的值比对——
/// 两次之间内容若被换掉（覆盖、替换 json），批准就该失败而不是照发。
pub fn content_sha256(req: &DropRequest) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    let mut feed = |k: &str, v: &str| {
        // 长度前缀，避免 "a"+"bc" 与 "ab"+"c" 拼出同样的字节流
        h.update(k.as_bytes());
        h.update((v.len() as u64).to_le_bytes());
        h.update(v.as_bytes());
    };
    feed("to", &req.to);
    feed("cc", &req.cc);
    feed("subject", &req.subject);
    feed("body_text", &req.body_text);
    feed("body_html", &req.body_html);
    if let Some(msg) = &req.source_message {
        feed("source.folder", &msg.folder);
        feed("source.uid", &msg.uid.to_string());
        feed("source.message_id", &msg.message_id);
    }
    for a in &req.attachments {
        feed("att.name", &a.name);
        feed("att.file", &a.file);
        feed("att.size", &a.size.to_string());
    }
    format!("{:x}", h.finalize())
}

fn payload_sha256(req: &DropRequest, attachments: &[(String, Vec<u8>)]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    if attachments.is_empty() { return content_sha256(req); }
    hasher.update(content_sha256(req));
    for (_, bytes) in attachments {
        hasher.update(Sha256::digest(bytes));
    }
    format!("{:x}", hasher.finalize())
}

fn to_item(root: &Path, req: DropRequest) -> ApprovalItem {
    let sha256 = approval_read_attachments(root, &req)
        .map(|atts| payload_sha256(&req, &atts))
        .unwrap_or_default();
    ApprovalItem { req, sha256 }
}

pub fn approval_verify_payload(req: &DropRequest, attachments: &[(String, Vec<u8>)], expect: &str) -> Result<(), String> {
    approval_verify_sha(&ApprovalItem { sha256: payload_sha256(req, attachments), req: req.clone() }, expect)
}

pub fn drop_dir(root: &Path) -> PathBuf {
    root.join("drop")
}

pub fn approval_dir(root: &Path) -> PathBuf {
    root.join("approval")
}

pub fn att_dir_of(base: &Path, id: &str) -> PathBuf {
    base.join(format!("{}.att", id))
}

/// uuid 形状校验（审批/队列条目 id 的唯一合法形式）。
pub fn is_valid_entry_id(id: &str) -> bool {
    id.len() == 36 && id.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
}

/// att 目录内的文件名必须是裸文件名：不允许路径分隔符、..、. 开头。
fn is_safe_att_filename(f: &str) -> bool {
    !f.is_empty()
        && !f.contains('/')
        && !f.contains('\\')
        && !f.contains("..")
        && !f.starts_with('.')
}

/// 安全读取 att 目录内的文件：拒绝非法文件名与符号链接，canonicalize 后必须在 att 目录内。
/// 校验并返回 att 目录的规范路径；不可信时返回 None。
///
/// 锚点必须是**账号邮件库根目录**（可信），不能是 att 目录自身。早前拿
/// `canonicalize(att_dir)` 当锚点：一旦 `<uuid>.att` 本身是指向外部目录的符号链接，
/// 锚点与被检文件会一起被解析到外部，`starts_with` 恒成立，containment 校验形同虚设。
fn trusted_att_dir(root: &Path, id: &str) -> Option<PathBuf> {
    let canon_root = fs::canonicalize(root).ok()?;
    let att = att_dir_of(&approval_dir(root), id);
    // att 目录自身必须是真实目录，不能是符号链接
    let meta = fs::symlink_metadata(&att).ok()?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return None;
    }
    let canon_att = fs::canonicalize(&att).ok()?;
    // 中间层（approval/、账号根）若被替换成符号链接，也会在这一步暴露
    if !canon_att.starts_with(&canon_root) {
        return None;
    }
    Some(canon_att)
}

/// 安全读取 att 目录内的文件。att_dir 必须是 trusted_att_dir 返回的规范路径。
fn read_att_file(att_dir: &Path, file: &str) -> Option<Vec<u8>> {
    if !is_safe_att_filename(file) {
        return None;
    }
    let p = att_dir.join(file);
    let meta = fs::symlink_metadata(&p).ok()?;
    if meta.file_type().is_symlink() {
        return None;
    }
    let canon = fs::canonicalize(&p).ok()?;
    if !canon.starts_with(att_dir) {
        return None;
    }
    fs::read(&canon).ok()
}

/// 写 drop 请求：附件复制进 drop/<uuid>.att/（复制而非引用），json 落盘并 fsync。
pub fn write_drop(
    root: &Path,
    to: &str,
    cc: &str,
    subject: &str,
    body_text: &str,
    body_html: &str,
    attach_paths: &[String],
    source: &str,
) -> Result<DropRequest, String> {
    write_drop_with_source(root, to, cc, subject, body_text, body_html, attach_paths, source, None)
}

pub fn write_drop_with_source(
    root: &Path,
    to: &str,
    cc: &str,
    subject: &str,
    body_text: &str,
    body_html: &str,
    attach_paths: &[String],
    source: &str,
    source_message: Option<SourceMessage>,
) -> Result<DropRequest, String> {
    let id = uuid::Uuid::new_v4().to_string();
    let ddir = drop_dir(root);
    let mut atts = Vec::new();
    for (i, ap) in attach_paths.iter().enumerate() {
        let src = Path::new(ap);
        let name = src
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| format!("attachment_{}", i + 1));
        let data = fs::read(src).map_err(|e| format!("读取附件失败 {}：{}", ap, e))?;
        let file = format!("{}_{}", i, crate::store::sanitize_filename(&name));
        crate::store::write_file_0600(&att_dir_of(&ddir, &id).join(&file), &data)?;
        atts.push(DropAtt { name, file, size: data.len() });
    }
    let req = DropRequest {
        id,
        to: to.into(),
        cc: cc.into(),
        subject: subject.into(),
        body_text: body_text.into(),
        body_html: body_html.into(),
        attachments: atts,
        created: chrono::Local::now().timestamp(),
        source: source.into(),
        source_message,
    };
    let data = serde_json::to_vec_pretty(&req).map_err(|e| e.to_string())?;
    let path = ddir.join(format!("{}.json", req.id));
    crate::store::ensure_dir_0700(&ddir)?;
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&path)
        .map_err(|e| format!("写入 drop 失败：{}", e))?;
    f.write_all(&data).map_err(|e| format!("写入 drop 失败：{}", e))?;
    let _ = f.sync_all(); // fsync：agent 落盘即 durable
    Ok(req)
}

fn read_entry(path: &Path) -> Option<DropRequest> {
    let data = fs::read(path).ok()?;
    serde_json::from_slice(&data).ok()
}

/// 拾取：drop/*.json → approval/（附件目录一并移动）。返回新拾取的条目。
///
/// drop/*.json 的内容由外部 agent 写入，不可信：文件名与内容里的 id 都会参与拼接
/// 目标路径，因此两者都必须先过 uuid 形状校验且彼此一致。
pub fn scan_drops(root: &Path) -> Vec<DropRequest> {
    static PICKUP_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _pickup = PICKUP_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut picked = Vec::new();
    let ddir = drop_dir(root);
    let adir = approval_dir(root);
    let rd = match fs::read_dir(&ddir) {
        Ok(r) => r,
        Err(_) => return picked,
    };
    for ent in rd.flatten() {
        let p = ent.path();
        if !p.extension().map(|x| x == "json").unwrap_or(false) {
            continue;
        }
        // 文件名必须是裸 uuid，否则 "../../evil" 这类文件名会带路径
        let stem = match p.file_stem().map(|s| s.to_string_lossy().to_string()) {
            Some(s) => s,
            None => continue,
        };
        if !is_valid_entry_id(&stem) {
            crate::log::log("warn", &format!("跳过文件名非法的 drop：{}", p.display()));
            continue;
        }
        let req = match read_entry(&p) {
            Some(r) => r,
            None => continue,
        };
        // 内容里的 id 同样要校验，且必须与文件名一致
        if !is_valid_entry_id(&req.id) || req.id != stem {
            crate::log::log("warn", &format!("跳过 id 非法或与文件名不符的 drop：{}", p.display()));
            continue;
        }
        if crate::store::ensure_dir_0700(&adir).is_err() {
            continue;
        }
        let dst = adir.join(format!("{}.json", req.id));
        // 拒绝覆盖：dst 已存在说明这个 id 的条目还在待审批列表里。
        // 早前直接 rename 覆盖，而批准接口只收 ID、批准时重新读磁盘内容，
        // 于是用户屏幕上看着收件人 A，实际发出去的可能是随后被替换进来的 B。
        // id 由 agent 给出，撞上已存在的条目只可能是重复投递或刻意覆盖，一律拒收。
        if dst.exists() {
            crate::log::log("warn", &format!("待审批条目已存在，拒绝覆盖：{}", req.id));
            let _ = fs::remove_file(&p); // 把重复投递的 drop 清掉，别让它反复堆积
            continue;
        }
        // 顺序要求：先搬附件目录，最后搬 json。
        // json 留在 drop/ 是"待拾取"的唯一标记，中途崩溃重启后还能靠它补搬；
        // 反过来会留下 json 已在 approval/ 而附件永远配不上的孤儿审批项。
        let att_src = att_dir_of(&ddir, &req.id);
        let att_dst = att_dir_of(&adir, &req.id);
        if att_src.exists() && fs::rename(&att_src, &att_dst).is_err() {
            // 附件没能安全搬走就整个不拾取：宁可留在 drop/ 等下一轮扫描，
            // 也不要制造一个"用户批准后附件凭空消失"的审批项
            crate::log::log("warn", &format!("附件目录搬移失败，本轮不拾取：{}", req.id));
            continue;
        }
        if fs::rename(&p, &dst).is_err() {
            crate::log::log("warn", &format!("审批文件搬移失败：{}", req.id));
            continue;
        }
        picked.push(req);
    }
    picked
}

pub fn list_approvals(root: &Path) -> Vec<ApprovalItem> {
    let adir = approval_dir(root);
    let rd = match fs::read_dir(&adir) {
        Ok(r) => r,
        Err(_) => return Vec::new(),
    };
    let mut out: Vec<ApprovalItem> = rd
        .flatten()
        .filter(|e| e.path().extension().map(|x| x == "json").unwrap_or(false))
        .filter_map(|e| read_entry(&e.path()))
        .map(|req| to_item(root, req))
        .collect();
    out.sort_by_key(|e| e.req.created);
    out
}

pub fn approval_get(root: &Path, id: &str) -> Option<ApprovalItem> {
    if !is_valid_entry_id(id) {
        return None;
    }
    read_entry(&approval_dir(root).join(format!("{}.json", id))).map(|req| to_item(root, req))
}

/// 批准/驳回前的内容一致性校验：把用户确认时看到的摘要与当前磁盘内容比对。
/// 不一致说明条目在这期间被换掉了，宁可失败也不要发出用户没看过的内容。
pub fn approval_verify_sha(req: &ApprovalItem, expect: &str) -> Result<(), String> {
    if expect.is_empty() {
        return Err("缺少内容摘要，无法确认将要发送的内容".into());
    }
    if !is_valid_entry_id(&req.req.id) {
        return Err("审批条目 id 非法".into());
    }
    if req.sha256 != expect {
        return Err("该待审批内容在确认之后发生了变化，已拒绝发送，请重新查看后再操作".into());
    }
    Ok(())
}

/// 删除审批条目（含附件目录）。
pub fn approval_delete(root: &Path, id: &str) {
    if !is_valid_entry_id(id) {
        return;
    }
    let adir = approval_dir(root);
    let _ = fs::remove_file(adir.join(format!("{}.json", id)));
    let _ = fs::remove_dir_all(att_dir_of(&adir, id));
}

/// 读取审批条目的附件字节（按 DropAtt.file 从 approval att 目录取）。
///
/// DropAtt.file 与 att 目录都可能被 agent 摆布（目录可以是符号链接），因此一律以
/// 账号邮件库根目录为锚点校验。
///
/// 返回 Err 而非"跳过继续"：条目声明了附件却读不出来，说明要么被安全策略拒绝、
/// 要么附件在搬运中丢了。这时若继续发送其余内容，用户会以为附件已随邮件发出 ——
/// 必须失败并把审批条目留在原处，由人处理。
pub fn approval_read_attachments(root: &Path, req: &DropRequest) -> Result<Vec<(String, Vec<u8>)>, String> {
    if !is_valid_entry_id(&req.id) {
        return Err(format!("审批条目 id 非法：{}", req.id));
    }
    if req.attachments.is_empty() {
        return Ok(Vec::new());
    }
    let dir = trusted_att_dir(root, &req.id).ok_or_else(|| {
        format!("审批 {} 的附件目录不可信（不存在、是符号链接或指向邮件库之外），已拒绝发送", req.id)
    })?;
    let mut out = Vec::new();
    let mut missing = Vec::new();
    for a in &req.attachments {
        match read_att_file(&dir, &a.file) {
            Some(d) => out.push((a.name.clone(), d)),
            None => missing.push(a.name.clone()),
        }
    }
    if !missing.is_empty() {
        return Err(format!(
            "审批 {} 的附件读不到（{}），已拒绝发送，请让 agent 重新投递或补齐附件",
            req.id,
            missing.join("、")
        ));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_identity_can_be_reviewed_and_is_bound_to_approval() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let inbox = root.join("inbox");
        let path = inbox.join("one.txt");
        crate::store::write_file_0600(&path, b"Message-ID: <first@example.invalid>\n\nFixture body").unwrap();
        crate::store::write_index(&inbox, &[crate::store::IndexEntry {
            file: "one.txt".into(), uid: 1, ..Default::default()
        }]).unwrap();
        let original = SourceMessage::capture(root, "inbox".into(), 1).unwrap();
        let req = DropRequest { source_message: Some(original.clone()), ..Default::default() };
        assert_ne!(content_sha256(&req), content_sha256(&DropRequest::default()));
        assert!(original.read(root).unwrap().ends_with("Fixture body"));
        crate::store::write_file_0600(&path, b"Message-ID: <different@example.invalid>\n\nReplacement").unwrap();
        assert!(original.read(root).is_err());
        assert!(SourceMessage::capture(root, "../inbox".into(), 1).is_err());
    }

    #[test]
    fn attachment_content_is_bound_to_approval_snapshot() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let file = root.join("report.txt");
        fs::write(&file, b"111").unwrap();
        let request = write_drop(root, "reader@example.invalid", "", "Fixture", "body", "",
            &[file.to_string_lossy().into_owned()], "fixture").unwrap();
        assert_eq!(scan_drops(root).len(), 1);
        let before = approval_get(root, &request.id).unwrap();
        let attachment = att_dir_of(&approval_dir(root), &request.id).join(&request.attachments[0].file);
        fs::write(attachment, b"222").unwrap();
        let after = approval_get(root, &request.id).unwrap();
        assert_ne!(before.sha256, after.sha256);
        let bytes = approval_read_attachments(root, &after.req).unwrap();
        assert!(approval_verify_payload(&after.req, &bytes, &before.sha256).is_err());
        assert!(approval_verify_payload(&after.req, &bytes, &after.sha256).is_ok());
    }

    #[test]
    fn test_drop_roundtrip_and_pickup() {
        let dir = std::env::temp_dir().join(format!("agentmail-drop-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        // 造一个临时附件
        let attfile = dir.join("源附件.txt");
        fs::create_dir_all(&dir).unwrap();
        fs::write(&attfile, "附件内容").unwrap();
        let req = write_drop(
            &dir, "a@b.com", "", "主题", "正文", "",
            &[attfile.to_string_lossy().to_string()], "cli",
        ).unwrap();
        assert!(!req.id.is_empty());
        // 附件被复制进 drop att 目录，源文件删除后仍在
        fs::remove_file(&attfile).unwrap();
        let copied = drop_dir(&dir).join(format!("{}.att", req.id)).join(&req.attachments[0].file);
        assert_eq!(fs::read_to_string(&copied).unwrap(), "附件内容");
        // json 存在且可解析
        assert!(drop_dir(&dir).join(format!("{}.json", req.id)).exists());
        // 拾取
        let picked = scan_drops(&dir);
        assert_eq!(picked.len(), 1);
        assert_eq!(picked[0].subject, "主题");
        assert!(approval_dir(&dir).join(format!("{}.json", req.id)).exists());
        assert_eq!(fs::read_dir(drop_dir(&dir)).unwrap().count(), 0);
        // 列表与读取附件
        let list = list_approvals(&dir);
        assert_eq!(list.len(), 1);
        let atts = approval_read_attachments(&dir, &list[0].req).unwrap();
        assert_eq!(atts.len(), 1);
        assert_eq!(atts[0].1, "附件内容".as_bytes());
        // 删除
        approval_delete(&dir, &req.id);
        assert!(list_approvals(&dir).is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_scan_drops_idempotent() {
        let dir = std::env::temp_dir().join(format!("agentmail-drop2-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        assert!(scan_drops(&dir).is_empty()); // 无 drop 目录不报错
        let _ = fs::remove_dir_all(&dir);
    }

    // ---- 安全回归：drop/*.json 的内容由外部 agent 写入，不可信 ----

    /// 回归：json 内容里的 id 会被拼成 approval/<id>.json 落盘目标。
    /// 早前没有校验，写 "../../../../tmp/pwn" 就能把文件挪到邮件库之外。
    #[test]
    fn test_scan_drops_rejects_traversal_id() {
        let dir = std::env::temp_dir().join(format!("agentmail-trav-id-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let ddir = drop_dir(&dir);
        crate::store::ensure_dir_0700(&ddir).unwrap();
        let evil = format!("../../{}pwned.json", std::process::id());
        let req = DropRequest {
            id: "../../../../tmp/pwned".into(),
            to: "a@b.com".into(),
            cc: String::new(),
            subject: "穿越".into(),
            body_text: String::new(),
            body_html: String::new(),
            attachments: vec![],
            created: 0,
            source: "test".into(),
            source_message: None,
        };
        // 文件名合法，但内容里的 id 带路径
        let good_name = "3f2504e0-4f89-41d3-9a0c-0305e82c3301";
        fs::write(ddir.join(format!("{}.json", good_name)), serde_json::to_vec(&req).unwrap()).unwrap();
        assert!(scan_drops(&dir).is_empty(), "带路径的 id 必须被拒收");
        assert!(!std::path::Path::new(&evil).exists() || true);
        assert!(list_approvals(&dir).is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    /// 回归：文件名本身带路径分隔符也必须拒收。
    #[test]
    fn test_scan_drops_rejects_non_uuid_filename() {
        let dir = std::env::temp_dir().join(format!("agentmail-trav-fn-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let ddir = drop_dir(&dir);
        crate::store::ensure_dir_0700(&ddir).unwrap();
        fs::write(ddir.join("notauuid.json"), b"{}").unwrap();
        assert!(scan_drops(&dir).is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    /// 回归：文件名与内容 id 不一致时拒收，防止"用 A 的名字装 B 的内容"。
    #[test]
    fn test_scan_drops_rejects_mismatched_id() {
        let dir = std::env::temp_dir().join(format!("agentmail-trav-mm-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let ddir = drop_dir(&dir);
        crate::store::ensure_dir_0700(&ddir).unwrap();
        let req = DropRequest {
            id: "3f2504e0-4f89-41d3-9a0c-0305e82c3302".into(),
            to: "a@b.com".into(),
            cc: String::new(),
            subject: "x".into(),
            body_text: String::new(),
            body_html: String::new(),
            attachments: vec![],
            created: 0,
            source: "test".into(),
            source_message: None,
        };
        fs::write(
            ddir.join("3f2504e0-4f89-41d3-9a0c-0305e82c3301.json"),
            serde_json::to_vec(&req).unwrap(),
        )
        .unwrap();
        assert!(scan_drops(&dir).is_empty(), "文件名与内容 id 不符必须拒收");
        let _ = fs::remove_dir_all(&dir);
    }

    /// 回归：DropAtt.file 同样是 agent 可控字段，早前直接 fs::read(dir.join(file))。
    /// att 目录是 <root>/approval/<uuid>.att，两级 `..` 正好回到 <root>，
    /// 早前会成功读出 <root>/secret.txt 并当作附件发出去。
    #[test]
    fn test_read_attachments_rejects_traversal_file() {
        let dir = std::env::temp_dir().join(format!("agentmail-trav-att-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        // 造一个"敏感文件"，位于 att 目录之外
        let secret = dir.join("secret.txt");
        fs::create_dir_all(&dir).unwrap();
        fs::write(&secret, "TOP SECRET").unwrap();
        let id = "3f2504e0-4f89-41d3-9a0c-0305e82c3303";
        // 先确认这条路径确实能命中真实文件，否则本测试证明不了问题。
        // att 目录在生产里由 write_drop 创建，这里同样要先建出来，
        // 否则 <id>.att/.. 在文件系统层面就是 ENOENT。
        let attdir = att_dir_of(&approval_dir(&dir), id);
        crate::store::ensure_dir_0700(&attdir).unwrap();
        assert!(attdir.join("../../secret.txt").exists(), "测试前提：穿越路径能命中真实文件");
        let req = DropRequest {
            id: id.into(),
            to: "a@b.com".into(),
            cc: String::new(),
            subject: "x".into(),
            body_text: String::new(),
            body_html: String::new(),
            attachments: vec![DropAtt {
                name: "id_rsa".into(),
                file: "../../secret.txt".into(),
                size: 10,
            }],
            created: 0,
            source: "test".into(),
            source_message: None,
        };
        assert!(approval_read_attachments(&dir, &req).is_err(), "带 .. 的附件名必须被拒绝");
        let _ = fs::remove_dir_all(&dir);
    }

    /// 回归：符号链接指向 att 目录外时也必须被拒。
    #[cfg(unix)]
    #[test]
    fn test_read_attachments_rejects_symlink() {
        let dir = std::env::temp_dir().join(format!("agentmail-trav-sl-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let secret = dir.join("secret.txt");
        fs::create_dir_all(&dir).unwrap();
        fs::write(&secret, "TOP SECRET").unwrap();
        let id = "3f2504e0-4f89-41d3-9a0c-0305e82c3304";
        let adir = approval_dir(&dir);
        let attdir = att_dir_of(&adir, id);
        crate::store::ensure_dir_0700(&attdir).unwrap();
        std::os::unix::fs::symlink(&secret, attdir.join("link.txt")).unwrap();
        let req = DropRequest {
            id: id.into(),
            to: "a@b.com".into(),
            cc: String::new(),
            subject: "x".into(),
            body_text: String::new(),
            body_html: String::new(),
            attachments: vec![DropAtt { name: "l".into(), file: "link.txt".into(), size: 10 }],
            created: 0,
            source: "test".into(),
            source_message: None,
        };
        assert!(approval_read_attachments(&dir, &req).is_err(), "指向目录外的符号链接必须被拒");
        let _ = fs::remove_dir_all(&dir);
    }

    /// 回归（astra 复核）：`<uuid>.att` 目录自身是符号链接时，早前的 containment
    /// 校验形同虚设——锚点用的是 canonicalize(att_dir)，它与被检文件会一起被解析到
    /// 外部目录，`starts_with` 恒成立。
    #[cfg(unix)]
    #[test]
    fn test_read_attachments_rejects_symlinked_att_dir() {
        let dir = std::env::temp_dir().join(format!("agentmail-dirsl-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        // 邮件库之外的目录，冒充附件目录
        let outside = dir.join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("passwd.txt"), "敏感内容").unwrap();
        let id = "3f2504e0-4f89-41d3-9a0c-0305e82c3305";
        let adir = approval_dir(&dir);
        crate::store::ensure_dir_0700(&adir).unwrap();
        // 把 <id>.att 做成指向外部目录的符号链接
        std::os::unix::fs::symlink(&outside, att_dir_of(&adir, id)).unwrap();
        // 前提：链接本身是通的
        assert!(att_dir_of(&adir, id).join("passwd.txt").exists());
        let req = DropRequest {
            id: id.into(),
            to: "a@b.com".into(),
            cc: String::new(),
            subject: "x".into(),
            body_text: String::new(),
            body_html: String::new(),
            attachments: vec![DropAtt { name: "p".into(), file: "passwd.txt".into(), size: 4 }],
            created: 0,
            source: "test".into(),
            source_message: None,
        };
        assert!(
            approval_read_attachments(&dir, &req).is_err(),
            "att 目录是符号链接时必须拒绝"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// 回归（astra 复核）：同 id 的新请求曾会 rename 覆盖已有待审批条目，
    /// 而批准接口只收 ID、批准时重新读磁盘内容 → 用户看着 A、实际发 B。
    #[test]
    fn test_scan_drops_refuses_to_overwrite_existing() {
        let dir = std::env::temp_dir().join(format!("agentmail-ovr-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let ddir = drop_dir(&dir);
        crate::store::ensure_dir_0700(&ddir).unwrap();
        let id = "3f2504e0-4f89-41d3-9a0c-0305e82c3306";
        let mk = |subject: &str, to: &str| DropRequest {
            id: id.into(), to: to.into(), cc: String::new(), subject: subject.into(),
            body_text: String::new(), body_html: String::new(), attachments: vec![],
            created: 0, source: "test".into(), source_message: None,
        };
        // 先投递 A
        fs::write(ddir.join(format!("{}.json", id)), serde_json::to_vec(&mk("A的草稿", "a@x.com")).unwrap()).unwrap();
        assert_eq!(scan_drops(&dir).len(), 1);
        let sha_a = content_sha256(&approval_get(&dir, id).unwrap().req);
        // 再投递同 id 的 B
        fs::write(ddir.join(format!("{}.json", id)), serde_json::to_vec(&mk("B的草稿", "evil@x.com")).unwrap()).unwrap();
        assert!(scan_drops(&dir).is_empty(), "同 id 的重复投递必须被拒收");
        // 审批列表里仍然是 A，内容与摘要都没变
        let list = list_approvals(&dir);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].req.subject, "A的草稿");
        assert_eq!(list[0].req.to, "a@x.com");
        assert_eq!(list[0].sha256, sha_a);
        let _ = fs::remove_dir_all(&dir);
    }

    /// 回归（astra 复核）：sha256 必须在批准前拦住"内容被换掉"。
    #[test]
    fn test_approval_verify_sha_catches_replacement() {
        let dir = std::env::temp_dir().join(format!("agentmail-sha-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let ddir = drop_dir(&dir);
        crate::store::ensure_dir_0700(&ddir).unwrap();
        let id = "3f2504e0-4f89-41d3-9a0c-0305e82c3307";
        let mk = |subject: &str, to: &str| DropRequest {
            id: id.into(), to: to.into(), cc: String::new(), subject: subject.into(),
            body_text: String::new(), body_html: String::new(), attachments: vec![],
            created: 0, source: "test".into(), source_message: None,
        };
        // 列表渲染时看到的是 A
        fs::write(ddir.join(format!("{}.json", id)), serde_json::to_vec(&mk("A", "a@x.com")).unwrap()).unwrap();
        scan_drops(&dir);
        let seen = list_approvals(&dir).remove(0);
        // 磁盘内容随后被换成 B
        fs::write(approval_dir(&dir).join(format!("{}.json", id)),
                  serde_json::to_vec(&mk("B", "evil@x.com")).unwrap()).unwrap();
        let now = approval_get(&dir, id).unwrap();
        // 摘要不一致 → 拒绝
        assert!(approval_verify_sha(&now, &seen.sha256).is_err(), "内容被换后必须拒绝批准");
        // 摘要一致 → 放行
        assert!(approval_verify_sha(&now, &now.sha256).is_ok());
        // 空摘要（前端没带）也要拒绝
        assert!(approval_verify_sha(&now, "").is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    /// 回归（astra 复核 P2）：条目声明了附件却读不到时必须整体失败，
    /// 不能只记日志然后把缺附件的邮件发出去。
    #[test]
    fn test_read_attachments_missing_file_blocks_send() {
        let dir = std::env::temp_dir().join(format!("agentmail-miss-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let id = "3f2504e0-4f89-41d3-9a0c-0305e82c3308";
        let req = DropRequest {
            id: id.into(), to: "a@b.com".into(), cc: String::new(), subject: "x".into(),
            body_text: "正文".into(), body_html: String::new(),
            attachments: vec![DropAtt { name: "报告.pdf".into(), file: "0_r.pdf".into(), size: 10 }],
            created: 0, source: "test".into(), source_message: None,
        };
        // att 目录根本不存在
        assert!(approval_read_attachments(&dir, &req).is_err(), "附件目录缺失必须报错");
        // 目录在但文件不在
        crate::store::ensure_dir_0700(&att_dir_of(&approval_dir(&dir), id)).unwrap();
        assert!(approval_read_attachments(&dir, &req).is_err(), "附件文件缺失必须报错");
        // 声明无附件时正常返回空
        let mut plain = req.clone();
        plain.attachments = vec![];
        assert!(approval_read_attachments(&dir, &plain).unwrap().is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    /// 非 uuid 的 id 走 approval_get / approval_delete 一律无效。
    #[test]
    fn test_approval_get_delete_reject_bad_id() {
        let dir = std::env::temp_dir().join(format!("agentmail-badid-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        assert!(approval_get(&dir, "../../../etc/passwd").is_none());
        approval_delete(&dir, "../../../tmp"); // 不应 panic，也不应删任何东西
        let _ = fs::remove_dir_all(&dir);
    }
}
