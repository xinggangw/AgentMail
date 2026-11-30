use agentmail_lib::settings::OAuthProvider;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpListener};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use url::Url;

const PATH: &str = "/agentmail-oauth";
const KEYCHAIN_SERVICE: &str = "agentmail-oauth";

#[derive(Clone, Copy)]
struct Provider {
    id: &'static str,
    secret: Option<&'static str>,
    authorize_url: &'static str,
    token_url: &'static str,
    scope: &'static str,
    redirect_host: &'static str,
    imap_host: &'static str,
    smtp_host: &'static str,
}

fn provider(kind: OAuthProvider) -> Option<Provider> {
    let config = match kind {
        OAuthProvider::Google => Provider {
            id: option_env!("AGENTMAIL_GOOGLE_CLIENT_ID")?,
            secret: Some(option_env!("AGENTMAIL_GOOGLE_CLIENT_SECRET")?),
            authorize_url: "https://accounts.google.com/o/oauth2/v2/auth",
            token_url: "https://oauth2.googleapis.com/token",
            scope: "https://mail.google.com/",
            redirect_host: "127.0.0.1",
            imap_host: "imap.gmail.com",
            smtp_host: "smtp.gmail.com",
        },
        OAuthProvider::Microsoft => Provider {
            id: option_env!("AGENTMAIL_MICROSOFT_CLIENT_ID")?,
            secret: None,
            authorize_url: "https://login.microsoftonline.com/common/oauth2/v2.0/authorize",
            token_url: "https://login.microsoftonline.com/common/oauth2/v2.0/token",
            scope: "offline_access https://outlook.office.com/IMAP.AccessAsUser.All https://outlook.office.com/SMTP.Send",
            redirect_host: "localhost",
            imap_host: "outlook.office365.com",
            smtp_host: "smtp.office365.com",
        },
    };
    (!config.id.trim().is_empty() && config.secret.is_none_or(|s| !s.trim().is_empty())).then_some(config)
}

pub fn configured() -> Vec<OAuthProvider> {
    [OAuthProvider::Google, OAuthProvider::Microsoft].into_iter()
        .filter(|&kind| provider(kind).is_some()).collect()
}

pub fn hosts(kind: OAuthProvider) -> Result<(&'static str, &'static str), String> {
    let config = provider(kind).ok_or("当前构建没有配置这个 OAuth 服务商")?;
    Ok((config.imap_host, config.smtp_host))
}

fn keychain(kind: OAuthProvider, email: &str) -> Result<keyring::Entry, String> {
    let key = format!("{}:{}", match kind { OAuthProvider::Google => "google", OAuthProvider::Microsoft => "microsoft" }, email);
    keyring::Entry::new(KEYCHAIN_SERVICE, &key).map_err(|_| "无法打开 OAuth 凭据存储".into())
}

pub fn has_saved(kind: OAuthProvider, email: &str) -> bool {
    keychain(kind, email).and_then(|entry| entry.get_password().map_err(|_| String::new())).is_ok()
}

pub fn clear(email: &str) {
    for kind in [OAuthProvider::Google, OAuthProvider::Microsoft] {
        if let Ok(entry) = keychain(kind, email) { let _ = entry.delete_credential(); }
    }
}

#[derive(Deserialize)]
struct WireToken {
    access_token: String,
    expires_in: u64,
    refresh_token: Option<String>,
}

struct Token {
    access: String,
    expiry: Instant,
    refresh: Option<String>,
    remember: bool,
}

#[derive(Clone)]
pub struct Authorization {
    pub provider: OAuthProvider,
    email: String,
    token: Arc<Mutex<Token>>,
}

impl Authorization {
    pub fn restore(kind: OAuthProvider, email: &str) -> Result<Self, String> {
        let _ = hosts(kind)?;
        let refresh = keychain(kind, email)?.get_password().map_err(|_| "没有已保存的邮箱授权，请重新授权")?;
        Ok(Self {
            provider: kind, email: email.into(),
            token: Arc::new(Mutex::new(Token { access:String::new(), expiry:Instant::now(), refresh:Some(refresh), remember:true })),
        })
    }

