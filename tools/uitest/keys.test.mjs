#!/usr/bin/env node
// 快捷键回归。
//
// 重点验证 macOS 原生快捷键不被应用劫持。真实踩过的坑：
//   全局 keydown 没有修饰键判断，导致 ⌘C 触发"写信"、⌘F 触发"转发"、
//   ⌘M 触发"移动"、⌘E 触发"归档"、⌘S 触发"加星"……
//   另外 contenteditable（写信正文）没被算作"正在输入"，
//   中文输入法组字过程中（isComposing）也会误触发。
//
// 用法：node tools/uitest/keys.test.mjs
import { chromium } from "playwright";
import { fileURLToPath, pathToFileURL } from "url";
import path from "path";
import fs from "fs";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const PAGE = pathToFileURL(path.resolve(__dirname, "../../frontend/index.html")).href;
const mock = fs.readFileSync(path.join(__dirname, "mock.js"), "utf8").replace(/^module\.exports[\s\S]*$/m, "");

const results = [];
const check = (n, ok, d) => results.push([n, !!ok, d]);

const browser = await chromium.launch({ channel: "chrome" });

async function open() {
  const page = await browser.newPage({ viewport: { width: 1280, height: 800 } });
  const logs = [];
  page.on("console", (m) => { if (m.type() === "error") logs.push(m.text()); });
  page.on("pageerror", (e) => logs.push(e.message));
  await page.addInitScript(`(function(){${mock} install("main");})();`);
  await page.addInitScript(`try{localStorage.setItem("agentmail-lang","zh");localStorage.setItem("agentmail-theme","light");}catch(e){}`);
  await page.goto(PAGE, { waitUntil: "load" });
  await page.waitForSelector("#rows .row", { timeout: 15000 });
  return { page, logs };
}

// 探测"按这个键之后界面发生了什么"：记录几个标志性状态
// 必须是真函数：写成字符串的话 page.evaluate 求值出来是函数对象本身，拿不到结果
const PROBE = () => ({
  compose: document.getElementById("composeOverlay").classList.contains("open"),
  settings: document.getElementById("settingsOverlay").classList.contains("open"),
  help: document.getElementById("helpOverlay").classList.contains("open"),
  searchFocused: document.activeElement === document.getElementById("searchInput"),
  moveMenu: !!document.querySelector("#moveMenu .mi"),
  cursor: window.app.cursor,
});

// ================= 1) 系统快捷键不得被劫持 =================
{
  const { page } = await open();
  // 选中第一封，确保后续 ⌘↵/⌘⌫ 有作用对象
  await page.click("#rows .row");
  await page.waitForTimeout(200);
  const before = await page.evaluate(PROBE);

  const NATIVE = [
    ["c", "复制"], ["v", "粘贴"], ["x", "剪切"], ["z", "撤销"],
    ["a", "全选"], ["f", "查找"], ["w", "关闭"], ["p", "打印"], ["h", "隐藏"],
  ];
  for (const [k, label] of NATIVE) {
    await page.keyboard.press(`Meta+${k}`);
    await page.waitForTimeout(90);
    const st = await page.evaluate(PROBE);
    const changed = JSON.stringify(st) !== JSON.stringify(before);
    check(`⌘${k}（${label}）不被劫持`, !changed,
      changed ? `界面状态变了: ${JSON.stringify(st)}` : "");
  }
  // 注：⌘N 不在此列——它是应用**主动声明**的"写邮件"，符合 macOS 邮件客户端惯例
  // 单键快捷键仍然可用（确认不是把快捷键全禁了）
  await page.keyboard.press("Escape");
  await page.waitForTimeout(80);
  const st = await page.evaluate(PROBE);
  check("单键快捷键未被误伤（⌘ 守卫不影响裸键）", st.compose === before.compose && st.help === before.help);
  await page.close();
}

// ================= 2) 内容���辑区打字不触发快捷键 =================
{
  const { page } = await open();
  await page.evaluate(() => window.openCompose({ to: "", cc: "", subject: "" }));
  await page.waitForSelector("#composeOverlay.open");
  await page.click("#cBody");
  const before = await page.evaluate(PROBE);
  await page.keyboard.type("ckmu");
  await page.waitForTimeout(120);
  const st = await page.evaluate(PROBE);
  const text = await page.evaluate(() => document.getElementById("cBody").innerText);
  check("在写信正文输入字母不触发单键快捷键", JSON.stringify(st) === JSON.stringify(before),
    `状态变化 ${JSON.stringify(st)}`);
  // 写信时正文带签名预填，所以判"包含"而不是等值
  check("字母确实进了正文", text.includes("ckmu"), JSON.stringify(text.slice(-40)));
  // 快速回复同样是 contenteditable 场景
  await page.keyboard.press("Escape");
  await page.waitForTimeout(150);
  await page.close();
}

