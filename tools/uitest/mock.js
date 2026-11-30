// AgentMail 前端无头走查用的 Tauri IPC mock。所有邮箱和邮件均为虚构样例。
//
// 前端所有后端交互都走 `window.__TAURI__.core.invoke(cmd, args)`，所以只要把
// 这一个函数换成返回固定数据的桩，index.html 就能在纯浏览器里跑起来——不需要
// Rust 侧、IMAP 服务器、钥匙串，也不需要 macOS 邮件 App。
//
// 载荷形状严格对齐 Rust 侧的结构体（见 src-tauri/src/main.rs 的
// FolderInfo/MessageMeta/MessageFull/AccountInfo、sync.rs 的 ThreadMeta/SyncOutcome、
// search.rs 的 SearchHit、store.rs 的 OutboxEntry/IndexEntry、approval.rs 的
// DropRequest/ApprovalItem），改了 Rust 结构这里要跟着改，否则截图验证的是
// 一份假数据。

const NOW = Math.floor(Date.now() / 1000);
const DAY = 86400;

const FOLDERS = [
  { name: "INBOX", display_name: "收件箱", kind: "inbox", unread: 3, total: 128 },
  { name: "&XfJT0ZAB-", display_name: "已发送邮件", kind: "sent", unread: 0, total: 96 },
  { name: "&XfJTY0ZAB-", display_name: "草稿箱", kind: "drafts", unread: 0, total: 2 },
  { name: "&XfJTVkZAB-", display_name: "垃圾邮件", kind: "spam", unread: 1, total: 14 },
  { name: "&XfJThM9v5A-", display_name: "已删除邮件", kind: "trash", unread: 0, total: 7 },
  { name: "&XfJTDhYOf5A-", display_name: "会议纪要", kind: "other", unread: 0, total: 23 },
];

const ACCOUNT = {
  email: "demo@example.invalid",
  display_name: "林小雨",
  store_path: "/example/agentmail-data",
  password_saved: true,
};

const ACCOUNTS = [
  {
    email: "demo@example.invalid", display_name: "林小雨",
    imap_host: "mail.example.invalid", imap_port: 993,
    smtp_host: "mail.example.invalid", smtp_port: 465,
    signature: "林小雨\n示例团队",
    has_password: true, is_active: true,
  },
  {
    email: "personal@example.invalid", display_name: "林小雨",
    imap_host: "imap.qq.com", imap_port: 993,
    smtp_host: "smtp.qq.com", smtp_port: 465,
    signature: "", has_password: true, is_active: false,
  },
];

function indexEntry(uid, from_name, from_email, subject, date_unix, seen, extra) {
  return Object.assign({
    uid, file: `m${uid}.txt`, from_name, from_email, subject, date_unix,
    seen, flagged: false, has_attachments: false, attachments: [],
    message_id: `<m${uid}@example.invalid>`, in_reply_to: null, seen_pending: false,
    snippet: "",
  }, extra || {});
}

const MESSAGES = [
  indexEntry(128, "教务处", "jw@example.invalid", "项目资料提交提醒", NOW - 3600, false, { has_attachments: true, snippet: "教务处 老师您好：附件是 项目资料提交说明，申报截止时间为 5 月 20 日，请及时提交。" }),
  indexEntry(127, "张涛", "taozhang@example.invalid", "Re: 缺陷检测课程方案讨论", NOW - 7200, false, { snippet: "各位好，关于下周缺陷检测课程的方案，先按附件里的提纲推进，有疑问随时讨论。" }),
  indexEntry(126, "CVPR 组", "vision@example.invalid", "示例项目 审稿意见已上传，请查收", NOW - 18000, false, {
    has_attachments: true,
    attachments: [{ part: "2", filename: "reviews.pdf", mime: "application/pdf", size: 284_912 }],
    snippet: "各位审稿人，示例项目的审稿意见已上传系统，请在本轮截止日期前查收并反馈。",
  }),
  indexEntry(125, "研究生院", "yjs@example.invalid", "博士论文预答辩时间安排", NOW - 2 * DAY, true),
  indexEntry(124, "李伟", "liwei@example.invalid", "Re: 横向合作经费预算", NOW - 3 * DAY, true, { flagged: true }),
  indexEntry(123, "GitHub", "notifications@example.invalid", "[demo-project] 新 star ×12", NOW - 4 * DAY, true),
  indexEntry(122, "学院办公室", "office@example.invalid", "关于做好期末教学检查的通知", NOW - 5 * DAY, true),
  indexEntry(121, "IEEE", "events@example.invalid", "Workshop registration is now open", NOW - 6 * DAY, true),
];

