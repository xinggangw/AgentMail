#!/usr/bin/env node
// 窗口组件回归：自绘窗控按钮按平台渲染；列表/阅读分栏拖拽调宽、持久化与双击复位。
//
// 用法：node tools/uitest/window.test.mjs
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
const page = await browser.newPage({ viewport: { width: 1280, height: 800 } });
await page.addInitScript(`(function(){${mock} install("main");})();`);
await page.goto(PAGE);
await page.waitForSelector("#rows .row");

// 1) 自绘窗控按钮：仅 Windows 显示（无头走查只渲染、不接事件）
const isWin = /Windows/i.test(await page.evaluate(() => navigator.userAgent));
const wc = await page.evaluate(() => {
  const el = document.getElementById("winControls");
  const btns = el.querySelectorAll(".wc-btn").length;
  return { hidden: el.hidden, btns };
});
check("窗控按钮按平台渲染", wc.hidden === !isWin && wc.btns === 3, JSON.stringify({ isWin, ...wc }));

// macOS shared toolbar owns the original button/input elements and handlers.
if (/Mac/i.test(await page.evaluate(() => navigator.userAgent))) {
  check("Mac 工具栏集中常用操作", await page.locator("#macToolbarSearch #searchInput").isVisible()
    && await page.locator("#macToolbarActions #composeBtn").isVisible()
    && await page.locator("#macToolbarActions #refreshBtn").isVisible());
  await page.locator("#filterToggle").click();
  check("列表筛选打开及语义状态", await page.locator("#filterBar").isVisible()
    && await page.locator("#filterToggle").getAttribute("aria-expanded") === "true");
  await page.locator("#filterToggle").click();
  await page.locator("#statusHelp").click();
  check("快捷键帮助打开", await page.locator("#helpOverlay").isVisible()
    && !await page.locator("#settingsOverlay").isVisible());
  await page.keyboard.press("Escape");
  check("帮助关闭后恢复焦点", await page.locator("#statusHelp").evaluate(el => document.activeElement === el));
}

// 2) 分栏拖拽调宽
const listW = () => page.evaluate(() => document.querySelector(".msglist").getBoundingClientRect().width);
const w0 = await listW();
const rzBox = await page.locator("#paneResizer").boundingBox();
await page.mouse.move(rzBox.x + 2, rzBox.y + 300);
await page.mouse.down();
await page.mouse.move(rzBox.x + 62, rzBox.y + 300, { steps: 5 });
await page.mouse.up();
const w1 = await listW();
check("拖拽调宽 +60px", Math.abs(w1 - (w0 + 60)) < 8, `${w0} → ${w1}`);

// 3) 宽度持久化
const saved = await page.evaluate(() => localStorage.getItem("agentmail-list-width"));
check("宽度写入 localStorage", Math.abs(parseInt(saved || "0", 10) - w1) < 8, `saved=${saved} w1=${w1}`);

// 4) 双击复位
const rzBox2 = await page.locator("#paneResizer").boundingBox();
await page.mouse.dblclick(rzBox2.x + 2, rzBox2.y + 300);
const w2 = await listW();
check("双击复位默认宽度", Math.abs(w2 - w0) < 2, `${w1} → ${w2}（默认 ${w0}）`);
const cleared = await page.evaluate(() => localStorage.getItem("agentmail-list-width"));
check("复位清除持久化", cleared === null, `cleared=${cleared}`);

// 5) 旧 hust-mail-* 偏好键迁移（读取时写入新键并删除旧键）
await page.evaluate(() => localStorage.setItem("hust-mail-theme", "dark"));
await page.reload();
await page.waitForSelector("#rows .row");
const migrated = await page.evaluate(() => ({
  theme: document.body.getAttribute("data-theme"),
  oldGone: localStorage.getItem("hust-mail-theme") === null,
  newVal: localStorage.getItem("agentmail-theme"),
}));
check("旧主题键迁移", migrated.theme === "dark" && migrated.oldGone && migrated.newVal === "dark", JSON.stringify(migrated));
await page.evaluate(() => localStorage.setItem("agentmail-theme", "light"));

// 6) 多选批量操作：切到列表视图，选中两行 → 批量栏出现 → 批量标已读 → 自动清空
await page.click('#viewSeg button[data-view="list"]');
await page.waitForSelector('#rows .row');
await page.evaluate(() => {
  toggleSelect(app.messages[0].uid, 0);
  toggleSelect(app.messages[1].uid, 1);
});
const sel = await page.evaluate(() => ({
  n: Object.keys(app.selected).length,
  barVisible: !document.getElementById("selBar").hidden,
  count: document.getElementById("selCount").textContent,
}));
check("多选两行后批量栏出现并计数", sel.n === 2 && sel.barVisible && sel.count.includes("2"), JSON.stringify(sel));
await page.click('#selBar button[data-act="read"]');
await page.waitForTimeout(300);
const readCalls = await page.evaluate(() => window.__MOCK_CALLS__.filter((c) => c.cmd === "set_flag").length);
check("批量标已读逐封调用 set_flag", readCalls === 2, `calls=${readCalls}`);
const after = await page.evaluate(() => ({
  n: Object.keys(app.selected).length,
  barHidden: document.getElementById("selBar").hidden,
}));
check("批量操作后清空选择", after.n === 0 && after.barHidden, JSON.stringify(after));

await page.close();
await browser.close();

let fail = 0;
for (const [n, ok, d] of results) {
  if (!ok) fail++;
  console.log((ok ? "  ✓ " : "  ✗ ") + n + (d && !ok ? "  → " + d : ""));
}
console.log(`\n窗口组件回归：${results.length} 项，失败 ${fail}`);
process.exit(fail ? 1 : 0);
