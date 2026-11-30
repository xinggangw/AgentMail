// 事件流：<root>/events.jsonl，每行一个 JSON 对象。
// 超过 5MB 截断保留最后 2.5MB（行对齐）。写入失败绝不阻断主流程。

use serde_json::json;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

const MAX_BYTES: u64 = 5 * 1024 * 1024;
const KEEP_BYTES: usize = 5 * 1024 * 1024 / 2;

pub fn events_path(root: &Path) -> PathBuf {
    root.join("events.jsonl")
}

/// 事件目录：agent 通过 `agentmail events` 消费的稳定契约。
///
/// 每行一个 JSON 对象，除 `event` 与 `ts` 外还必须带上下表列出的字段。
/// 增删事件或改字段集都属于契约变更，README 的「事件格式」一节要同步更新。
/// test_event_catalog_matches_source 会扫描源码里所有 `events::emit` 发射点，
/// 保证两边不脱节。
pub const EVENT_CATALOG: &[(&str, &[&str])] = &[
    ("new_mail", &["folder", "uid", "subject", "from"]),
    ("new_mail_batch", &["folder", "count"]),
    ("sent", &["to", "subject", "message_id"]),
    ("send_failed", &["to", "subject", "attempts", "error"]),
    ("draft_pending", &["id", "subject", "to", "source"]),
    ("draft_approved", &["id", "subject", "to"]),
    ("draft_rejected", &["id", "subject", "to"]),
    ("sync", &["new", "outbox_sent", "outbox_failed", "drafts_pending", "duration_ms", "ok"]),
];

/// 按目录补齐 `event`/`ts` 之外的默认字段，避免某个发射点漏字段。
/// 缺字段的事件在 agent 侧会变成 `null`，宁可显式给默认值。
pub fn normalize(mut obj: serde_json::Value) -> serde_json::Value {
    if let (Some(name), Some(map)) = (
        obj.get("event").and_then(|v| v.as_str()).map(|s| s.to_string()),
        obj.as_object_mut(),
    ) {
        if let Some((_, fields)) = EVENT_CATALOG.iter().find(|(k, _)| *k == name) {
            for f in *fields {
                map.entry((*f).to_string())
                    .or_insert_with(|| serde_json::Value::String(String::new()));
            }
        }
    }
    obj
}

/// 追加一个事件（自动补 ts 字段）。任何失败都只写日志，不向调用方传播。
pub fn emit(root: &Path, obj: serde_json::Value) {
    if let Err(e) = emit_inner(root, obj) {
        crate::log::log("events", &format!("result=err msg={}", e));
    }
}

fn emit_inner(root: &Path, obj: serde_json::Value) -> Result<(), String> {
    let path = events_path(root);
    if let Some(parent) = path.parent() {
        crate::store::ensure_dir_0700(parent)?;
    }
    let mut obj = normalize(obj);
    if let Some(map) = obj.as_object_mut() {
        map.insert("ts".into(), json!(chrono::Local::now().timestamp()));
    }
    if let Ok(meta) = fs::metadata(&path) {
        if meta.len() > MAX_BYTES {
            rotate(&path);
        }
    }
    let mut line = serde_json::to_string(&obj).map_err(|e| e.to_string())?;
    line.push('\n');
    // 用 0600 追加写：事件行里有收发件人、主题、Message-ID，
    // 不能只靠父目录 0700 兜底，否则新文件会按 umask 落成 0644
    let mut f = crate::store::open_append_0600(&path).map_err(|e| format!("写事件失败：{}", e))?;
    f.write_all(line.as_bytes()).map_err(|e| format!("写事件失败：{}", e))
}