const THREADS = [
  { thread_key: "t1", count: 3, uid: 128, from_name: "张涛", from_email: "taozhang@example.invalid",
    subject: "缺陷检测课程方案讨论", date_unix: NOW - 7200,
    participants: ["taozhang@example.invalid", "demo@example.invalid", "lihua@example.invalid"],
    has_unread: true, seen: false, flagged: false, uids: [127, 126, 125],
    snippet: "各位好，关于下周缺陷检测课程的方案，先按附件里的提纲推进，有疑问随时讨论。" },
  { thread_key: "t3", count: 2, uid: 118, from_name: "教务处", from_email: "jw@example.invalid",
    subject: "Re: 基金申报材料清单", date_unix: NOW - 2 * DAY,
    participants: ["jw@example.invalid", "demo@example.invalid"],
    has_unread: false, seen: true, flagged: false, uids: [119, 118] },
  { thread_key: "t2", count: 1, uid: 124, from_name: "李伟", from_email: "liwei@example.invalid",
    subject: "横向合作经费预算", date_unix: NOW - 3 * DAY,
    participants: ["liwei@example.invalid", "demo@example.invalid"],
    has_unread: false, seen: true, flagged: true, uids: [124] },
];

const FULL = (m) => ({
  uid: m.uid, from_name: m.from_name, from_email: m.from_email,
  to: "林小雨 <demo@example.invalid>", cc: "教务处 <jw@example.invalid>",
  subject: m.subject, date_unix: m.date_unix, seen: true, flagged: m.flagged,
  message_id: m.message_id, references: ["<m1@example.invalid>"],
  body_html: `<table style="width:100%;border-collapse:collapse"><tr>
      <td style="padding:12px 16px;font-size:14px;color:#222">
        <p>${m.from_name} 老师您好：</p>
        <p>附件是 <b>项目资料提交说明</b>，申报截止时间为
           <span style="color:#b00">5 月 20 日</span>，请及时提交。</p>
        <p style="text-align:right;color:#666">—— ${m.from_name}<br>示例团队</p>
      </td></tr></table>
    <p><a href="https://example.invalid">查看详情</a></p>
    <img src="https://tracker.example.com/pixel.gif" width="1" height="1">`,
  body_text: `${m.from_name} 老师您好：\n\n附件是 项目资料提交说明，申报截止时间为 5 月 20 日。\n\n—— ${m.from_name}\n示例团队`,
  attachments: m.attachments,
});

const APPROVALS = [
  {
    id: "3f2504e0-4f89-41d3-9a0c-0305e82c3301",
    to: "jw@example.invalid", cc: "",
    subject: "关于 2026 年度基金申报的补充说明",
    body_text: "老师您好，附件是补充说明材料，请查收。",
    body_html: "<p>老师您好，附件是<b>补充说明材料</b>，请查收。</p>",
    attachments: [{ name: "补充说明.pdf", file: "0_1.pdf", size: 91_233 }],
    created: NOW - 1800, source: "cli",
    sha256: "9f2c1ab7e4d60835a1f9c2b8d7e6a5f4031223344556677889900aabbccddeeff",
  },
  {
    id: "3f2504e0-4f89-41d3-9a0c-0305e82c3302",
    to: "vision@example.invalid, liwei@example.invalid", cc: "",
    subject: "示例项目 AAAI 审稿意见汇总",
    body_text: "审稿意见已汇总完毕，见附件。",
    body_html: "",
    attachments: [{ name: "reviews.pdf", file: "0_1.pdf", size: 284_912 }],
    created: NOW - 7200, source: "agent-drop",
    sha256: "1122334455667788990011223344556677889900aabbccddeeff001122334455",
  },
];

