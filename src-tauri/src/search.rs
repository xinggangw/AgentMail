// 本地邮件库全文搜索：GUI 的 search_messages 命令与 CLI 的 search 子命令共用。

use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, UNIX_EPOCH};
use std::fs;
use std::path::Path;

#[derive(Deserialize, Default, Debug)]
pub struct SearchFilter {
    #[serde(default)]
    pub query: String,
    #[serde(default)]
    pub from: String,
    #[serde(default)]
    pub to: String,
    #[serde(default)]
    pub date_from: i64,
    #[serde(default)]
    pub date_to: i64,
    #[serde(default)]
    pub has_attachment: bool,
    #[serde(default)]
    pub folder: String,
    #[serde(default)]
    pub unread_only: bool,
}

#[derive(Serialize, Debug)]
pub struct SearchHit {
    pub folder: String,
    pub folder_display: String,
    pub uid: u32,
    pub from_name: String,
    pub from_email: String,
    pub subject: String,
    pub date_unix: i64,
    pub seen: bool,
    pub snippet: String,
}

/// 在正文（已 lowercase）中找首个匹配位置，截取前后约 30 字符（字符边界安全）。
pub fn make_snippet(body_lower: &str, pos: usize) -> String {
    let start = body_lower.floor_char_boundary(pos.saturating_sub(30));
    let end = body_lower.floor_char_boundary((pos + 30).min(body_lower.len()));
    let mut s = String::new();
    if start > 0 {
        s.push('…');
    }
    s.push_str(body_lower[start..end].replace('\n', " ").trim());
    if end < body_lower.len() {
        s.push('…');
    }
    s
}

/// index.json 级别的过滤（纯函数）。query/to 需读文件，不在此判断。
/// from_lower 由调用方统一小写一次，避免逐条目重复分配。
pub fn entry_matches(e: &crate::store::IndexEntry, f: &SearchFilter, from_lower: &str) -> bool {
    if f.has_attachment && !e.has_attachments {
        return false;
    }
    if f.date_from > 0 && e.date_unix < f.date_from {
        return false;
    }
    if f.date_to > 0 && e.date_unix > f.date_to {
        return false;
    }
    if !from_lower.is_empty()
        && !e.from_name.to_lowercase().contains(from_lower)
        && !e.from_email.to_lowercase().contains(from_lower)
    {
        return false;
    }
    true
}

