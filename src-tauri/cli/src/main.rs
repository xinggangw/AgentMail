// agentmail — AgentMail 邮件库的命令行工具（纯文件操作，不触碰 IMAP，不需要应用在运行）。
//
// 用法：
//   agentmail accounts
//   agentmail list [--folder inbox] [--unread] [--limit N] [--json]
//   agentmail search <query> [--from X] [--folder F] [--has-attachment] [--limit N] [--json]
//   agentmail read <uid> [--folder F] [--meta] [--html] [--json]
//   agentmail draft --to a@b [--to c@d] [--cc ..] --subject "S" (--body "text" | --body-file path) [--html] [--attach path]...
//   agentmail events [--follow] [--limit N] [--json]
//   agentmail help

use agentmail_lib::{approval, events, folders, search, settings, store};
use std::path::PathBuf;
use std::process::exit;

struct Args {
    positional: Vec<String>,
    account: Option<String>,
    store: Option<String>,
    reply_to: Option<String>,
    folder: Option<String>,
    unread: bool,
    json: bool,
    meta: bool,
    follow: bool,
    has_attachment: bool,
    html: bool,
    limit: u32,
    from: String,
    to: Vec<String>,
    cc: String,
    subject: String,
    body: String,
    body_file: Option<String>,
    attach: Vec<String>,
}

fn parse_args(argv: &[String]) -> Args {
    let mut a = Args {
        positional: vec![],
        account: None,
        store: None,
        reply_to: None,
        folder: None,
        unread: false,
        json: false,
        meta: false,
        follow: false,
        has_attachment: false,
        html: false,
        limit: 30,
        from: String::new(),
        to: vec![],
        cc: String::new(),
        subject: String::new(),
        body: String::new(),
        body_file: None,
        attach: vec![],
    };
    let mut i = 0;
    while i < argv.len() {
        let arg = &argv[i];
        let take = |i: &mut usize, flag: &str| -> String {
            *i += 1;
            match argv.get(*i) {
                Some(v) => v.clone(),
                None => {
                    eprintln!("参数 {} 缺少取值", flag);
                    exit(2);
                }
            }
        };
        match arg.as_str() {
            "--store" => a.store = Some(take(&mut i, arg)),
            "--reply-to" => a.reply_to = Some(take(&mut i, arg)),
            "--account" => a.account = Some(take(&mut i, arg)),
            "--folder" => a.folder = Some(take(&mut i, arg)),
            "--unread" => a.unread = true,
            "--json" => a.json = true,
            "--meta" => a.meta = true,
            "--follow" => a.follow = true,
            "--has-attachment" => a.has_attachment = true,
            "--html" => a.html = true,
            "--limit" => {
                let v = take(&mut i, arg);
                a.limit = v.parse().unwrap_or_else(|_| {
                    eprintln!("--limit 需要一个数字，收到：{}", v);
                    exit(2);
                })
            }
            "--from" => a.from = take(&mut i, arg),
            "--to" => {
                let v = take(&mut i, arg);
                a.to.push(v)
            }
            "--cc" => a.cc = take(&mut i, arg),
            "--subject" => a.subject = take(&mut i, arg),
            "--body" => a.body = take(&mut i, arg),
            "--body-file" => a.body_file = Some(take(&mut i, arg)),
            "--attach" => {
                let v = take(&mut i, arg);
                a.attach.push(v)
            }
            // 未知长选项直接报错：早前一律塞进 positional，
            // 于是 "read 123 --jso"（拼错）会静默生效，用户以为筛了文件夹其实没有
            _ if arg.starts_with('-') && arg.len() > 1 => {
                eprintln!("未知参数：{}（agentmail help 查看用法）", arg);
                exit(2);
            }
            _ => a.positional.push(arg.clone()),
        }
        i += 1;
    }
    a
}