fn rotate(path: &Path) {
    if let Ok(data) = fs::read(path) {
        let start = data.len().saturating_sub(KEEP_BYTES);
        let tail = &data[start..];
        let cut = tail.iter().position(|&b| b == b'\n').map(|i| i + 1).unwrap_or(0);
        if fs::write(path, &tail[cut..]).is_ok() {
            crate::store::tighten_file_0600(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 目录与源码发射点必须一致：既不能有"目录里有但没人发"的事件类型，
    /// 也不能有"源码发了但目录没登记"的事件（后者会让 agent 侧拿到 null 字段）。
    #[test]
    fn test_event_catalog_matches_source() {
        let sources = [
            include_str!("main.rs"),
            include_str!("sync.rs"),
        ];
        // 从源码里扫出 "event": "xxx" 形式的发射点
        let mut emitted: Vec<String> = Vec::new();
        for src in sources {
            let mut rest = src;
            while let Some(i) = rest.find("\"event\": \"") {
                rest = &rest[i + 10..];
                if let Some(end) = rest.find('"') {
                    let name = &rest[..end];
                    if !emitted.iter().any(|e| e == name) {
                        emitted.push(name.to_string());
                    }
                }
            }
        }
        for (name, fields) in EVENT_CATALOG {
            assert!(
                emitted.iter().any(|e| e == name),
                "目录登记了 {} 但源码里没有发射点",
                name
            );
            // 源码里的事件类型必须都在目录中登记
            let _ = fields;
        }
        for name in &emitted {
            assert!(
                EVENT_CATALOG.iter().any(|(k, _)| k == name),
                "源码发射了 {} 但事件目录里没有登记，agent 侧会拿到缺字段的行",
                name
            );
        }
        assert!(emitted.len() >= 8, "事件类型过少，覆盖核查失效：{}", emitted.len());
    }

    /// 每类事件按目录逐字段核对：normalize 补齐缺失字段，保证 agent 侧读到的是字符串而非 null。
    #[test]
    fn test_every_event_type_has_all_catalog_fields() {
        let dir = std::env::temp_dir().join(format!("agentmail-evcat-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        crate::store::ensure_dir_0700(&dir).unwrap();
        for (name, _fields) in EVENT_CATALOG {
            // 故意只给 event 字段，其余交给 normalize 补齐
            emit(&dir, json!({ "event": name }));
        }
        let content = fs::read_to_string(events_path(&dir)).unwrap();
        let lines: Vec<serde_json::Value> = content
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), EVENT_CATALOG.len());
        for (v, (name, fields)) in lines.iter().zip(EVENT_CATALOG.iter()) {
            assert_eq!(v["event"], *name);
            assert!(v["ts"].as_i64().unwrap() > 0, "{} 缺 ts", name);
            for f in *fields {
                assert!(
                    !v[*f].is_null(),
                    "{} 事件缺字段 {}（normalize 未补齐）",
                    name,
                    f
                );
            }
        }
        let _ = fs::remove_dir_all(&dir);
    }

    /// 新增事件类型时容易漏掉 ts 之外的必填字段，这里用真实载荷再走一遍。
    #[test]
    fn test_realistic_payloads_roundtrip() {
        let dir = std::env::temp_dir().join(format!("agentmail-evreal-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        crate::store::ensure_dir_0700(&dir).unwrap();
        let samples = vec![
            json!({"event":"new_mail","folder":"inbox","uid":42,"subject":"项目指南","from":"a@b.c"}),
            json!({"event":"new_mail_batch","folder":"inbox","count":25}),
            json!({"event":"sent","to":"x@y.z","subject":"季度报告","message_id":"<m@agentmail.local>"}),
            json!({"event":"send_failed","to":"x@y.z","subject":"季度报告","attempts":2,"error":"SMTP 连接超时"}),
            json!({"event":"draft_pending","id":"u1","subject":"待批","to":"a@b.c","source":"cli"}),
            json!({"event":"draft_approved","id":"u1","subject":"待批","to":"a@b.c"}),
            json!({"event":"draft_rejected","id":"u1","subject":"待批","to":"a@b.c"}),
            json!({"event":"sync","ok":true,"new":3,"outbox_sent":1,"outbox_failed":0,"drafts_pending":2,"duration_ms":812}),
        ];
        for s in &samples {
            emit(&dir, s.clone());
        }
        let content = fs::read_to_string(events_path(&dir)).unwrap();
        let lines: Vec<serde_json::Value> = content
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), samples.len());
        for (v, s) in lines.iter().zip(samples.iter()) {
            assert_eq!(v["event"], s["event"]);
            // 原始载荷里的字段值不能被 normalize 改写
            for (k, val) in s.as_object().unwrap() {
                if k == "event" { continue; }
                assert_eq!(&v[k], val, "{} 事件的 {} 字段被改写", s["event"], k);
            }
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_events_format_and_rotation() {
        let dir = std::env::temp_dir().join(format!("agentmail-events-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        emit(&dir, json!({"event":"new_mail","folder":"inbox","uid":1,"subject":"测试","from":"a@b.c"}));
        let content = fs::read_to_string(events_path(&dir)).unwrap();
        let line: serde_json::Value = serde_json::from_str(content.trim()).unwrap();
        assert_eq!(line["event"], "new_mail");
        assert_eq!(line["uid"], 1);
        assert!(line["ts"].as_i64().unwrap() > 0);
        // 旋转
        let big = format!("{}\n", "x".repeat(5 * 1024 * 1024 + 100));
        fs::write(events_path(&dir), &big).unwrap();
        emit(&dir, json!({"event":"sync","new":0}));
        let meta = fs::metadata(events_path(&dir)).unwrap();
        assert!(meta.len() <= KEEP_BYTES as u64 + 4096);
        let tail = fs::read_to_string(events_path(&dir)).unwrap();
        assert!(tail.contains("\"sync\""));
        let _ = fs::remove_dir_all(&dir);
    }
}
