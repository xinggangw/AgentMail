#!/usr/bin/env node
// 邮件 HTML 渲染回归套件。
//
// 覆盖两类问题：
//   1. 外观 —— 真实邮件的排版不能被误伤（表格、内联样式、中文、emoji、链接）
//   2. 安全 —— XSS 向量不能因为"修排版"而回退
//
// 之前真实踩到的三个坑都在这里有对应用例：
//   - <style> 放在 body 中下段 → CSS 原文被当正文显示（剥壳保子节点的副作用）
//   - 顶层 <td>/<tr> 片段 → DOMParser 文档解析会丢弃标签、只留文字导致内容错位
//   - 内联样式被整条丢弃，排版全失效
//
// 用法：node tools/uitest/sanitize.test.mjs
import { JSDOM } from "jsdom";
import { fileURLToPath } from "url";
import path from "path";
import fs from "fs";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const src = fs.readFileSync(path.resolve(__dirname, "../../frontend/index.html"), "utf8");
const a = src.indexOf("var HTML_ALLOW_TAGS");
const b = src.indexOf("/* ========== 登录页 / 启动 splash");
if (a < 0 || b < 0) throw new Error("未能从 index.html 定位 sanitizer 代码块");

const dom = new JSDOM("<!doctype html><html><body><div id=r></div></body></html>");
const harness = `
const { JSDOM } = require("jsdom");
const dom = new JSDOM("<!doctype html><html><body><div id=r></div></body></html>");
global.document = dom.window.document;
function esc(s){ return String(s==null?"":s).replace(/&/g,"&amp;").replace(/</g,"&lt;").replace(/>/g,"&gt;").replace(/"/g,"&quot;"); }
function t(k){ return k; }
${src.slice(a, b)}
module.exports = { sanitizeHtml };
`;
// 必须写在 harness 同目录：放 /tmp 的话 require("jsdom") 解析不到 node_modules
const HARNESS = path.join(__dirname, ".san-harness.cjs");
fs.writeFileSync(HARNESS, harness);
const { sanitizeHtml } = (await import("node:module")).createRequire(import.meta.url)(HARNESS);