// The mail files remain the source of truth. Opening or updating the cache may fail
// independently (for example an offline disk, interrupted rebuild, or busy CLI).
fn search_database(root: &Path) -> Result<Connection, String> {
    let dir = root.join(".search-index");
    crate::store::ensure_dir_0700(&dir)?;
    let path = dir.join("v1.sqlite3");
    let db = Connection::open(&path).map_err(|e| e.to_string())?;
    crate::store::tighten_file_0600(&path);
    db.busy_timeout(Duration::from_millis(600)).map_err(|e| e.to_string())?;
    db.execute_batch(
        "PRAGMA secure_delete=ON;
         CREATE TABLE IF NOT EXISTS folders (slug TEXT PRIMARY KEY, stamp TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS files (id INTEGER PRIMARY KEY, slug TEXT, file TEXT, stamp TEXT, uid INTEGER, UNIQUE(slug,file));
         CREATE VIRTUAL TABLE IF NOT EXISTS bodies USING fts5(body, tokenize='trigram case_sensitive 1');",
    ).map_err(|e| e.to_string())?;
    Ok(db)
}

fn file_stamp(path: &Path) -> Option<String> {
    let metadata = fs::metadata(path).ok()?;
    let time = metadata.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    Some(format!("{}:{}", metadata.len(), time.as_nanos()))
}

fn body_candidates(
    db: &mut Connection,
    dir: &Path,
    slug: &str,
    index: &[crate::store::IndexEntry],
    index_stamp: &str,
    query: &str,
) -> Option<HashSet<u32>> {
    let cached: Option<String> = db.query_row("SELECT stamp FROM folders WHERE slug=?1", [slug], |r| r.get(0)).ok();
    if cached.as_deref() != Some(index_stamp) {
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).ok()?;
        let mut previous: HashMap<String, (i64, String)> = {
            let mut stmt = tx.prepare("SELECT file,id,stamp FROM files WHERE slug=?1").ok()?;
            let rows = stmt.query_map([slug], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?)))).ok()?;
            rows.collect::<Result<_, _>>().ok()?
        };
        // Update both ordinary SQLite pages and FTS posting lists on deletion.
        tx.execute("INSERT INTO bodies(bodies,rank) VALUES('secure-delete',1)", []).ok()?;
        {
            let mut delete_body = tx.prepare("DELETE FROM bodies WHERE rowid=?1").ok()?;
            let mut delete_file = tx.prepare("DELETE FROM files WHERE id=?1").ok()?;
            let mut insert_file = tx.prepare("INSERT INTO files(slug,file,stamp,uid) VALUES(?1,?2,?3,?4)").ok()?;
            let mut insert_body = tx.prepare("INSERT INTO bodies(rowid,body) VALUES(?1,?2)").ok()?;
            for entry in index {
                let path = dir.join(&entry.file);
                let old = previous.remove(&entry.file);
                let stamp = file_stamp(&path)?;
                if let Some((id, old_stamp)) = old {
                    if old_stamp == stamp { continue; }
                    delete_body.execute([id]).ok()?;
                    delete_file.execute([id]).ok()?;
                }
                let text = fs::read_to_string(&path).ok()?;
                let body = text.split_once("\n\n").map(|(_, body)| body).unwrap_or("");
                insert_file.execute(params![slug, entry.file, stamp, entry.uid]).ok()?;
                insert_body.execute(params![tx.last_insert_rowid(), body.to_lowercase()]).ok()?;
            }
            for (id, _) in previous.into_values() {
                delete_body.execute([id]).ok()?;
                delete_file.execute([id]).ok()?;
            }
        }
        if file_stamp(&dir.join("index.json")).as_deref() != Some(index_stamp) { return None; }
        tx.execute("INSERT OR REPLACE INTO folders VALUES(?1,?2)", params![slug, index_stamp]).ok()?;
        tx.commit().ok()?;
    }
    // LIKE patterns and FTS operators are literal text in the existing search.
    let (sql, token) = if query.chars().take(3).count() < 3 || query.contains('\0') {
        ("SELECT uid FROM files JOIN bodies ON bodies.rowid=files.id WHERE slug=?1 AND instr(body,?2)>0", query.to_owned())
    } else {
        ("SELECT uid FROM bodies JOIN files ON files.id=bodies.rowid WHERE slug=?1 AND bodies MATCH ?2",
         format!("\"{}\"", query.replace('"', "\"\"")))
    };
    let mut stmt = db.prepare(sql).ok()?;
    let rows = stmt.query_map(params![slug, token], |r| r.get(0)).ok()?;
    let result = rows.collect::<Result<HashSet<_>, _>>().ok()?;
    (file_stamp(&dir.join("index.json")).as_deref() == Some(index_stamp)).then_some(result)
}