    pub fn remember(&self) -> Result<(), String> {
        let mut token = self.token.lock().map_err(|_| "无法读取邮箱授权")?;
        let refresh = token.refresh.as_deref().ok_or("服务商未提供可保存的授权，请重新授权")?;
        keychain(self.provider, &self.email)?.set_password(refresh).map_err(|_| "无法保存邮箱授权")?;
        token.remember = true;
        Ok(())
    }

    pub fn forget(&self) {
        let mut token = self.token.lock().unwrap_or_else(|e| e.into_inner());
        token.remember = false;
    }

    pub fn access(&self) -> Result<String, String> {
        let mut token = self.token.lock().map_err(|_| "无法读取邮箱授权")?;
        if token.expiry > Instant::now() && !token.access.is_empty() {
            return Ok(token.access.clone());
        }
        let refresh = token.refresh.as_deref().ok_or("邮箱授权已过期，请重新授权")?;
        let config = provider(self.provider).ok_or("当前构建没有配置这个 OAuth 服务商")?;
        let request = [("grant_type", "refresh_token"), ("refresh_token", refresh)];
        let fresh = exchange(config, &request)?;
        if let Some(refresh) = fresh.refresh_token {
            if token.remember && keychain(self.provider, &self.email)
                .and_then(|entry| entry.set_password(&refresh).map_err(|_| String::new())).is_err()
            {
                agentmail_lib::log::log("oauth", "stage=refresh_credential_store result=err");
            }
            token.refresh = Some(refresh);
        }
        token.expiry = expiry(fresh.expires_in);
        token.access = fresh.access_token;
        Ok(token.access.clone())
    }
}

fn expiry(seconds: u64) -> Instant {
    Instant::now() + Duration::from_secs(seconds.saturating_sub(30).min(86_400))
}

fn exchange(config: Provider, args: &[(&str, &str)]) -> Result<WireToken, String> {
    let mut fields = vec![("client_id", config.id)];
    if let Some(secret) = config.secret { fields.push(("client_secret", secret)); }
    fields.extend_from_slice(args);
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(20))).max_redirects(0).build().into();
    let mut response = agent.post(config.token_url).send_form(fields)
        .map_err(|_| "邮箱授权请求失败，请检查网络或重新授权")?;
    let result: WireToken = response.body_mut().with_config().limit(65_536).read_json()
        .map_err(|_| "邮箱授权响应无效")?;
    if result.access_token.is_empty() { return Err("邮箱服务没有返回访问令牌".into()); }
    Ok(result)
}

fn auth_url(config: Provider, kind: OAuthProvider, email: &str, redirect: &str, verifier: &str, state: &str) -> Url {
    let mut url = Url::parse(config.authorize_url).expect("fixed OAuth endpoint");
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let mut query = url.query_pairs_mut();
    query.extend_pairs([
        ("client_id", config.id), ("response_type", "code"), ("redirect_uri", redirect),
        ("scope", config.scope), ("state", state), ("code_challenge", &challenge),
        ("code_challenge_method", "S256"), ("login_hint", email),
    ]);
    if kind == OAuthProvider::Google { query.extend_pairs([("access_type","offline"), ("prompt","consent")]); }
    drop(query);
    url
}

fn callback(request: &str, state: &str) -> Option<Result<String, String>> {
    let target = request.strip_prefix("GET ")?.split_whitespace().next()?;
    if !target.starts_with(PATH) { return None; }
    let url = Url::parse(&format!("http://localhost{}", target)).ok()?;
    if url.path() != PATH { return None; }
    let mut code = None;
    let mut matched = 0;
    let mut rejected = false;
    for (key, value) in url.query_pairs() {
        match key.as_ref() {
            "state" if value == state => matched += 1,
            "state" => return None,
            "code" if code.is_none() && !value.is_empty() => code = Some(value.into_owned()),
            "code" => return None,
            "error" => rejected = true,
            _ => {}
        }
    }
    (matched == 1).then(|| {
        if rejected { Err("邮箱授权已取消或被拒绝".into()) }
        else { code.ok_or_else(|| "邮箱服务没有返回授权代码".into()) }
    })
}

