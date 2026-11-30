use std::fs;
use std::io::Write;
use std::path::PathBuf;

const MAX_BYTES: u64 = 2 * 1024 * 1024;
const KEEP_BYTES: usize = 1024 * 1024;

pub fn log_path() -> Option<PathBuf> {
    Some(dirs::config_dir()?.join("agentmail").join("diagnostics.log"))
}

// Only fixed diagnostic labels and timing fields may cross the log boundary.
// Stop at the first free-form field: subsequent tokens may belong to its value.
fn diagnostic_fields(message: &str) -> String {
    let mut fields = Vec::new();
    for field in message.split_ascii_whitespace() {
        let allowed = matches!(field,
            "result=ok" | "result=err" | "result=skipped_custom_store_path" |
            "stage=begin" | "stage=done" | "stage=imap_login" | "stage=keychain_get" |
            "stage=keychain_set" | "stage=refresh_credential_store" | "stage=start" |
            "stage=starttls" | "stage=store_init" | "stage=tcp_connect" | "stage=tls_handshake" |
            "stage=write_settings" | "event=attach_decode" | "event=attach_load" |
            "event=auto_login" | "event=build" | "event=clear_password" | "event=compatible_fetch" |
            "event=connect_retry" | "event=done" | "event=draft_pending" | "event=first_inbox_batch" |
            "event=keychain_service" | "event=mailstore_dir" | "event=migrate_v1_v2" |
            "event=outbox" | "event=reconnect_retry" | "event=reject" | "event=remove_account" |
            "event=smtp" | "event=start" | "event=switch_account"
        ) || field.split_once('=').is_some_and(|(key,value)|
            matches!(key, "elapsed_ms" | "total_ms") && value.len() <= 9 &&
            !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()));
        if !allowed { break; }
        fields.push(field);
    }
    if fields.is_empty() { "activity".into() } else { fields.join(" ") }
}

/// 追加一行：[2026-10-02 09:15:33] [tag] msg
pub fn log(tag: &str, msg: &str) {
    // 测试运行不写真日志文件（避免污染真实配置目录）
    if cfg!(test) {
        return;
    }
    let safe_message = if tag == "frontend" { "activity".into() } else { diagnostic_fields(msg) };
    write_line(log_path(), tag, &safe_message);
}

fn write_line(path: Option<PathBuf>, tag: &str, msg: &str) {
    let path = match path {
        Some(p) => p,
        None => return,
    };
    if let Some(parent) = path.parent() {
        let _ = crate::store::ensure_dir_0700(parent);
    }
    if let Ok(meta) = fs::metadata(&path) {
        if meta.len() > MAX_BYTES {
            rotate(&path);
        }
    }
    let ts = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
    let line = format!("[{}] [{}] {}\n", ts, tag, msg.replace('\n', " "));
    // 0600：与邮件库同一套权限约定，日志里的 email/host 不该是全局可读
    if let Ok(mut f) = crate::store::open_append_0600(&path) {
        let _ = f.write_all(line.as_bytes());
    }
}

fn rotate(path: &PathBuf) {
    if let Ok(data) = fs::read(path) {
        let start = data.len().saturating_sub(KEEP_BYTES);
        let tail = &data[start..];
        // 对齐到行边界
        let cut = tail.iter().position(|&b| b == b'\n').map(|i| i + 1).unwrap_or(0);
        if fs::write(path, &tail[cut..]).is_ok() {
            crate::store::tighten_file_0600(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_form_values_do_not_enter_diagnostics() {
        assert_eq!(diagnostic_fields("event=draft_pending subject=private elapsed_ms=123"), "event=draft_pending");
        assert_eq!(diagnostic_fields("folder=private result=ok"), "activity");
        assert_eq!(diagnostic_fields("stage=imap_login result=err elapsed_ms=18 msg=private"), "stage=imap_login result=err elapsed_ms=18");
    }

    #[test]
    fn test_log_writes_and_rotates() {
        let dir = std::env::temp_dir().join(format!("hust-mail-logtest-{}", std::process::id()));
        let path = dir.join("app.log");
        let _ = fs::remove_dir_all(&dir);
        write_line(Some(path.clone()), "login", "stage=imap_login result=ok elapsed_ms=123");
        let content = fs::read_to_string(&path).unwrap();
        assert!(content.contains("[login] stage=imap_login result=ok elapsed_ms=123"));
        assert!(content.starts_with('['));
        assert!(content.ends_with('\n'));
        // 多行消息压成单行
        write_line(Some(path.clone()), "sync", "line1\nline2");
        let content = fs::read_to_string(&path).unwrap();
        assert_eq!(content.lines().count(), 2);
        // 旋转：造一个 >2MB 文件
        let big = "x".repeat(2 * 1024 * 1024 + 10);
        fs::write(&path, format!("{}\n", big)).unwrap();
        write_line(Some(path.clone()), "rotate", "after");
        let meta = fs::metadata(&path).unwrap();
        assert!(meta.len() <= KEEP_BYTES as u64 + 1024);
        let content = fs::read_to_string(&path).unwrap();
        assert!(content.contains("[rotate] after"));
        let _ = fs::remove_dir_all(&dir);
    }
}
