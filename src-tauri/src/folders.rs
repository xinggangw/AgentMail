// 文件夹识别（Coremail 特殊用途/中文名启发式）与文件夹映射文件 folders.json。
// 纯函数，GUI 与 CLI 共享。

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// IMAP modified UTF-7 解码（&BASE64-，base64 用 ',' 代替 '/'）。
pub fn decode_modified_utf7(s: &str) -> String {
    let b64_alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+,";
    let mut out = String::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '&' {
            out.push(c);
            continue;
        }
        let mut enc = String::new();
        let mut terminated = false;
        while let Some(&nc) = chars.peek() {
            chars.next();
            if nc == '-' {
                terminated = true;
                break;
            }
            enc.push(nc);
        }
        if enc.is_empty() {
            out.push('&');
            let _ = terminated;
            continue;
        }
        if !terminated {
            // 没有 '-' 终止符的 & 按字面处理
            out.push('&');
            out.push_str(&enc);
            continue;
        }
        let mut bits: u32 = 0;
        let mut nbits = 0;
        let mut bytes: Vec<u8> = Vec::new();
        for ch in enc.chars() {
            let v = match b64_alphabet.iter().position(|&x| x as char == ch) {
                Some(p) => p as u32,
                None => continue,
            };
            bits = (bits << 6) | v;
            nbits += 6;
            if nbits >= 8 {
                nbits -= 8;
                bytes.push(((bits >> nbits) & 0xff) as u8);
            }
        }
        let u16s: Vec<u16> = bytes
            .chunks(2)
            .filter_map(|c| if c.len() == 2 { Some(((c[0] as u16) << 8) | c[1] as u16) } else { None })
            .collect();
        out.push_str(&String::from_utf16_lossy(&u16s));
    }
    out
}

/// ASCII 关键词按词边界匹配（大小写不敏感）。
///
/// 无边界的子串匹配会把 Essentials / Consent / Presentations 这类 Outlook 默认
/// 文件夹判成 "sent"（Es-sent-ials），进而让发信 APPEND 到错误目录。
/// 边界规则：相邻字节非单词字符，或相邻字节为大写（兼容 SentItems 这类驼峰命名）。
fn contains_word(hay: &str, needle_lower: &str) -> bool {
    let hb = hay.as_bytes();
    let nb = needle_lower.as_bytes();
    if nb.is_empty() || hb.len() < nb.len() {
        return false;
    }
    let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    for i in 0..=(hb.len() - nb.len()) {
        if !hb[i..i + nb.len()].eq_ignore_ascii_case(nb) {
            continue;
        }
        let before_ok = i == 0 || !is_word(hb[i - 1]) || hb[i - 1].is_ascii_uppercase();
        let after_ok = i + nb.len() == hb.len() || !is_word(hb[i + nb.len()]) || hb[i + nb.len()].is_ascii_uppercase();
        if before_ok && after_ok {
            return true;
        }
    }
    false
}

/// 文件夹类别：inbox/sent/drafts/trash/spam/archive/virtual/other。
/// virtual = Coremail 聚合虚拟文件夹（如 "unread"），不展示不同步。
pub fn folder_kind(attrs: &[String], name: &str) -> &'static str {
    for a in attrs {
        match a.to_ascii_lowercase().as_str() {
            "\\sent" => return "sent",
            "\\drafts" => return "drafts",
            "\\trash" => return "trash",
            "\\junk" => return "spam",
            "\\archive" => return "archive",
            "\\inbox" => return "inbox",
            _ => {}
        }
    }
    let decoded = decode_modified_utf7(name);
    if name.eq_ignore_ascii_case("inbox") {
        return "inbox";
    }
    if name.eq_ignore_ascii_case("unread") {
        return "virtual";
    }
    // CJK 无词边界概念，仍用子串；ASCII 关键词走词边界匹配
    let has = |cjk: &[&str], ascii: &[&str]| {
        cjk.iter().any(|n| decoded.contains(n))
            || ascii
                .iter()
                .any(|n| contains_word(&decoded, n) || contains_word(name, n))
    };
    if has(&["已发送", "已发件", "发件箱"], &["sent", "sent items", "sent mail", "outbox"]) {
        "sent"
    } else if has(&["草稿", "草稿箱"], &["draft", "drafts"]) {
        "drafts"
    } else if has(&["已删除", "回收站"], &["trash", "deleted", "deleted items", "recycle bin"]) {
        "trash"
    } else if has(&["垃圾邮件", "垃圾箱", "垃圾"], &["junk", "junk e-mail", "spam", "bulk", "bulk mail"]) {
        "spam"
    } else if has(&["归档"], &["archive", "archives"]) {
        "archive"
    } else {
        "other"
    }
}

pub fn folder_display_name(kind: &str, raw_name: &str) -> String {
    match kind {
        "inbox" => "收件箱".into(),
        "sent" => "已发送".into(),
        "drafts" => "草稿箱".into(),
        "trash" => "回收站".into(),
        "spam" => "垃圾邮件".into(),
        "archive" => "归档".into(),
        _ => decode_modified_utf7(raw_name),
    }
}

