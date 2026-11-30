#!/usr/bin/env node
// 界面回归：布局尺寸、按钮体系、中英文一致性。
//
// 覆盖本轮修掉的问题：
//   - 写信窗口太小（撰写区仅 140px 高、弹层仅 560px 宽）
//   - 阅读工具栏 7 个按钮挤在一行会折行、缺分组、缺主次层次
//   - 英文界面下后端中文错误串原样显示（中英文混淆）
//
// 用法：node tools/uitest/ui.test.mjs
import { chromium } from "playwright";
import { fileURLToPath, pathToFileURL } from "url";
import path from "path";
import fs from "fs";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.resolve(__dirname, "../..");
const PAGE = pathToFileURL(path.join(ROOT, "frontend/index.html")).href;
const mockSrc = fs.readFileSync(path.join(__dirname, "mock.js"), "utf8").replace(/^module\.exports[\s\S]*$/m, "");

const results = [];
const check = (name, ok, detail) => { results.push([name, !!ok, detail]); };

async function newPage(browser, lang) {
  const page = await browser.newPage({ viewport: { width: 1280, height: 800 } });
  const logs = [];
  page.on("console", (m) => { if (m.type() === "error") logs.push(m.text()); });
  page.on("pageerror", (e) => logs.push(e.message));
  await page.addInitScript(`(function(){${mockSrc} install("main");})();`);
  await page.addInitScript(`try{localStorage.setItem("agentmail-lang","${lang}");localStorage.setItem("agentmail-theme","light");}catch(e){}`);
  await page.goto(PAGE, { waitUntil: "load" });
  await page.waitForSelector("#rows .row", { timeout: 15000 });
  return { page, logs };
}

const browser = await chromium.launch({ channel: "chrome" });

// ================= 1) 写信窗口尺寸 =================
{
  const { page, logs } = await newPage(browser, "zh");
  await page.evaluate(() => window.openCompose({ to: "", cc: "", subject: "" }));
  await page.waitForSelector("#composeOverlay.open", { timeout: 8000 });
  const m = await page.evaluate(() => {
    const modal = document.querySelector("#composeOverlay .modal");
    const body = document.getElementById("cBody");
    const r = (el) => { const b = el.getBoundingClientRect(); return { w: Math.round(b.width), h: Math.round(b.height) }; };
    return { modal: r(modal), body: r(body), vh: window.innerHeight, vw: window.innerWidth };
  });
  check("写信弹层宽度 ≥ 760px", m.modal.w >= 760, `${m.modal.w}px`);
  check("撰写区高度 ≥ 320px", m.body.h >= 320, `${m.body.h}px`);
  check("写信弹层不超出视口高度", m.modal.h <= m.vh - 20, `${m.modal.h}px / 视口 ${m.vh}px`);
  check("撰写区随弹层伸展（明显高于 300px 旧值）", m.body.h > 300, `${m.body.h}px`);
  check("写信视图无控制台错误", logs.length === 0, logs.join("; "));
  await page.close();
}