const OUTBOX = [
  { id: "b1", to: "jw@example.invalid", cc: "", subject: "基金申报时间确认",
    body_text: "老师您好，确认一下申报时间。", body_html: "",
    created: NOW - 600, attempts: 0, last_error: "",
    message_id: "<o1@agentmail.local>", smtp_done: false,
    attachments: [], in_reply_to: "", references: [] },
  { id: "b2", to: "yjs@example.invalid", cc: "", subject: "预答辩材料",
    body_text: "附件为预答辩 PPT。", body_html: "",
    created: NOW - 9000, attempts: 2, last_error: "SMTP 连接超时",
    message_id: "<o2@agentmail.local>", smtp_done: false,
    attachments: [{ part: "1", filename: "defense.pptx", mime: "application/vnd.ms-powerpoint", size: 4_233_112 }],
    in_reply_to: "", references: [] },
];

const SEARCH_HITS = [
  { folder: "INBOX", folder_display: "收件箱", uid: 128, from_name: "教务处",
    from_email: "jw@example.invalid", subject: "项目资料提交提醒",
    date_unix: NOW - 3600, seen: false, snippet: "…申报截止时间为 5 月 20 日…" },
  { folder: "&XfJTDhYOf5A-", folder_display: "会议纪要", uid: 66, from_name: "张涛",
    from_email: "taozhang@example.invalid", subject: "Re: 基金申报材料清单",
    date_unix: NOW - 2 * DAY, seen: true, snippet: "…基金申报材料清单如下…" },
];

// 每条命令的处理函数。scenario='login' 时 auto_login 失败，用于截登录页。
function makeHandlers(scenario) {
  const localDrafts = new Map();
  return {
    auto_login: () => {
      if (scenario === "login") throw new Error("钥匙串里没有该账号的密码");
      return ACCOUNT;
    },
    login: () => ACCOUNT,
    // 本地前端诊断，走查时不写文件
    frontend_log: () => null,
    logout: () => null,
    list_accounts: () => ACCOUNTS,
    list_folders: () => FOLDERS,
    fetch_messages: () => MESSAGES,
    fetch_threads: () => THREADS,
    fetch_message: (a) => FULL(MESSAGES.find((m) => m.uid === a.uid) || MESSAGES[0]),
    list_approvals: () => APPROVALS,
    list_outbox: () => OUTBOX,
    search_messages: () => SEARCH_HITS,
    suggest_recipients: () => [
      { name: "教务处", email: "jw@example.invalid" },
      { name: "研究生院", email: "yjs@example.invalid" },
    ],
    sync: () => ({ new_messages: 3, outbox_sent: 1, outbox_failed: 0, synced_at: NOW, new_subjects: ["项目资料提交提醒", "Re: 缺陷检测课程方案讨论"] }),
    set_flag: () => null,
    move_message: () => null,
    mark_all_read: () => null,
    save_draft: () => 4321,
    save_local_draft: ({draft}) => { localDrafts.set(draft.id, draft); return null; },
    list_local_drafts: () => [...localDrafts.values()],
    get_local_draft: ({id}) => localDrafts.get(id),
    delete_local_draft: ({id}) => { localDrafts.delete(id); return null; },
    read_draft_attachment: () => "YWJj",
    backfill_history: () => 5,
    send_message: () => ({ queued: false, error: "" }),
    approve_draft: () => null,
    reject_draft: () => null,
    retry_outbox: () => null,
    delete_outbox: () => null,
    save_settings: () => null,
    test_servers: () => ({ imap_ok: true, imap_latency_ms: 42, smtp_ok: true, smtp_latency_ms: 58 }),
    switch_account: () => ACCOUNT,
    remove_account: () => null,
    clear_saved_password: () => null,
    open_store_dir: () => null,
    download_attachment: () => null,
    update_dock_badge: () => null,
  };
}

function install(scenario) {
  const handlers = makeHandlers(scenario || "main");
  const calls = [];
  window.__TAURI__ = {
    core: {
      invoke(cmd, args) {
        calls.push({ cmd, args: args || null });
        if (!(cmd in handlers)) {
          return Promise.reject(new Error(`mock 未实现命令：${cmd}`));
        }
        try {
          return Promise.resolve(handlers[cmd](args || {}));
        } catch (e) {
          return Promise.reject(e);
        }
      },
    },
    notification: {
      isPermissionGranted: () => Promise.resolve(true),
      requestPermission: () => Promise.resolve("granted"),
      sendNotification: () => Promise.resolve(),
    },
  };
  window.__MOCK_CALLS__ = calls;
}

module.exports = { install, MESSAGES, APPROVALS, OUTBOX, FOLDERS, SCENARIOS: ["login", "main"] };