// ============================== folders.json（raw name → slug/kind/display） ==============================

#[derive(Serialize, Deserialize, Clone, Default)]
pub struct FolderRecord {
    pub name: String,
    pub kind: String,
    pub display_name: String,
    pub slug: String,
}

fn folder_map_path(root: &Path) -> PathBuf {
    root.join("folders.json")
}

pub fn read_folder_map(root: &Path) -> Vec<FolderRecord> {
    let data = match std::fs::read(folder_map_path(root)) {
        Ok(d) => d,
        Err(_) => return Vec::new(),
    };
    serde_json::from_slice(&data).unwrap_or_default()
}

pub fn write_folder_map(root: &Path, recs: &[FolderRecord]) -> Result<(), String> {
    let data = serde_json::to_vec_pretty(recs).map_err(|e| e.to_string())?;
    crate::store::write_file_0600(&folder_map_path(root), &data)
}

/// 文件夹类型用于展示，服务器原名才是存储身份。
pub fn stable_folder_slug(raw_name: &str, _kind: &str) -> String {
    if raw_name.eq_ignore_ascii_case("inbox") { return "inbox".into(); }
    use sha2::{Digest, Sha256};
    let label = crate::store::folder_slug("other", &decode_modified_utf7(raw_name));
    format!("{}-{:x}", label, Sha256::digest(raw_name.as_bytes()))
}

pub fn seen_intent_dir(root: &Path, raw_name: &str) -> std::path::PathBuf {
    root.join(".seen").join(stable_folder_slug(raw_name, "other"))
}

pub fn seen_intent_path(root: &Path, raw_name: &str, uid: u32) -> std::path::PathBuf {
    let generation = crate::store::read_sync_state(root).get(raw_name).map_or(0, |s| s.uidvalidity);
    seen_intent_dir(root, raw_name).join(format!("uidv-{generation}")).join(uid.to_string())
}

pub fn migrate_folder_map(root: &Path, next: &[FolderRecord]) -> Result<(), String> {
    use std::collections::{HashMap, HashSet};
    let previous = read_folder_map(root);
    let mut sources: HashMap<String, HashSet<&str>> = HashMap::new();
    for old in &previous {
        sources.entry(old.slug.to_lowercase()).or_default().insert(&old.name);
    }
    let previous_by_name: HashMap<_, _> = previous.iter().map(|r| (r.name.as_str(), r)).collect();
    let mut state = crate::store::read_sync_state(root);
    let mut reset = false;
    for record in next {
        let legacy = previous_by_name.get(record.name.as_str()).map(|r| r.slug.clone())
            .unwrap_or_else(|| crate::store::folder_slug(&record.kind, &decode_modified_utf7(&record.name)));
        sources.entry(legacy.to_lowercase()).or_default().insert(&record.name);
    }
    for record in next {
        let legacy = previous_by_name.get(record.name.as_str()).map(|r| r.slug.clone())
            .unwrap_or_else(|| crate::store::folder_slug(&record.kind, &decode_modified_utf7(&record.name)));
        if legacy == record.slug { continue; }
        let source = root.join(&legacy);
        let target = root.join(&record.slug);
        if target.exists() { continue; }
        if source.join("index.json").is_file() && sources[&legacy.to_lowercase()].len() == 1 {
            std::fs::rename(&source, &target).map_err(|e| format!("迁移本地邮件文件夹失败：{}", e))?;
        } else {
            // 旧目录可能已混入不同文件夹的同 UID 邮件，保留原文件供人工核对。
            reset |= state.remove(&record.name).is_some();
        }
    }
    if reset { crate::store::write_sync_state(root, &state)?; }
    write_folder_map(root, next)
}

/// 文件夹原始名 → 本地 slug。
pub fn slug_for_folder(root: &Path, raw_name: &str) -> String {
    if raw_name.eq_ignore_ascii_case("inbox") {
        return "inbox".into();
    }
    read_folder_map(root)
        .into_iter()
        .find(|r| r.name == raw_name)
        .map(|r| r.slug)
        .unwrap_or_else(|| stable_folder_slug(raw_name, "other"))
}