// ================= 2) 阅读工具栏按钮体系 =================
{
  const { page, logs } = await newPage(browser, "zh");
  await page.click('#viewSeg button[data-view="list"]');
  await page.waitForSelector("#rows .row");
  await page.click("#rows .row");
  await page.waitForFunction(() => {
    const b = document.getElementById("rBody");
    return b && b.innerHTML.trim().length > 40;
  }, null, { timeout: 8000 });

  const tb = await page.evaluate(() => {
    const bar = document.querySelector("#readerFull .toolbar");
    const btns = [...bar.querySelectorAll(".tb-btn")];
    const seps = bar.querySelectorAll(".tb-sep").length;
    // 只统计可见按钮：display:none 的（草稿才出现的"继续编辑"）高度为 0，
    // 混进来会把单行高度基准拉成 0，导致所有按钮都被误判成折行
    const vis = btns.filter((b) => b.offsetParent !== null);
    const rects = vis.map((b) => b.getBoundingClientRect());
    const singleLine = Math.min(...rects.map((r) => r.height));
    const wrapped = vis.filter((b, i) => rects[i].height > singleLine * 1.6).map((b) => b.id);
    // 换行判定不能看 top 是否相同：图标按钮比文字按钮矮，align-items:center
    // 会让同一行内按钮的 top 不同。要看 top 是否跨过一个行高。
    const tops = rects.map((r) => r.top);
    const minTop = Math.min(...tops);
    const maxH = Math.max(...rects.map((r) => r.height));
    const rows = tops.filter((t) => t > minTop + maxH * 0.5).length + 1;
    const iconOnly = vis.filter((b) => b.classList.contains("icon-only")).length;
    return {
      count: btns.length, seps,
      primary: btns.filter((b) => b.classList.contains("primary")).length,
      danger: btns.filter((b) => b.classList.contains("danger")).length,
      wrapped, rows, iconOnly,
      overflow: bar.scrollWidth > bar.clientWidth + 1,
      noTitle: btns.filter((b) => !b.getAttribute("title")).length,
    };
  });
  check("工具栏按钮齐全（≥7 个）", tb.count >= 7, `${tb.count} 个`);
  check("工具栏有分组隔断（≥2）", tb.seps >= 2, `${tb.seps} 条`);
  check("有且仅有一个主操作", tb.primary === 1, `${tb.primary} 个 primary`);
  check("危险操作单独标出", tb.danger === 1, `${tb.danger} 个 danger`);
  check("文件操作走图标形态（≥4 个 icon-only）", tb.iconOnly >= 4, `${tb.iconOnly} 个`);
  check("回复类保留文字标签（icon-only ≤ 4）", tb.iconOnly <= 4, `${tb.iconOnly} 个`);
  check("按钮文字不折行", tb.wrapped.length === 0, `折行: ${tb.wrapped.join(",")}`);
  check("工具栏不横向溢出", !tb.overflow);
  // 1280px（应用默认窗口）下 7 个按钮应单行排开，不留孤儿
  check("1280px 下工具栏单行（无孤儿按钮）", tb.rows === 1, `实际 ${tb.rows} 行`);
  check("工具栏按钮都有 title（窄屏降级靠它出提示）", tb.noTitle === 0, `缺 title: ${tb.noTitle}`);
  check("阅读视图无控制台错误", logs.length === 0, logs.join("; "));
  await page.close();
}

// ================= 2b) 窄屏与已保存的宽列表 =================
const isMac = process.platform === "darwin";
const sizes = [[1280], [1161], [1159], [1024]];
if (isMac) sizes.push([1024, 560]);
for (const [w, listWidth] of sizes) {
  const { page } = await newPage(browser, "zh");
  await page.setViewportSize({ width: w, height: 800 });
  if (listWidth) {
    await page.evaluate((width) => localStorage.setItem("agentmail-list-width", String(width)), listWidth);
    await page.reload();
  }
  await page.click('#viewSeg button[data-view="list"]');
  await page.waitForSelector("#rows .row");
  await page.click("#rows .row");
  await page.waitForFunction(() => {
    const b = document.getElementById("rBody");
    return b && b.innerHTML.trim().length > 40;
  }, null, { timeout: 8000 });
  const r = await page.evaluate(() => {
    const bar = document.querySelector("#readerFull .toolbar");
    const vis = [...bar.querySelectorAll(".tb-btn")].filter((b) => b.offsetParent !== null);
    const rects = vis.map((b) => b.getBoundingClientRect());
    // 换行判定不能只看 top 是否相同：图标按钮比文字按钮矮，align-items:center
    // 会让同一行内按钮的 top 相差几像素。按"top 是否跨过一个行高"判断。
    const tops = rects.map((x) => x.top);
    const minTop = Math.min(...tops);
    const maxH = Math.max(...rects.map((x) => x.height));
    return {
      rows: tops.filter((x) => x > minTop + maxH * 0.5).length + 1,
      n: vis.length,
      overflow: bar.scrollWidth > bar.clientWidth + 1,
      readerWidth: bar.closest(".reader").clientWidth,
      visibleLabels: vis.filter((b) => {
        const label = b.querySelector("span:not(.kbd)");
        return label && getComputedStyle(label).display !== "none";
      }).length,
    };
  });
  const size = listWidth ? `${w}px，保存列表宽度 ${listWidth}px` : `${w}px`;
  check(`${size} 下工具栏单行`, r.rows === 1, `实际 ${r.rows} 行`);
  check(`${size} 下工具栏不溢出`, !r.overflow);
  if (isMac) {
    check(`${size} 下阅读区至少 380px`, r.readerWidth >= 380, `实际 ${r.readerWidth}px`);
    check(`${size} 下操作文字随阅读区宽度调整`, r.visibleLabels === (r.readerWidth < 470 ? 1 : 3), `带文字 ${r.visibleLabels} 个`);
  } else {
    check(`${size} 下操作文字随窗口宽度调整`, w < 1160 ? r.visibleLabels === 0 : r.visibleLabels > 0, `带文字 ${r.visibleLabels} 个`);
  }
  await page.close();
}

