#!/usr/bin/env node
// AgentMail 前端无头回归走查。
//
// 用法：
//   node tools/uitest/run.mjs                  # 全量：9 视图 × 双主题 × 双语
//   node tools/uitest/run.mjs --keep-dark       # 深色截图也落盘（默认只落浅色到 docs/）
//   node tools/uitest/run.mjs --lang en         # 只跑英文
//   node tools/uitest/run.mjs --list            # 列出视图
//
// 每个视图都会做三类断言：
//   1. 控制台无 error、无未捕获异常
//   2. 页面上不出现 raw i18n key（形如 login.submit / status.unread）
//   3. 没有破图（<img> 的 naturalWidth === 0）
// 任何一条不满足即视为该视图失败，退出码非 0。

import { chromium } from "playwright";
import { fileURLToPath, pathToFileURL } from "url";
import path from "path";
import fs from "fs";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.resolve(__dirname, "../..");
const PAGE = pathToFileURL(path.join(ROOT, "frontend/index.html")).href;
const SHOTS = path.join(ROOT, "docs/screenshots");

const argv = process.argv.slice(2);
const has = (f) => argv.includes(f);
const opt = (n, d) => {
  const i = argv.indexOf(n);
  return i >= 0 && argv[i + 1] ? argv[i + 1] : d;
};
const KEEP_DARK = has("--keep-dark");
const LANGS = opt("--lang") ? [opt("--lang")] : ["zh", "en"];
const THEMES = KEEP_DARK ? ["light", "dark"] : ["light"];

// 视图定义：name 用于文件名，open(page) 负责把界面切到该视图
const VIEWS = [
  {
    name: "01-login",
    scenario: "login",
    async open() {},
  },
  {
    name: "02-list",
    async open(page) {
      await page.waitForSelector("#rows .row", { timeout: 8000 });
      // 默认是会话视图，点左侧分段控件切到平铺列表
      await page.click('#viewSeg button[data-view="list"]');
      await page.waitForSelector("#rows .row", { timeout: 8000 });
    },
  },
  {
    name: "03-thread",
    async open(page) {
      await page.waitForSelector("#rows .row", { timeout: 8000 });
      await page.click('#viewSeg button[data-view="thread"]');
      await page.waitForSelector("#rows .row", { timeout: 8000 });
      // 展开一个会话，截到会话阅读面板
      await page.click("#rows .row");
      await page.waitForFunction(
        () => {
          const b = document.getElementById("rBody");
          return b && b.querySelector(".thr-body");
        },
        null,
        { timeout: 8000 }
      );
    },
  },
  {
    name: "04-reader",
    async open(page) {
      await page.waitForSelector("#rows .row", { timeout: 8000 });
      await page.click('#viewSeg button[data-view="list"]');
      await page.waitForSelector("#rows .row", { timeout: 8000 });
      await page.click("#rows .row");
      await page.waitForSelector("#rBody", { timeout: 8000 });
      await page.waitForFunction(
        () => {
          const e = document.getElementById("rBody");
          return e && e.innerHTML.trim().length > 40;
        },
        null,
        { timeout: 8000 }
      );
    },
  },
  {
    name: "05-compose",
    async open(page) {
      await page.waitForSelector("#rows .row", { timeout: 8000 });
      await page.evaluate(() => window.__openComposeForTest());
      await page.waitForSelector("#composeOverlay.open", { timeout: 8000 });
      await page.fill("#cTo", "jw@example.invalid");
      await page.fill("#cSubject", "无头走查：测试邮件");
      await page.evaluate(() => {
        document.getElementById("cBody").innerHTML = "这是一封<b>无头走查</b>测试邮件。";
      });
    },
  },
  {
    name: "06-search",
    async open(page) {
      await page.waitForSelector("#rows .row", { timeout: 8000 });
      await page.fill("#searchInput", "基金申报");
      // 前端对 >=3 字符的查询做 500ms 防抖后走全局搜索（invoke search_messages）。
      // 等 searchMode 真正置位并拿到结果，而不是只看行数——本地过滤也会出行数。
      await page.waitForFunction(
        () => window.app && app.searchMode === true && app.searchResults.length > 0,
        null,
        { timeout: 10000 }
      );
      await page.waitForTimeout(250);
    },
  },
  {
    name: "07-approval",
    async open(page) {
      await page.waitForSelector("#rows .row", { timeout: 8000 });
      await page.evaluate(() => window.switchApprovals());
      await page.waitForSelector("#rows .row", { timeout: 8000 });
      // 打开第一条待审批，让详情与操作按钮入镜
      await page.click("#rows .row");
      await page.waitForFunction(
        () => {
          const c = document.getElementById("rChips");
          return c && c.querySelector("[data-apact]");
        },
        null,
        { timeout: 8000 }
      );
    },
  },
  {
    name: "08-outbox",
    async open(page) {
      await page.waitForSelector("#rows .row", { timeout: 8000 });
      await page.evaluate(() => window.switchOutbox());
      await page.waitForSelector("#rows .row", { timeout: 8000 });
      await page.click("#rows .row");
      await page.waitForTimeout(200);
    },
  },
  {
    name: "09-settings",
    async open(page) {
      await page.waitForSelector("#rows .row", { timeout: 8000 });
      await page.evaluate(() => {
        const b = document.querySelector('[data-act="settings"]');
        if (b) b.click();
      });
      await page.waitForSelector("#settingsOverlay.open", { timeout: 8000 });
    },
  },
];