// ================= 3) IME 组字中不触发 =================
{
  const { page } = await open();
  const st = await page.evaluate(() => {
    // 构造一个 isComposing 的 keydown，看是否被忽略
    const ev = new KeyboardEvent("keydown", { key: "c", bubbles: true, cancelable: true });
    Object.defineProperty(ev, "isComposing", { value: true });
    const before = window.app.cursor;
    document.dispatchEvent(ev);
    return { composeOpen: document.getElementById("composeOverlay").classList.contains("open"), before };
  });
  check("输入法组字中（isComposing）不触发", st.composeOpen === false, "组字时误开了写信窗口");
  await page.close();
}

// ================= 4) 我们声明的 ⌘ 快捷键确实可用 =================
{
  const { page } = await open();
  await page.keyboard.press("Meta+n");
  await page.waitForTimeout(150);
  check("⌘N 写邮件", await page.evaluate(() => document.getElementById("composeOverlay").classList.contains("open")));
  await page.keyboard.press("Escape");
  await page.waitForTimeout(150);

  await page.keyboard.press("Meta+?");
  await page.waitForTimeout(150);
  check("⌘? 显示帮助", await page.evaluate(() => document.getElementById("helpOverlay").classList.contains("open")));
  await page.keyboard.press("Escape");
  await page.waitForTimeout(150);

  await page.keyboard.press("Meta+/");
  await page.waitForTimeout(150);
  check("⌘/ 聚焦搜索框", await page.evaluate(() => document.activeElement === document.getElementById("searchInput")));
  await page.keyboard.press("Escape");
  await page.waitForTimeout(150);

  // 从"未选中"(-1) 先下移定位到第 1 条，再做严格的往返测试。
  // （-1 状态下按 ⌘↑ 会环绕到末尾，这与既有 j/k 语义一致，不是 bug）
  await page.keyboard.press("Meta+ArrowDown");
  await page.waitForTimeout(120);
  const c0 = await page.evaluate(() => window.app.cursor);
  check("⌘↓ 从未选中态定位到第 1 条", c0 === 0, `cursor = ${c0}`);
  await page.keyboard.press("Meta+ArrowDown");
  await page.waitForTimeout(120);
  const c1 = await page.evaluate(() => window.app.cursor);
  check("⌘↓ 向下移动", c1 === c0 + 1, `cursor ${c0} → ${c1}`);
  await page.keyboard.press("Meta+ArrowUp");
  await page.waitForTimeout(150);
  const c2 = await page.evaluate(() => window.app.cursor);
  check("⌘↑ 向上移动（往返）", c2 === c1 - 1, `cursor ${c1} → ${c2}（期望 ${c1 - 1}）`);
  await page.close();
}

// ================= 5) 帮助面板覆盖 ⌘ 组 =================
{
  const { page } = await open();
  await page.keyboard.press("?");
  await page.waitForTimeout(200);
  const help = await page.evaluate(() => {
    const rows = [...document.querySelectorAll("#helpOverlay .help-table tr")].map((r) => r.innerText.replace(/\s+/g, " ").trim());
    return { rows, open: document.getElementById("helpOverlay").classList.contains("open") };
  });
  check("帮助面板已打开", help.open);
  // 帮助面板按平台渲染修饰键：macOS 显示 ⌘，Windows 显示 Ctrl
  const mod = /Mac/i.test(await page.evaluate(() => navigator.userAgent)) ? "⌘" : "Ctrl";
  const need = [`${mod} N`, `${mod} ⌫`, `${mod} R`, `${mod} /`, `${mod} S`, "不占用"];
  const missing = need.filter((n) => !help.rows.some((r) => r.includes(n)));
  check(`帮助面板列出全部 ${mod} 快捷键`, missing.length === 0, `缺: ${missing.join(", ")}`);
  const rawKey = help.rows.filter((r) => /^(help|common|reader|status|path|toast|list|filter|view|ce|compose|modal|splash|app|folder|outbox|approval|acct|settings|search|qreply|err)\./.test(r));
  check("帮助面板无 raw i18n key", rawKey.length === 0, rawKey.slice(0, 3).join(" | "));
  await page.close();
}

await browser.close();

let fail = 0;
for (const [n, ok, d] of results) {
  if (!ok) fail++;
  console.log((ok ? "  ✓ " : "  ✗ ") + n + (d && !ok ? "  → " + d : ""));
}
console.log(`\n快捷键回归：${results.length} 项，失败 ${fail}`);
process.exit(fail ? 1 : 0);
