// 设置文件（v2 多账号格式）：~/Library/Application Support/agentmail/settings.json
// 供 GUI 与 CLI 共享。v1 扁平格式读取时自动迁移为 v2 并回写。

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum OAuthProvider {
    Google,
    Microsoft,
}

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
pub struct AccountCfg {
    pub email: String,
    pub imap_host: String,
    pub imap_port: u16,
    pub smtp_host: String,
    pub smtp_port: u16,
    #[serde(default)]
    pub signature: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_provider: Option<OAuthProvider>,
}

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
pub struct Settings {
    #[serde(default)]
    pub active: String,
    #[serde(default)]
    pub store_path: String,
    #[serde(default)]
    pub accounts: Vec<AccountCfg>,
}

/// v1（扁平）格式，用于迁移。
#[derive(Deserialize, Default)]
struct SettingsV1 {
    #[serde(default)]
    email: String,
    #[serde(default)]
    imap_host: String,
    #[serde(default)]
    imap_port: u16,
    #[serde(default)]
    smtp_host: String,
    #[serde(default)]
    smtp_port: u16,
    #[serde(default)]
    store_path: String,
}

pub fn settings_path() -> Result<PathBuf, String> {
    let dir = dirs::config_dir().ok_or("无法定位配置目录")?;
    Ok(dir.join("agentmail").join("settings.json"))
}

pub fn write_settings_to(p: &Path, s: &Settings) -> Result<(), String> {
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("创建配置目录失败：{}", e))?;
    }
    let data = serde_json::to_string_pretty(s).map_err(|e| e.to_string())?;
    crate::store::write_file_0600(p, data.as_bytes())
}

/// 读取设置；v1 扁平格式自动迁移为 v2 并回写。
pub fn read_settings_from(p: &Path) -> Option<Settings> {
    let data = fs::read_to_string(p).ok()?;
    let v: serde_json::Value = serde_json::from_str(&data).ok()?;
    if v.get("accounts").is_some() {
        return serde_json::from_value(v).ok();
    }
    let v1: SettingsV1 = serde_json::from_value(v).ok()?;
    if v1.email.is_empty() {
        return None;
    }
    let s = Settings {
        active: v1.email.clone(),
        store_path: v1.store_path,
        accounts: vec![AccountCfg {
            email: v1.email,
            imap_host: v1.imap_host,
            imap_port: v1.imap_port,
            smtp_host: v1.smtp_host,
            smtp_port: v1.smtp_port,
            signature: String::new(),
            oauth_provider: None,
        }],
    };
    let _ = write_settings_to(p, &s);
    crate::log::log("settings", &format!("event=migrate_v1_v2 active={}", s.active));
    Some(s)
}

pub fn read_settings() -> Option<Settings> {
    read_settings_from(&settings_path().ok()?)
}

pub fn write_settings(s: &Settings) -> Result<(), String> {
    write_settings_to(&settings_path()?, s)
}

pub fn upsert_account(s: &mut Settings, acc: AccountCfg) {
    // 就地替换而不是 retain+push：后者每次调用都会把账号挪到列表末尾，
    // 于是"保存一次设置"这种无关操作也会让当前账号在切换器里跳到最下面
    match s.accounts.iter().position(|a| a.email == acc.email) {
        Some(p) => s.accounts[p] = acc,
        None => s.accounts.push(acc),
    }
}

pub fn remove_account_from(s: &mut Settings, email: &str) {
    s.accounts.retain(|a| a.email != email);
    if s.active == email {
        s.active = String::new();
    }
}

impl Settings {
    pub fn active_account(&self) -> Option<&AccountCfg> {
        self.accounts.iter().find(|a| a.email == self.active)
    }
}