pub fn clear_search_index(root: &Path) -> Result<(), String> {
    let db = search_database(root)?;
    db.execute_batch("BEGIN IMMEDIATE;
        INSERT INTO bodies(bodies,rank) VALUES('secure-delete',1);
        DELETE FROM bodies; DELETE FROM files; DELETE FROM folders; COMMIT;")
        .map_err(|e| e.to_string())
}

/// 搜索整个账号存储（或 filter.folder 指定的文件夹）。
pub fn search_store(root: &Path, filter: &SearchFilter, limit: u32) -> Result<Vec<SearchHit>, String> {
    search_store_with(root, filter, limit, &|dir| {
        std::sync::Arc::new(crate::store::read_index(dir))
    })
}

/// 同上，但 index.json 的读取方式可注入——GUI 传入带 mtime 校验的缓存，
/// 连续击键的增量搜索不必每键都重新解析全部索引；CLI 用默认的直接读盘。
pub fn search_store_with(
    root: &Path,
    filter: &SearchFilter,
    limit: u32,
    read_index: &dyn Fn(&Path) -> std::sync::Arc<Vec<crate::store::IndexEntry>>,
) -> Result<Vec<SearchHit>, String> {
    let q = filter.query.trim().to_lowercase();
    let to_q = filter.to.trim().to_lowercase();
    let from_q = filter.from.trim().to_lowercase();
    let limit = if limit == 0 { 100 } else { limit } as usize;
    let fmap = crate::folders::read_folder_map(root);
    let mut hits: Vec<SearchHit> = Vec::new();
    let rd = match fs::read_dir(root) {
        Ok(r) => r,
        Err(e) => return Err(format!("读取本地邮件存储失败：{}", e)),
    };
    let mut db = if q.is_empty() { None } else { search_database(root).ok() };
    for ent in rd.flatten() {
        let dir = ent.path();
        if !dir.is_dir() || !dir.join("index.json").exists() {
            continue;
        }
        let slug = ent.file_name().to_string_lossy().to_string();
        if !fmap.is_empty() && !fmap.iter().any(|f| f.slug == slug) { continue; }
        let (raw_name, display) = fmap
            .iter()
            .find(|f| f.slug == slug)
            .map(|f| (f.name.clone(), f.display_name.clone()))
            .unwrap_or_else(|| (slug.clone(), slug.clone()));
        if !filter.folder.is_empty() && raw_name != filter.folder {
            continue;
        }
        let stamp = file_stamp(&dir.join("index.json"));
        let index = read_index(&dir);
        let candidates = db.as_mut().zip(stamp.as_deref())
            .and_then(|(db, stamp)| body_candidates(db, &dir, &slug, &index, stamp, &q));
        for e in index.iter() {
            if filter.unread_only && e.seen || !entry_matches(e, filter, &from_q) {
                continue;
            }
            // 主题/发件人已命中且无收件人过滤时，结果已确定，不必再读正文文件。
            // 大邮箱里这是搜索热路径上最主要的 IO 来源。
            let head_hit = q.is_empty()
                || e.subject.to_lowercase().contains(&q)
                || e.from_name.to_lowercase().contains(&q)
                || e.from_email.to_lowercase().contains(&q);
            if head_hit && to_q.is_empty() {
                hits.push(SearchHit {
                    folder: raw_name.clone(),
                    folder_display: display.clone(),
                    uid: e.uid,
                    from_name: e.from_name.clone(),
                    from_email: e.from_email.clone(),
                    subject: e.subject.clone(),
                    date_unix: e.date_unix,
                    seen: e.seen,
                    snippet: String::new(),
                });
                continue;
            }
            if !head_hit && candidates.as_ref().is_some_and(|uids| !uids.contains(&e.uid)) {
                continue;
            }
            // 匹配条件 = (主题/发件人命中 或 正文命中) 且 收件人过滤通过。
            // 两者必须独立求值再合并：早先把正文命中写成 `if !matched { matched = true }`，
            // 会把 to 过滤刚判掉的条目又捞回来，等于 to 过滤形同虚设。
            let mut body_hit = false;
            let mut to_ok = to_q.is_empty();
            let mut file_read = true;
            let mut snippet = String::new();
            if !q.is_empty() || !to_q.is_empty() {
                match fs::read_to_string(dir.join(&e.file)) {
                    Ok(text) => {
                        let (head, body) = match text.find("\n\n") {
                            Some(i) => (&text[..i], &text[i + 2..]),
                            None => (text.as_str(), ""),
                        };
                        if !to_q.is_empty() {
                            let to_line = head
                                .lines()
                                .find(|l| l.starts_with("To: "))
                                .map(|l| l.to_lowercase())
                                .unwrap_or_default();
                            to_ok = to_line.contains(&to_q);
                        }
                        if !q.is_empty() {
                            let bl = body.to_lowercase();
                            if let Some(pos) = bl.find(&q) {
                                body_hit = true;
                                snippet = make_snippet(&bl, pos);
                            }
                        }
                    }
                    // 读不到文件就无法判定收件人与正文，整条判为不匹配。
                    // 早前 `if let Ok(..)` 直接跳过整块，matched 保持初值 true，
                    // 于是 to 过滤被静默忽略，返回一堆收件人根本不符的命中。
                    Err(_) => file_read = false,
                }
            }
            let matched = file_read && (head_hit || body_hit) && to_ok;
            if matched {
                hits.push(SearchHit {
                    folder: raw_name.clone(),
                    folder_display: display.clone(),
                    uid: e.uid,
                    from_name: e.from_name.clone(),
                    from_email: e.from_email.clone(),
                    subject: e.subject.clone(),
                    date_unix: e.date_unix,
                    seen: e.seen,
                    snippet,
                });
            }
        }
    }
    hits.sort_by(|a, b| b.date_unix.cmp(&a.date_unix));
    hits.truncate(limit);
    Ok(hits)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{self, IndexEntry, MessageRecord};
    use std::path::PathBuf;

    /// fixture 目录按 tag 隔离：测试默认并行跑，共用同一目录会互相 remove_dir_all 踩踏。
    fn fixture_store(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("agentmail-search-{}-{}", std::process::id(), tag));
        let _ = fs::remove_dir_all(&dir);
        let inbox = dir.join("inbox");
        let mut entries = vec![
            IndexEntry {
                uid: 1, from_name: "张三".into(), from_email: "zhang@x.com".into(),
                subject: "基金项目指南".into(), date_unix: 100, seen: true,
                ..Default::default()
            },
            IndexEntry {
                uid: 2, from_name: "李四".into(), from_email: "li@x.com".into(),
                subject: "会议纪要".into(), date_unix: 200, seen: false,
                has_attachments: true, ..Default::default()
            },
            IndexEntry {
                uid: 3, from_name: "张三".into(), from_email: "zhang@x.com".into(),
                subject: "报销流程".into(), date_unix: 300, seen: false,
                ..Default::default()
            },
        ];
        for (i, body, to) in [
            (0usize, "指南正文：国家自然科学基金申报……", "me@hust.edu.cn"),
            (1, "本周会议讨论缺陷检测进展", "team@x.com"),
            (2, "正文含基金二字", "me@hust.edu.cn"),
        ] {
            let rec = MessageRecord {
                uid: entries[i].uid, from: &format!("{} <{}>", entries[i].from_name, entries[i].from_email),
                to, cc: "", date_unix: entries[i].date_unix, subject: &entries[i].subject,
                folder_raw: "INBOX", message_id: "", references: &[],
                seen: entries[i].seen, flagged: false, attachments: &[], body_text: body,
            };
            // write_message_file 自己生成文件名，回填到 index
            entries[i].file = store::write_message_file(&inbox, &rec).unwrap();
        }
        store::write_index(&inbox, &entries).unwrap();
        dir
    }

    #[test]
    fn test_search_fixture() {
        let dir = fixture_store("fixture");
        // 主题命中
        let hits = search_store(&dir, &SearchFilter { query: "指南".into(), ..Default::default() }, 0).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].uid, 1);
        // 正文命中 + 摘要
        let hits = search_store(&dir, &SearchFilter { query: "基金".into(), ..Default::default() }, 0).unwrap();
        assert_eq!(hits.len(), 2); // uid1 主题命中, uid3 正文命中
        let body_hit = hits.iter().find(|h| h.uid == 3).unwrap();
        assert!(body_hit.snippet.contains("基金"));
        // from 过滤
        let hits = search_store(&dir, &SearchFilter { query: "基金".into(), from: "李四".into(), ..Default::default() }, 0).unwrap();
        assert!(hits.is_empty());
        // has_attachment
        let hits = search_store(&dir, &SearchFilter { has_attachment: true, ..Default::default() }, 0).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].uid, 2);
        // 日期范围
        let hits = search_store(&dir, &SearchFilter { date_from: 150, date_to: 250, ..Default::default() }, 0).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].uid, 2);
        // to 过滤（读文件头）
        let hits = search_store(&dir, &SearchFilter { to: "team@x.com".into(), ..Default::default() }, 0).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].uid, 2);
        // 排序：新在前
        let hits = search_store(&dir, &SearchFilter::default(), 0).unwrap();
        assert_eq!(hits[0].uid, 3);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn body_index_updates_existing_rows_and_drops_expunged_messages() {
        let root = fixture_store("update-cache");
        let dir = root.join("inbox");
        let mut index = store::read_index(&dir);
        let mut db = search_database(&root).unwrap();
        let query = |db: &mut Connection, index: &[IndexEntry], term| {
            body_candidates(db, &dir, "inbox", index, &file_stamp(&dir.join("index.json")).unwrap(), term).unwrap()
        };
        assert_eq!(query(&mut db, &index, "缺陷检测"), HashSet::from([2]));
        let file = dir.join(&index[1].file);
        store::write_file_0600(&file, b"To: team@example.invalid\n\nAnother query").unwrap();
        index.remove(0);
        store::write_index(&dir, &index).unwrap();
        assert!(query(&mut db, &index, "缺陷检测").is_empty());
        assert_eq!(query(&mut db, &index, "another query"), HashSet::from([2]));
        assert!(query(&mut db, &index, "自然科学").is_empty());
        clear_search_index(&root).unwrap();
        assert_eq!(db.query_row("SELECT COUNT(*) FROM bodies", [], |r| r.get::<_, u32>(0)).unwrap(), 0);
        drop(db);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn test_search_to_filter_not_skipped_when_file_missing() {
        // 回归：索引里有条目但 .txt 被删（agent 手动删、索引与文件不一致）时，
        // 早前 `if let Ok(text)` 会整块跳过，matched 保持初值 true，
        // 于是"收件人含 X"的过滤被静默忽略，返回一堆不满足条件的命中。
        let dir = fixture_store("missing");
        let inbox = store::folder_dir(&dir, &store::folder_slug("inbox", "INBOX"));
        let idx = store::read_index(&inbox);
        fs::remove_file(inbox.join(&idx[1].file)).unwrap(); // 删掉 team@x.com 那封
        let hits = search_store(
            &dir,
            &SearchFilter { to: "team@x.com".into(), ..Default::default() },
            0,
        )
        .unwrap();
        assert!(hits.is_empty(), "文件读不到时不能返回任何命中，实际 {:?}", hits.len());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_search_to_filter_survives_body_hit() {
        // 回归：同时给 q 和 to 时，正文命中曾用 `if !matched { matched = true }`
        // 把 to 过滤刚判掉的条目又捞回来，等于 to 过滤形同虚设。
        let dir = fixture_store("survives");
        // uid3 正文含"基金"、To 是 me@hust.edu.cn；用 team@x.com 过滤必须落空
        let hits = search_store(
            &dir,
            &SearchFilter { query: "基金".into(), to: "team@x.com".into(), ..Default::default() },
            0,
        )
        .unwrap();
        assert!(hits.is_empty(), "收件人不符就不该命中，实际 {:?}", hits.len());
        // 反过来只给 q，仍应正常全文命中 2 条
        let hits = search_store(
            &dir,
            &SearchFilter { query: "基金".into(), ..Default::default() },
            0,
        )
        .unwrap();
        assert_eq!(hits.len(), 2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_search_empty_filter_matches_all() {
        let dir = fixture_store("empty");
        let hits = search_store(&dir, &SearchFilter::default(), 0).unwrap();
        assert_eq!(hits.len(), 3, "空条件应返回全部 3 条");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_make_snippet() {
        let body = format!("{}关键词{}", "a".repeat(100), "b".repeat(100));
        let bl = body.to_lowercase();
        let pos = bl.find("关键词").unwrap();
        let s = make_snippet(&bl, pos);
        assert!(s.contains("关键词"));
        assert!(s.starts_with('…'));
        let s2 = make_snippet("关键词在开头", 0);
        assert!(!s2.starts_with('…'));
    }
}
