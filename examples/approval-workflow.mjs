import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

const executable = process.argv[2] ? resolve(process.argv[2]) : "agentmail";
const root = mkdtempSync(join(tmpdir(), "agentmail-approval-example-"));
const inbox = join(root, "inbox");
mkdirSync(inbox);

const file = "41.txt";
const sender = "lin@example.invalid";
const subject = "春季项目 · 周会纪要";
const messageId = "<project-kickoff@example.invalid>";
const attachment = join(root, "评审议程.txt");
writeFileSync(join(inbox, "index.json"), JSON.stringify([{
  uid: 41, file, subject, from_name: "林小雨", from_email: sender, date_unix: 1772526600,
  seen: false, flagged: false, has_attachments: false, message_id: messageId,
}]));
writeFileSync(join(inbox, file), `From: ${sender}\nTo: owner@example.invalid\nSubject: ${subject}\nMessage-ID: ${messageId}\n\n请在周四 17:00 前提交评审材料。\n`);
writeFileSync(attachment, "1. 项目进展\n2. 演示\n3. 问答\n");

function run(...args) {
  return execFileSync(executable, [...args, "--store", root], { encoding: "utf8" }).trim();
}
const source = JSON.parse(run("search", "评审材料", "--limit", "1", "--json"));
assert.equal(source.uid, 41);
const original = run("read", String(source.uid), "--folder", source.folder);
assert.ok(original.includes("周四 17:00"));
const [id] = run("draft", "--reply-to", String(source.uid), "--folder", source.folder,
  "--to", source.from_email, "--subject", "Re: " + source.subject,
  "--body", "我会在周四 17:00 前提交材料。请确认附件中的演示顺序。", "--attach", attachment).split(/\r?\n/);
const draft = JSON.parse(readFileSync(join(root, "drop", id + ".json"), "utf8"));
assert.equal(draft.source_message.message_id, messageId);
assert.equal(draft.to, sender);
assert.equal(draft.attachments[0].name, "评审议程.txt");
assert.equal(readFileSync(join(root, "drop", id + ".att", draft.attachments[0].file), "utf8"),
  readFileSync(attachment, "utf8"));
console.log(JSON.stringify({ store: root, sourceUid: source.uid, sourceSubject: source.subject,
  to: draft.to, attachment: draft.attachments[0].name, pendingDraft: id }, null, 2));