/// CLI/通用：解析账号邮件存储根目录 = <store_path 或默认 base>/<email>。
pub fn resolve_store_root(account_override: Option<&str>) -> Result<PathBuf, String> {
    let s = read_settings().ok_or("没有已保存的账号设置（请先运行 AgentMail 登录）")?;
    let email = match account_override {
        Some(a) if !a.trim().is_empty() => a.trim().to_string(),
        _ => {
            if s.active.is_empty() {
                return Err("没有活跃账号（请先在 AgentMail 中登录）".into());
            }
            s.active.clone()
        }
    };
    Ok(crate::store::account_root(&s.store_path, &email))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_settings_migration_v1_v2() {
        let dir = std::env::temp_dir().join(format!("agentmail-set-{}", std::process::id()));
        let p = dir.join("settings.json");
        fs::create_dir_all(&dir).unwrap();
        fs::write(&p, r#"{"email":"a@hust.edu.cn","imap_host":"mail.hust.edu.cn","imap_port":993,"smtp_host":"mail.hust.edu.cn","smtp_port":465,"store_path":""}"#).unwrap();
        let s = read_settings_from(&p).unwrap();
        assert_eq!(s.active, "a@hust.edu.cn");
        assert_eq!(s.accounts.len(), 1);
        assert_eq!(s.accounts[0].imap_port, 993);
        let raw = fs::read_to_string(&p).unwrap();
        assert!(raw.contains("\"accounts\""));
        let s2 = read_settings_from(&p).unwrap();
        assert_eq!(s2.accounts.len(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    /// 回归：早前 upsert_account 是 retain+push，每次调用都把账号挪到列表末尾。
    /// save_settings / do_login 都会调它，于是"改一下服务器端口"这种无关操作
    /// 也会让当前账号在切换器里跳到最下面。
    #[test]
    fn test_upsert_preserves_account_order() {
        let mk = |e: &str, p: u16| AccountCfg {
            email: e.into(), imap_host: "h".into(), imap_port: p,
            smtp_host: "s".into(), smtp_port: 465, signature: String::new(),
            oauth_provider: None,
        };
        let mut s = Settings::default();
        upsert_account(&mut s, mk("a@x.com", 993));
        upsert_account(&mut s, mk("b@x.com", 993));
        upsert_account(&mut s, mk("c@x.com", 993));
        // 更新中间那个：只改端口，顺序必须不变
        upsert_account(&mut s, mk("b@x.com", 143));
        let order: Vec<&str> = s.accounts.iter().map(|a| a.email.as_str()).collect();
        assert_eq!(order, vec!["a@x.com", "b@x.com", "c@x.com"], "更新不应重排账号列表");
        assert_eq!(s.accounts[1].imap_port, 143, "端口应已被更新");
        // 更新第一个与最后一个，同样不重排
        upsert_account(&mut s, mk("a@x.com", 993));
        upsert_account(&mut s, mk("c@x.com", 993));
        let order2: Vec<&str> = s.accounts.iter().map(|a| a.email.as_str()).collect();
        assert_eq!(order2, vec!["a@x.com", "b@x.com", "c@x.com"]);
        // 新账号仍然追加到末尾
        upsert_account(&mut s, mk("d@x.com", 993));
        assert_eq!(s.accounts.len(), 4);
        assert_eq!(s.accounts[3].email, "d@x.com");
    }

    #[test]
    fn test_upsert_remove_account() {
        let mk = |e: &str| AccountCfg {
            email: e.into(), imap_host: "h".into(), imap_port: 993,
            smtp_host: "s".into(), smtp_port: 465, signature: String::new(),
            oauth_provider: None,
        };
        let mut s = Settings::default();
        upsert_account(&mut s, mk("a@x.com"));
        upsert_account(&mut s, mk("b@x.com"));
        s.active = "a@x.com".into();
        upsert_account(&mut s, mk("a@x.com"));
        assert_eq!(s.accounts.len(), 2);
        remove_account_from(&mut s, "a@x.com");
        assert_eq!(s.accounts.len(), 1);
        assert_eq!(s.active, "");
        remove_account_from(&mut s, "not-exist@x.com");
        assert_eq!(s.accounts.len(), 1);
    }
}