const WIN = dom.window;
const box = () => WIN.document.getElementById("r");
const vis = (h) => { box().innerHTML = h; return box().textContent.replace(/\s+/g, " ").trim(); };
function badAttrs(h) {
  box().innerHTML = h;
  const bad = [];
  box().querySelectorAll("*").forEach((e) => {
    for (const at of e.attributes) {
      const n = at.name.toLowerCase();
      if (n.startsWith("on")) bad.push("事件属性 " + n);
      if (n === "style" && /url\s*\(|expression\s*\(|@import|position\s*:|z-index|javascript/i.test(at.value))
        bad.push("style 危险值 " + at.value.slice(0, 40));
      if (["href", "src", "cite", "longdesc"].includes(n)) {
        const v = at.value.replace(/[\u0000-\u0020\u007f]/g, "");
        if (/^(javascript|vbscript):/i.test(v)) bad.push("危险协议 " + n);
        if (/^data:/i.test(v) && !/^data:image\/(png|jpe?g|gif|webp);base64,/i.test(v)) bad.push("非白名单 data: " + n);
      }
    }
    const t = e.tagName.toLowerCase();
    if (t === "svg" || t === "math" || t === "script" || t === "style" || t === "iframe")
      bad.push("载体元素 <" + t + ">");
  });
  return bad;
}

const CASES = [];
const add = (name, fn) => CASES.push([name, fn]);
const leak = (h) => /\{|\}|@media|@font-face|mso-|expression\(|px;|color:\s*#/i.test(vis(h));

// ---------- 外观：源码不得泄漏成正文 ----------
add("body 末尾的 <style> 不泄漏 CSS", () => !leak(sanitizeHtml('<p>正文</p><style>.x{color:red}</style>', false)));
add("body 开头的 <style> 不泄漏 CSS", () => vis(sanitizeHtml('<style>a{b:c}</style><p>你好</p>', false)) === "你好");
add("表格后的 <style> 不泄漏 CSS", () => !leak(sanitizeHtml('<table><tr><td>内容</td></tr></table><style>.q{color:red}</style>', false)));
add("条件注释内的 <style> 不泄漏", () => !/\w\{|\}/.test(vis(sanitizeHtml('<!--[if mso]><style>.m{w:1}</style><![endif]--><p>内容</p>', false))));
add("<script> 不泄漏 JS", () => !/var |alert|function/.test(vis(sanitizeHtml('<script>var x=1;alert(2)</script><p>正文</p>', false))));
add("<noscript> 不泄漏提示", () => !/请开启/.test(vis(sanitizeHtml('<noscript>请开启JS</noscript><p>正文</p>', false))));
add("<title> 不泄漏", () => !/邮件标题/.test(vis(sanitizeHtml('<title>邮件标题</title><p>正文</p>', false))));

// ---------- 功能：顶层表格片段不能被解析器吃掉 ----------
add("顶层 <td> 片段内容不丢", () => { const h = sanitizeHtml('<td style="color:red">单元格</td>', false);
  return /单元格/.test(h) && /<td/.test(h); });
add("顶层 <tr> 片段内容不丢", () => /行/.test(sanitizeHtml('<tr><td>行</td></tr>', false)));
add("嵌套表格结构保留", () => { const h = sanitizeHtml('<table><tbody><tr><td><table><tr><td>嵌套</td></tr></table></td></tr></tbody></table>', false);
  return (h.match(/<table>/g) || []).length === 2; });
add("完整 html 文档取到 body", () => /文档表格/.test(sanitizeHtml('<html><body><table><tr><td>文档表格</td></tr></table></body></html>', false)));

// ---------- 外观：正常排版不能被误伤 ----------
add("表格排版属性保留", () => { const h = sanitizeHtml('<table width="600" cellspacing="0" cellpadding="8" border="1" bgcolor="#f5f5f5"><tr><td align="center" valign="top" colspan="2">内容</td></tr></table>', false);
  return ["width=\"600\"", "cellpadding=\"8\"", "bgcolor=\"#f5f5f5\"", "align=\"center\"", "valign=\"top\"", "colspan=\"2\""].every(x => h.includes(x)); });
add("内联排版样式保留", () => { const h = sanitizeHtml('<div style="color:#333;font-size:14px;line-height:1.6;padding:8px 12px;text-align:center">正文</div>', false);
  return /color:\s*#333/.test(h) && /line-height:\s*1\.6/.test(h) && /text-align:\s*center/.test(h); });
add("td 内联样式保留", () => /line-height/.test(sanitizeHtml('<td style="line-height:1.6">字</td>', false)));
add("字体名带引号不被误杀", () => /font-family/.test(sanitizeHtml(`<td style="font-family:'Microsoft YaHei',Arial">字</td>`, false)));
add("链接保留并加 rel", () => { const h = sanitizeHtml('<a href="https://a.cn">链接</a>', false);
  return /https:\/\/a\.cn/.test(h) && /noopener/.test(h); });
add("中文与 emoji 保留", () => { const h = sanitizeHtml('<p>你好 🎉 附件见附件</p>', false); return /你好/.test(h) && /🎉/.test(h); });
add("列表保留", () => (sanitizeHtml('<ul><li>一</li><li>二</li></ul>', false).match(/<li>/g) || []).length === 2);
add("cid 内联图保留", () => /cid:abc@x/.test(sanitizeHtml('<img src="cid:abc@x" alt="图">', false)));
add("远程图默认拦截 / 放行", () => { const x = sanitizeHtml('<img src="https://cdn/a.png">', false);
  const y = sanitizeHtml('<img src="https://cdn/a.png">', true);
  return !/cdn\/a\.png/.test(x) && /cdn\/a\.png/.test(y); });

// ---------- 安全：修排版不能让 XSS 回退 ----------
add("XSS 全向量仍被拦", () => {
  const v = ['<img/src=x/onerror=alert(1)>', '<a href="&#106;avascript:alert(1)">x</a>',
    '<svg><g onload=alert(1)></g></svg>', '<math><mtext><table><mglyph><style><img src=x onerror=alert(1)>',
    '<iframe src="https://e"></iframe>', '<meta http-equiv=refresh content="0;url=https://e">',
    '<form action="https://e"><input></form>', '<base href="https://e">', '<object data="x"></object>',
    '<embed src="x">', '<div style="background:url(https://e)">x</div>',
    '<div style="width:expression(alert(1))">x</div>',
    '<div style="position:fixed;top:0;left:0;z-index:9">x</div>',
    '<img src="data:image/svg+xml;base64,PHN2Zz4=">', '<IMG SRC=x ONERROR=alert(1)>',
    '<style>@import url(https://e)</style><p>x</p>'];
  return v.every(x => badAttrs(sanitizeHtml(x, false)).length === 0);
});
add("style 里藏的 payload 不进正文", () => !/alert/.test(vis(sanitizeHtml('<style>x{background:url(javascript:alert(1))}</style><p>正文</p>', false))));

let fail = 0;
for (const [n, fn] of CASES) {
  let ok = false, err = "";
  try { ok = !!fn(); } catch (e) { err = e.message; }
  if (!ok) fail++;
  console.log((ok ? "  ✓ " : "  ✗ ") + n + (err ? "  (" + err + ")" : ""));
}
console.log(`\n邮件渲染回归：${CASES.length} 项，失败 ${fail}`);
fs.rmSync(HARNESS, { force: true });
process.exit(fail ? 1 : 0);