// ================= 2c) 列表/审批/发件箱三个视图的工具栏都要单行 =================
for (const [vname, open] of [
  ["列表", async (p) => { await p.click('#viewSeg button[data-view="list"]'); await p.waitForSelector("#rows .row"); await p.click("#rows .row"); }],
  ["审批", async (p) => { await p.evaluate(() => window.switchApprovals()); await p.waitForSelector("#rows .row"); await p.click("#rows .row");
                          await p.waitForFunction(() => { const c = document.getElementById("rChips"); return c && c.querySelector("[data-apact]"); }, null, { timeout: 8000 }); }],
  ["发件箱", async (p) => { await p.evaluate(() => window.switchOutbox()); await p.waitForSelector("#rows .row"); await p.click("#rows .row"); await p.waitForTimeout(250); }],
]) {
  const { page } = await newPage(browser, "zh");
  await open(page);
  const r = await page.evaluate(() => {
    const bar = document.querySelector("#readerFull .toolbar");
    if (!bar) return { err: "工具栏不存在" };
    const vis = [...bar.querySelectorAll(".tb-btn")].filter((b) => b.offsetParent !== null);
    const rects = vis.map((b) => b.getBoundingClientRect());
    const tops = rects.map((x) => x.top), minTop = Math.min(...tops);
    const maxH = Math.max(...rects.map((x) => x.height));
    return {
      rows: tops.filter((t) => t > minTop + maxH * 0.5).length + 1,
      n: vis.length,
      iconOnly: vis.filter((b) => b.classList.contains("icon-only")).length,
      overflow: bar.scrollWidth > bar.clientWidth + 1,
      noTitle: vis.filter((b) => !b.getAttribute("title")).length,
    };
  });
  check(`${vname}视图工具栏单行`, r.rows === 1, `实际 ${r.rows} 行`);
  check(`${vname}视图工具栏不溢出`, !r.overflow);
  // 可见标签被截断（省略号）是最容易被忽略的外观问题，三个视图统一查一遍
  const clipped = await page.evaluate(() => {
    const out = [];
    document.querySelectorAll(".lf-name, .st-folder, .btn-primary, .tb-btn, .acct-badge, .fchip")
      .forEach((el) => {
        if (el.offsetParent === null) return;
        if (el.scrollWidth > el.clientWidth + 1) out.push(el.textContent.trim().slice(0, 24));
      });
    return out;
  });
  check(vname + "视图无截断标签", clipped.length === 0, clipped.join(" | "));
  check(`${vname}视图按钮都有 title`, r.noTitle === 0, `缺 ${r.noTitle} 个`);
  await page.close();
}

// ================= 3) 编辑器工具栏分组 =================
{
  const { page } = await newPage(browser, "zh");
  await page.evaluate(() => window.openCompose({ to: "", cc: "", subject: "" }));
  await page.waitForSelector("#composeOverlay.open");
  const ce = await page.evaluate(() => {
    const bar = document.getElementById("ceToolbar");
    return {
      btns: bar.querySelectorAll(".ce-btn").length,
      seps: bar.querySelectorAll(".ce-sep").length,
      overflow: bar.scrollWidth > bar.clientWidth + 1,
    };
  });
  check("编辑器工具栏按钮齐全（≥8 个）", ce.btns >= 8, `${ce.btns} 个`);
  check("编辑器工具栏有分组（≥2）", ce.seps >= 2, `${ce.seps} 条`);
  check("编辑器工具栏不溢出", !ce.overflow);
  await page.close();
}

