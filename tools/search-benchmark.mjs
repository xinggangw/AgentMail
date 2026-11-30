import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdir, mkdtemp, open, rm, stat, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { performance } from "node:perf_hooks";

const executable = process.argv[2] ? resolve(process.argv[2]) : "agentmail";
const requested = process.argv.slice(3).map(Number);
const sizes = requested.length ? requested : [10_000, 100_000];
for (const size of sizes) {
  if (!Number.isSafeInteger(size) || size < 10 || size > 1_000_000) throw new Error("Mailbox size must be 10–1,000,000");
}
const base = await mkdtemp(join(tmpdir(), "agentmail-search-bench-"));
const samples = [];
try {
  for (const size of sizes) {
    const root = join(base, String(size));
    const inbox = join(root, "inbox");
    await mkdir(inbox, { recursive: true });
    const entries = [];
    const recipient = "team@example.invalid";
    for (let first = 1; first <= size; first += 256) {
      const batch = [];
      for (let uid = first; uid <= Math.min(first + 255, size); uid++) {
        const file = uid + ".txt";
        const hit = uid === size || uid === size - 1;
        const body = hit ? "请提交评审材料，编号 BLUEORBIT2026。" : `邮件内容 ${uid}。周报按计划更新，系统健康状态正常。`;
        const subject = `示例邮件 ${uid}`;
        entries.push({ uid, file, subject, from_name: "Fixture", from_email: "fixture@example.invalid",
          date_unix: 1_700_000_000 + uid, seen: false, flagged: false, has_attachments: uid === size });
        batch.push(writeFile(join(inbox, file), `To: ${recipient}\nSubject: ${subject}\n\n${body}\n`));
      }
      await Promise.all(batch);
    }
    await writeFile(join(inbox, "index.json"), JSON.stringify(entries));
    function search(query, extra = []) {
      const t0 = performance.now();
      const out = execFileSync(executable, ["search", query, "--store", root, "--json", ...extra], { encoding: "utf8" });
      return { ms: Math.round(performance.now() - t0), uids: out.trim().split(/\r?\n/).filter(Boolean)
        .map(line => JSON.parse(line).uid) };
    }
    const cold = search("BLUEORBIT2026");
    const results = [cold, ...Array.from({length: 5}, () => search("blueorbit2026"))];
    const short = search("评审");
    const attachments = search("评审", ["--has-attachment"]);
    for (const result of [...results, short]) assert.deepEqual(result.uids, [size, size - 1]);
    assert.deepEqual(attachments.uids, [size]);
    const dbFile = join(root, ".search-index", "v1.sqlite3");
    const { size: cacheBytes } = await stat(dbFile);
    const db = await open(dbFile, "r");
    try {
      const header = Buffer.alloc(15);
      await db.read(header, 0, header.length, 0);
      assert.equal(header.toString(), "SQLite format 3");
    } finally { await db.close(); }
    const warmMs = results.slice(1).map(result => result.ms).sort((left, right) => left - right);
    samples.push({ messages: size, coldMs: cold.ms, warmMs, warmMedianMs: warmMs[2],
      chineseTwoCharsMs: short.ms, attachmentFilterMs: attachments.ms, cacheBytes });
    await rm(root, { recursive: true, force: true });
  }
} finally {
  await rm(base, { recursive: true, force: true });
}
console.log(JSON.stringify(samples, null, 2));