fn wait_for_code(listener: TcpListener, state: &str) -> Result<String, String> {
    listener.set_nonblocking(true).map_err(|_| "无法监听授权回调")?;
    let deadline = Instant::now() + Duration::from_secs(180);
    while Instant::now() < deadline {
        let (mut stream, _) = match listener.accept() {
            Ok(pair) => pair,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
            Err(_) => return Err("无法接收邮箱授权回调".into()),
        };
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
        let mut line = String::new();
        let mut input = BufReader::new(&stream).take(8192);
        if input.read_line(&mut line).is_err() { continue; }
        let result = callback(&line, state);
        let (status, message) = match result.as_ref() {
            Some(Ok(_)) => ("200 OK", "Authorization received. Return to AgentMail."),
            Some(Err(_)) => ("400 Bad Request", "Authorization canceled or denied. Return to AgentMail."),
            None => ("404 Not Found", "No active authorization matches this request."),
        };
        let _ = write!(stream, "HTTP/1.1 {}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{}", status, message.len(), message);
        if let Some(result) = result { return result; }
    }
    Err("等待邮箱授权已超时".into())
}

pub fn authorize(kind: OAuthProvider, email: &str) -> Result<Authorization, String> {
    let config = provider(kind).ok_or("当前构建没有配置这个 OAuth 服务商")?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(|_| "无法创建浏览器授权回调")?;
    let port = listener.local_addr().map_err(|_| "无法取得授权回调地址")?.port();
    let redirect = format!("http://{}:{}{}", config.redirect_host, port, PATH);
    let verifier = format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple());
    let state = format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple());
    let url = auth_url(config, kind, email, &redirect, &verifier, &state);
    #[cfg(target_os = "macos")]
    let mut command = std::process::Command::new("/usr/bin/open");
    #[cfg(target_os = "windows")]
    let mut command = {
        let mut process = std::process::Command::new("rundll32.exe");
        process.arg("url.dll,FileProtocolHandler");
        process
    };
    let mut browser = command.arg(url.as_str()).spawn().map_err(|_| "无法打开系统浏览器")?;
    // Reap the short-lived OS URL launcher independently of the callback.
    std::thread::spawn(move || { let _ = browser.wait(); });
    let code = wait_for_code(listener, &state)?;
    let token = exchange(config, &[
        ("grant_type","authorization_code"),("code",&code),
        ("redirect_uri",&redirect),("code_verifier",&verifier),
    ])?;
    Ok(Authorization {
        provider:kind, email:email.into(),
        token:Arc::new(Mutex::new(Token {
            access:token.access_token, expiry:expiry(token.expires_in), refresh:token.refresh_token, remember:false,
        })),
    })
}

pub struct Xoauth2(pub String);

impl imap::Authenticator for Xoauth2 {
    type Response = String;
    fn process(&self, challenge: &[u8]) -> String {
        // A post-credential challenge contains an error. End it without retransmitting a token.
        if challenge.is_empty() { self.0.clone() } else { String::new() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oauth_callback_checks_route_state_and_duplicate_codes() {
        assert!(callback("GET /agentmail-oauth?code=x&state=wrong HTTP/1.1\r\n", "state").is_none());
        assert!(callback("GET /agentmail-oauth?code=x&code=y&state=state HTTP/1.1\r\n", "state").is_none());
        assert!(callback("GET /agentmail-oauth?error=access_denied&state=state HTTP/1.1\r\n", "state").unwrap().is_err());
        assert_eq!(callback("GET /agentmail-oauth?code=a%2Bb&state=state HTTP/1.1\r\n", "state").unwrap().unwrap(), "a+b");
    }
}