fn usage() {
    println!("agentmail — AgentMail 邮件库命令行工具

用法：
  agentmail accounts
  agentmail list [--folder inbox] [--unread] [--limit N] [--json]
  agentmail search <query> [--from X] [--folder F] [--has-attachment] [--limit N] [--json]
  agentmail read <uid> [--folder F] [--meta] [--html]
  agentmail draft --to a@b [--cc ..] --subject \"S\" (--body \"text\" | --body-file path) [--html] [--attach path]...
  agentmail events [--follow] [--limit N]
  agentmail rebuild-index
  agentmail draft --reply-to <原邮件UID> [--folder F] --to a@b --subject S --body TEXT
  agentmail help

通用参数：--store <目录>（直接指定本地邮件库） --account <email>（默认当前活跃账号） --json（NDJSON 输出）");
}

fn store_root(a: &Args) -> Result<PathBuf, String> {
    match (&a.store, &a.account) {
        (Some(_), Some(_)) => Err("--store 与 --account 请任选其一".into()),
        (Some(path), _) if PathBuf::from(path).is_dir() => Ok(PathBuf::from(path)),
        (Some(_), _) => Err("--store 目录不存在".into()),
        _ => settings::resolve_store_root(a.account.as_deref()),
    }
}

fn jsonl<T: serde::Serialize>(v: &T) {
    println!("{}", serde_json::to_string(v).unwrap_or_default());
}

fn cmd_accounts(a: &Args) -> Result<(), String> {
    let s = settings::read_settings().ok_or("没有已保存的账号设置")?;
    for acc in &s.accounts {
        if a.json {
            jsonl(acc);
        } else {
            println!(
                "{}{}  imap={}:{} smtp={}:{}",
                if acc.email == s.active { "* " } else { "  " },
                acc.email, acc.imap_host, acc.imap_port, acc.smtp_host, acc.smtp_port
            );
        }
    }
    Ok(())
}

fn cmd_list(a: &Args) -> Result<(), String> {
    let root = store_root(a)?;
    let slug = folders::resolve_folder_arg(&root, a.folder.as_deref().unwrap_or("inbox"));
    let idx = store::read_index(&store::folder_dir(&root, &slug));
    let iter: Vec<_> = idx
        .iter()
        .filter(|e| !a.unread || !e.seen)
        .take(a.limit as usize)
        .collect();
    for e in iter {
        if a.json {
            jsonl(e);
        } else {
            let date = store::fmt_filename_time(e.date_unix);
            println!(
                "{:>12}  {}  {:<20.20}  {}{}",
                e.uid,
                date,
                e.from_name,
                if e.seen { " " } else { "*" },
                e.subject
            );
        }
    }
    Ok(())
}

fn cmd_search(a: &Args) -> Result<(), String> {
    let root = store_root(a)?;
    let query = a.positional.first().cloned().unwrap_or_default();
    let filter = search::SearchFilter {
        query,
        from: a.from.clone(),
        has_attachment: a.has_attachment,
        folder: match &a.folder {
            Some(f) => {
                // 文件夹参数 → 原始名（搜索按 raw name 过滤）
                folders::read_folder_map(&root)
                    .into_iter()
                    .find(|r| r.slug.eq_ignore_ascii_case(f)
                        || r.name.eq_ignore_ascii_case(f)
                        || r.display_name.eq_ignore_ascii_case(f))
                    .map(|r| r.name)
                    .unwrap_or_else(|| f.clone())
            }
            None => String::new(),
        },
        ..Default::default()
    };
    let hits = search::search_store(&root, &filter, a.limit)?;
    for h in hits {
        if a.json {
            jsonl(&h);
        } else {
            println!(
                "{:>12}  [{}] {:<16.16}  {}  {}",
                h.uid, h.folder_display, h.from_name, h.subject, h.snippet
            );
        }
    }
    Ok(())
}

fn html_for_read(dir: &std::path::Path, file: &str, text: &str) -> Result<String, String> {
    let html = store::read_message_html(dir, file)
        .ok_or("本地 HTML 尚未缓存，请在客户端打开这封邮件完成排版补取，或不加 --html 读取纯文本")?;
    if !html.trim().is_empty() { return Ok(html); }
    let body = text.split_once("\n\n").map(|(_, body)| body).unwrap_or(text);
    let escaped = body.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;");
    Ok(format!("<pre>{}</pre>", escaped))
}

fn cmd_read(a: &Args) -> Result<(), String> {
    let root = store_root(a)?;
    let uid: u32 = a
        .positional
        .first()
        .and_then(|s| s.parse().ok())
        .ok_or("用法：agentmail read <uid> [--folder F]")?;
    let slug = folders::resolve_folder_arg(&root, a.folder.as_deref().unwrap_or("inbox"));
    let dir = store::folder_dir(&root, &slug);
    let idx = store::read_index(&dir);
    let entry = idx.iter().find(|e| e.uid == uid).ok_or("本地索引中没有该 UID")?;
    let text = std::fs::read_to_string(dir.join(&entry.file)).map_err(|e| format!("读取失败：{}", e))?;
    if a.meta {
        let head = text.split("\n\n").next().unwrap_or("");
        let mut map = serde_json::Map::new();
        for line in head.lines() {
            if let Some((k, v)) = line.split_once(": ") {
                map.insert(k.to_string(), serde_json::Value::String(v.to_string()));
            }
        }
        println!("{}", serde_json::to_string_pretty(&map).map_err(|e| e.to_string())?);
    } else if a.html {
        let html = html_for_read(&dir, &entry.file, &text)?;
        if a.json { jsonl(&serde_json::json!({"uid":uid,"folder":slug,"body_html":html})); }
        else { print!("{}", html); }
    } else {
        print!("{}", text);
    }
    Ok(())
}

fn cmd_draft(a: &Args) -> Result<(), String> {
    if a.to.is_empty() {
        return Err("缺少 --to".into());
    }
    let body = match &a.body_file {
        Some(p) => std::fs::read_to_string(p).map_err(|e| format!("读取正文文件失败：{}", e))?,
        None => a.body.clone(),
    };
    let (body_text, body_html) = if a.html { (String::new(), body) } else { (body, String::new()) };
    let root = store_root(a)?;
    let source_message = a.reply_to.as_ref().map(|id| {
        let uid = id.parse::<u32>().map_err(|_| "--reply-to 需要有效的原邮件 UID")?;
        let folder = folders::resolve_folder_arg(&root, a.folder.as_deref().unwrap_or("inbox"));
        approval::SourceMessage::capture(&root, folder, uid)
    }).transpose()?;
    let req = approval::write_drop_with_source(
        &root,
        &a.to.join(", "),
        &a.cc,
        &a.subject,
        &body_text,
        &body_html,
        &a.attach,
        "cli",
        source_message,
    )?;
    println!("{}", req.id);
    println!("草稿已进入审批队列，请在 AgentMail 中确认后发送");
    Ok(())
}

fn cmd_events(a: &Args) -> Result<(), String> {
    let root = store_root(a)?;
    let path = events::events_path(&root);
    let data = std::fs::read_to_string(&path).unwrap_or_default();
    let lines: Vec<&str> = data.lines().collect();
    let start = lines.len().saturating_sub(a.limit as usize);
    for l in &lines[start..] {
        println!("{}", l);
    }
    if a.follow {
        let mut offset: u64 = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        loop {
            std::thread::sleep(std::time::Duration::from_secs(2));
            let len = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            if len > offset {
                if let Ok(data) = std::fs::read_to_string(&path) {
                    let tail = &data[(offset as usize).min(data.len())..];
                    for l in tail.lines() {
                        println!("{}", l);
                    }
                }
                offset = len;
            } else if len < offset {
                offset = len; // 旋转后从头读
            }
        }
    }
    Ok(())
}

fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    match argv.as_slice() {
        [flag] if flag == "--version" || flag == "-V" => {
            println!("agentmail {}", env!("CARGO_PKG_VERSION"));
            return;
        }
        [flag] if flag == "--help" || flag == "-h" => {
            usage();
            return;
        }
        _ => {}
    }
    let mut a = parse_args(&argv);
    let cmd = if a.positional.is_empty() { "help".to_string() } else { a.positional.remove(0) };
    let result = match cmd.as_str() {
        "accounts" => cmd_accounts(&a),
        "list" => cmd_list(&a),
        "search" => cmd_search(&a),
        "rebuild-index" => store_root(&a).and_then(|root| search::clear_search_index(&root)),
        "read" => cmd_read(&a),
        "draft" => cmd_draft(&a),
        "events" => cmd_events(&a),
        "help" => {
            usage();
            Ok(())
        }
        other => Err(format!("未知子命令：{}（用 agentmail help 查看用法）", other)),
    };
    if let Err(e) = result {
        eprintln!("错误：{}", e);
        exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn html_read_uses_local_cache_and_plain_only_fallback() {
        let dir = std::env::temp_dir().join(format!("agentmail-cli-html-{}", std::process::id()));
        store::ensure_dir_0700(&dir).unwrap();
        assert!(html_for_read(&dir,"m.txt","To: fictional@example.test\n\nPlain").is_err());
        store::write_message_html(&dir,"m.txt","<table><tr><td>Original layout</td></tr></table>").unwrap();
        assert_eq!(html_for_read(&dir,"m.txt","Plain").unwrap(),"<table><tr><td>Original layout</td></tr></table>");
        store::write_message_html(&dir,"m.txt","").unwrap();
        assert_eq!(html_for_read(&dir,"m.txt","To: fictional@example.test\n\n<sample> & text").unwrap(),"<pre>&lt;sample&gt; &amp; text</pre>");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