if (has("--list")) {
  console.log(VIEWS.map((v) => v.name).join("\n"));
  process.exit(0);
}

// ---- 断言 ----
function findRawKeys() {
  // 注意：page.evaluate 只序列化函数体，外层常量带不进页面，必须内联。
  // 只看"用户能看见的界面文字"：script/style 里的代码、隐藏容器的占位文案都不算，
  // 否则整页源码都会被误报成 key 泄漏。
  const RAW_KEY = /(?:^|[\s"'(>])[a-z][\w-]*\.[a-z][\w-]*(?:[.:][\w-]+)*(?:$|[\s"'<)])/;
  const looksOk = /https?:|@|\.(com|cn|edu|org|invalid|png|jpg|jpeg|gif|pdf|css|js)([)\s]|$)|@[\w.]+\.[a-z]{2,}/i;
  const SKIP = { SCRIPT: 1, STYLE: 1, NOSCRIPT: 1, TEMPLATE: 1, TITLE: 1 };
  const hits = [];
  const walk = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
  let n;
  while ((n = walk.nextNode())) {
    const parent = n.parentElement;
    if (!parent) continue;
    // script/style 里的源码文本不是界面文案
    let a2 = parent, inSkipped = false;
    while (a2 && a2 !== document.body) {
      if (SKIP[a2.tagName]) { inSkipped = true; break; }
      a2 = a2.parentElement;
    }
    if (inSkipped) continue;
    // 不可见（display:none / 隐藏 overlay）不算
    if (parent.offsetParent === null && getComputedStyle(parent).position !== "fixed") continue;
    const v = (n.nodeValue || "").trim();
    if (!v) continue;
    if (looksOk.test(v)) continue;
    if (RAW_KEY.test(v)) hits.push(v.slice(0, 70));
  }
  return hits;
}

function findBrokenImages() {
  const bad = [];
  document.querySelectorAll("img").forEach((im) => {
    if (!im.getAttribute("src")) return;
    if (im.complete && im.naturalWidth === 0) {
      bad.push(im.getAttribute("src").slice(0, 80));
    }
  });
  return bad;
}

const results = [];

async function shot(view, lang, theme, outPath) {
  // 用系统已安装的 Chrome：不额外下载 playwright 自带的 chromium 构建
  // （本机缓存里的版本与当前 playwright 期望的 build 号对不上）
  const browser = await chromium.launch({ channel: "chrome" });
  const context = await browser.newContext({
    viewport: { width: 1280, height: 800 },
    deviceScaleFactor: 2,
  });
  const page = await context.newPage();
  const logs = [];
  page.on("console", (m) => {
    if (m.type() === "error") logs.push(`console.error: ${m.text()}`);
  });
  page.on("pageerror", (e) => logs.push(`pageerror: ${e.message}`));

  // 安装 mock + 预设语言/主题。
  // mock.js 是 CommonJS（末尾有 module.exports），整段塞进页面时 module 不存在，
  // 所以注入前把导出语句剥掉。
  const mockSrc = fs
    .readFileSync(path.join(__dirname, "mock.js"), "utf8")
    .replace(/^module\.exports[\s\S]*$/m, "");
  await page.addInitScript(`
    (function(){
      ${mockSrc}
      install(${JSON.stringify(view.scenario || "main")});
    })();
  `);
  await page.addInitScript(`
    (function(){
      try {
        localStorage.setItem("agentmail-lang", ${JSON.stringify(lang)});
        localStorage.setItem("agentmail-theme", ${JSON.stringify(theme)});
        localStorage.setItem("agentmail-view-mode", "thread");
      } catch(e){}
    })();
  `);

  // 给走查用的两个便利钩子
  await page.addInitScript(`
    window.__openComposeForTest = function(){
      if (window.openCompose) window.openCompose({to:"", cc:"", subject:""});
    };
  `);

  let err = null;
  try {
    await page.goto(PAGE, { waitUntil: "load" });
    await view.open(page);
    // 等字体与布局稳定，避免截到半渲染状态
    await page.evaluate(() => document.fonts && document.fonts.ready);
    await page.waitForTimeout(150);
  } catch (e) {
    err = e.message;
  }

  const rawKeys = err ? [] : await page.evaluate(findRawKeys);
  const brokenImgs = err ? [] : await page.evaluate(findBrokenImages);
  const text = err ? "" : await page.evaluate(() => document.body.innerText);

  if (outPath) {
    fs.mkdirSync(path.dirname(outPath), { recursive: true });
    await page.addStyleTag({content:"#toast { display: none !important; }"});
    await page.screenshot({ path: outPath, fullPage: false });
  }
  await browser.close();

  return { view: view.name, lang, theme, err, logs, rawKeys, brokenImgs, text, outPath };
}

(async () => {
  console.log(`AgentMail 无头走查：${VIEWS.length} 视图 × ${THEMES.length} 主题 × ${LANGS.length} 语言\n`);
  for (const lang of LANGS) {
    for (const theme of THEMES) {
      for (const view of VIEWS) {
        const isLight = theme === "light";
        const dir = isLight ? path.join(SHOTS, lang) : path.join(SHOTS, "_dark", lang);
        const out = path.join(dir, `${view.name}.png`);
        const r = await shot(view, lang, theme, isLight ? out : (KEEP_DARK ? out : null));
        results.push(r);
        const problems = [];
        if (r.err) problems.push(`打开失败: ${r.err}`);
        if (r.logs.length) problems.push(`${r.logs.length} 条控制台错误`);
        if (r.rawKeys.length) problems.push(`raw i18n key: ${r.rawKeys.slice(0, 3).join(" | ")}`);
        if (r.brokenImgs.length) problems.push(`破图: ${r.brokenImgs.slice(0, 2).join(" | ")}`);
        const flag = problems.length ? "✗" : "✓";
        console.log(`${flag} ${lang}/${theme} ${view.name}${problems.length ? "  → " + problems.join("; ") : ""}`);
      }
    }
  }

  // 明细输出，便于定位
  const bad = results.filter((r) => r.err || r.logs.length || r.rawKeys.length || r.brokenImgs.length);
  if (bad.length) {
    console.log("\n===== 失败明细 =====");
    for (const r of bad) {
      console.log(`\n[${r.lang}/${r.theme}] ${r.view}`);
      if (r.err) console.log("  err:", r.err);
      r.logs.forEach((l) => console.log("  ", l));
      r.rawKeys.forEach((k) => console.log("   raw key:", k));
      r.brokenImgs.forEach((b) => console.log("   破图:", b));
    }
  }
  console.log(`\n合计 ${results.length} 张，通过 ${results.length - bad.length}，失败 ${bad.length}`);
  process.exit(bad.length ? 1 : 0);
})();