// ================= 4) 中英文一致性 =================
{
  // 4a) 界面文案：英文模式下不出现 CJK
  const { page } = await newPage(browser, "en");
  await page.click('#viewSeg button[data-view="list"]');
  await page.waitForSelector("#rows .row");
  const cjk = await page.evaluate(() => {
    const SKIP = { SCRIPT: 1, STYLE: 1, NOSCRIPT: 1, TEMPLATE: 1, TITLE: 1 };
    const hits = [];
    const walk = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
    let n;
    while ((n = walk.nextNode())) {
      const p = n.parentElement; if (!p) continue;
      let a = p, skip = false;
      while (a && a !== document.body) { if (SKIP[a.tagName]) { skip = true; break; } a = a.parentElement; }
      if (skip) continue;
      if (p.offsetParent === null && getComputedStyle(p).position !== "fixed") continue;
      const v = (n.nodeValue || "").trim();
      // 邮件正文/主题/发件人/文件夹名/账号名都是**数据**（服务器与账号带来的真实内容），
      // 英文界面下显示中文文件夹名是正确行为，不属于"界面文案没翻译"
      if (p.closest("#rows, #rBody, .qreply, #composeOverlay, .sidebar, #sidebar, .acct-card")) continue;
      if (/[一-鿿]/.test(v)) hits.push(v.slice(0, 40));
    }
    return hits;
  });
  check("英文界面无中文残留（排除邮件内容）", cjk.length === 0, cjk.slice(0, 3).join(" | "));
  await page.close();
}

// 4b) 后端错误串：英文界面下不得显示中文
{
  const { page } = await newPage(browser, "en");
  const out = await page.evaluate(() => {
    const samples = [
      "无法连接服务器 mail.hust.edu.cn:993（连接超时）",
      "钥匙串中没有已保存的密码",
      "尚未登录，请先登录",
      "认证失败：用户名或密码错误",
      "内部错误：状态锁损坏",
      "读取附件失败 a.pdf：没有那个文件",
      "该待审批内容在确认之后发生了变化，已拒绝发送",
      "操作期间账号已从 a@x 切换为 b@x，已中止以免串号",
    ];
    return samples.map((m) => ({ in: m, out: window.translateError(m) }));
  });
  const stillZh = out.filter((x) => /[一-鿿]/.test(x.out));
  check("后端错误串在英文界面下已翻译", stillZh.length === 0,
    stillZh.map((x) => `${x.in.slice(0, 22)} → ${x.out.slice(0, 22)}`).join(" | "));
  // 词条表覆盖不到的新错误应当回落原文，而不是被吞掉或显示成 key
  const unknown = await page.evaluate(() => window.translateError("某个全新的后端错误：量子纠缠丢失"));
  check("未知错误回落为原文", unknown === "某个全新的后端错误：量子纠缠丢失", unknown);
  const zh = await page.evaluate(() => {
    window.setLang("zh");
    return ["无法连接服务器 x:993（超时）", "钥匙串中没有已保存的密码", "某个全新的后端错误：量子纠缠丢失"]
      .map((m) => ({ in: m, out: window.translateError(m) }));
  });
  const zhUntranslated = zh.filter((x) => /[一-鿿]/.test(x.out) === false);
  check("中文界面仍显示中文", zhUntranslated.length === 0,
    zhUntranslated.map((x) => x.in.slice(0, 18)).join(" | "));
  await page.close();
}

await browser.close();

// ================= 输出 =================
let fail = 0;
for (const [name, ok, detail] of results) {
  if (!ok) fail++;
  console.log((ok ? "  ✓ " : "  ✗ ") + name + (detail && !ok ? "  → " + detail : ""));
}
console.log(`\n界面回归：${results.length} 项，失败 ${fail}`);
process.exit(fail ? 1 : 0);
