"use strict";
const byId = id => document.getElementById(id);
const labels = { inbox: "收件箱", approval: "待审批", approved: "已模拟批准" };
const actions = [...document.querySelectorAll("[data-folder]")];
let folder, selected, draft, approved, fromDraft;

function reset() {
  folder = "inbox";
  selected = MESSAGES[0].id;
  draft = null;
  approved = false;
  fromDraft = false;
  byId("query").value = "";
  byId("status").textContent = "";
  render();
}

function render() {
  const query = byId("query").value.trim().toLocaleLowerCase();
  let entries = folder === "inbox" ? MESSAGES : draft && (folder === "approved") === approved ? [draft] : [];
  if (query) entries = entries.filter(message =>
    [message.subject, message.sender, message.email, message.body].some(text => text.toLocaleLowerCase().includes(query)));
  const message = entries.find(item => item.id === selected) || entries[0];
  selected = message?.id ?? null;
  byId("listTitle").textContent = labels[folder];
  byId("inboxCount").textContent = MESSAGES.length;
  byId("approvalCount").textContent = draft && !approved ? "1" : "";
  byId("approvedCount").textContent = approved ? "1" : "";
  actions.forEach(button => button.setAttribute("aria-current", button.dataset.folder === folder ? "true" : "false"));
  byId("rows").replaceChildren(...entries.map(item => {
    const button = document.createElement("button");
    button.className = "message-row";
    button.type = "button";
    button.setAttribute("aria-pressed", String(item.id === selected));
    const who = document.createElement("strong");
    who.textContent = item.sender;
    const subject = document.createElement("span");
    subject.textContent = item.subject;
    button.append(who, subject);
    button.addEventListener("click", () => {
      selected = item.id;
      render();
      byId("rows").querySelector('[aria-pressed="true"]')?.focus();
    });
    return button;
  }));
  byId("message").hidden = !message;
  byId("empty").hidden = !!message;
  byId("empty").textContent = query ? "没有匹配的示例邮件。" : "这里还没有邮件。";
  if (!message) return;
  byId("subject").textContent = message.subject;
  byId("from").textContent = message.draft ? `收件人：${message.email}` : `${message.sender} <${message.email}>`;
  byId("date").textContent = message.date;
  byId("body").textContent = message.body;
  byId("review").hidden = !message.draft && !fromDraft;
  byId("review").querySelector("dl").hidden = !message.draft;
  byId("source").textContent = MESSAGES[0].subject;
  byId("attachment").textContent = "评审议程.txt";
  byId("approve").hidden = message.draft ? approved : !fromDraft;
  byId("approve").textContent = message.draft ? "模拟批准" : "返回草稿";
}

function go(next, id) {
  folder = next;
  selected = id;
  fromDraft = false;
  byId("query").value = "";
  render();
}

actions.forEach(button => button.addEventListener("click", () => go(button.dataset.folder)));
byId("query").addEventListener("input", render);
byId("reset").addEventListener("click", reset);
byId("createDraft").addEventListener("click", () => {
  if (!draft) {
    draft = { id: "draft", draft: true, sender: "示例助手", email: "lin@example.invalid", date: "刚刚",
      subject: "Re: 春季项目 · 周会纪要",
      body: "小雨你好，\n\n我会在周四 17:00 前提交材料。我们使用 302 会议室，并按附件里的顺序演示，可以吗？\n\n谢谢！" };
    byId("status").textContent = "示例草稿已加入待审批。";
  }
  go(approved ? "approved" : "approval", "draft");
});
byId("source").addEventListener("click", () => {
  go("inbox", "kickoff");
  fromDraft = true;
  render();
  byId("approve").focus();
});
byId("approve").addEventListener("click", () => {
  if (fromDraft) { go(approved ? "approved" : "approval", "draft"); return; }
  approved = true;
  go("approved", "draft");
  byId("status").textContent = "模拟批准完成。没有发送邮件。";
});
reset();