/// CLI 用：用户给的文件夹名（slug 或原始名或显示名，大小写不敏感）→ slug。
pub fn resolve_folder_arg(root: &Path, arg: &str) -> String {
    let a = arg.trim();
    if a.is_empty() {
        return "inbox".into();
    }
    let records = read_folder_map(root);
    for r in &records {
        if r.slug.eq_ignore_ascii_case(a)
            || r.name.eq_ignore_ascii_case(a)
            || r.display_name.eq_ignore_ascii_case(a)
        {
            return r.slug.clone();
        }
    }
    let mut by_kind = records.iter().filter(|r| r.kind.eq_ignore_ascii_case(a));
    if let Some(record) = by_kind.next() {
        if by_kind.next().is_none() { return record.slug.clone(); }
    }
    a.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colliding_legacy_folders_are_kept_and_resynced_separately() {
        let path = tempfile::tempdir().unwrap();
        let root = path.path();
        let names = ["Projects/ML", "ProjectsML"];
        let old = root.join("ProjectsML");
        std::fs::create_dir(&old).unwrap();
        std::fs::write(old.join("index.json"), b"[]").unwrap();
        let mut state = crate::store::SyncState::new();
        for name in names {
            state.insert(name.into(), crate::store::FolderSyncState { uidvalidity: 2, last_uid: 42, flags_deep_synced_at: 0 });
        }
        crate::store::write_sync_state(root, &state).unwrap();
        let next = names.map(|name| FolderRecord {
            name: name.into(), kind: "other".into(), display_name: name.into(),
            slug: stable_folder_slug(name, "other"),
        });
        migrate_folder_map(root, &next).unwrap();
        assert!(old.join("index.json").exists());
        assert_ne!(slug_for_folder(root, names[0]), slug_for_folder(root, names[1]));
        assert!(crate::store::read_sync_state(root).is_empty());
    }

    #[test]
    fn unambiguous_legacy_folder_is_migrated_once() {
        let path = tempfile::tempdir().unwrap();
        let root = path.path();
        let old = root.join("Meetings");
        std::fs::create_dir(&old).unwrap();
        std::fs::write(old.join("index.json"), b"[]").unwrap();
        let record = FolderRecord {
            name: "Meetings".into(), kind: "other".into(), display_name: "Meetings".into(),
            slug: stable_folder_slug("Meetings", "other"),
        };
        migrate_folder_map(root, std::slice::from_ref(&record)).unwrap();
        migrate_folder_map(root, std::slice::from_ref(&record)).unwrap();
        assert!(!old.exists());
        assert!(root.join(record.slug).join("index.json").exists());
    }

    #[test]
    fn test_utf7_decode() {
        assert_eq!(decode_modified_utf7("INBOX"), "INBOX");
        // "已发送" 的 modified UTF-7: &XfJT0ZAB-
        assert_eq!(decode_modified_utf7("&XfJT0ZAB-"), "已发送");
        assert_eq!(decode_modified_utf7("a&b"), "a&b");
    }

    #[test]
    fn test_folder_kind() {
        assert_eq!(folder_kind(&[], "unread"), "virtual");
        assert_eq!(folder_kind(&[], "UNREAD"), "virtual");
        assert_eq!(folder_kind(&[], "INBOX"), "inbox");
        assert_eq!(folder_kind(&[], "已发送"), "sent");
        assert_eq!(folder_kind(&[], "Virus Items"), "other");
        assert_eq!(folder_kind(&["\\Sent".into()], "Sent Items"), "sent");
    }

    /// 回归：ASCII 无边界子串匹配会把 Essentials/Consent/Presentations 判成已发送，
    /// 进而让 find_folder_by_kind 选错目录、发信 APPEND 到别处。
    #[test]
    fn test_folder_kind_no_sent_substring_false_positive() {
        for name in ["Essentials", "Consent", "Presentations", "Consensus"] {
            assert_eq!(folder_kind(&[], name), "other", "{} 不该被判成 sent", name);
        }
        // 真正的已发送仍然要认出来
        assert_eq!(folder_kind(&[], "Sent"), "sent");
        assert_eq!(folder_kind(&[], "Sent Items"), "sent");
        assert_eq!(folder_kind(&[], "SentItems"), "sent");
        assert_eq!(folder_kind(&[], "已发送邮件"), "sent");
        assert_eq!(folder_kind(&[], "发件箱"), "sent");
    }

    /// 回归：同类误判也影响垃圾箱/归档，Consent 之类不该被判成 spam。
    #[test]
    fn test_folder_kind_other_kinds_unchanged() {
        assert_eq!(folder_kind(&[], "Junk E-mail"), "spam");
        assert_eq!(folder_kind(&[], "垃圾邮件"), "spam");
        assert_eq!(folder_kind(&[], "Deleted Items"), "trash");
        assert_eq!(folder_kind(&[], "Drafts"), "drafts");
        assert_eq!(folder_kind(&[], "Archive"), "archive");
        // "Receipts" 不含任何关键词
        assert_eq!(folder_kind(&[], "Receipts"), "other");
        assert_eq!(folder_kind(&[], "Unsorted"), "other");
    }

    #[test]
    fn test_contains_word_boundary() {
        assert!(contains_word("Sent Items", "sent"));
        assert!(contains_word("SentItems", "sent"));
        assert!(contains_word("sent", "sent"));
        // 词中间出现的不能算
        assert!(!contains_word("Essentials", "sent"));
        assert!(!contains_word("Consent", "sent"));
        assert!(!contains_word("Presentations", "sent"));
        assert!(!contains_word("Unsorted", "sent"));
        // 自定义名（前一词是驼峰尾巴）同样不算：宁可漏判成 other，
        // 也不能把用户自建目录误当成已发送
        assert!(!contains_word("MySent", "sent"));
        assert!(!contains_word("", "sent"));
    }
}
