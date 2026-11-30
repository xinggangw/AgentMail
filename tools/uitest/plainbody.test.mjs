import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { JSDOM } from "jsdom";

const app = readFileSync(new URL("../../frontend/index.html", import.meta.url), "utf8");
const start = app.indexOf("var HTML_ALLOW_TAGS");
const end = app.indexOf("var bodyCache", start);
const { window } = new JSDOM("<main></main>", { runScripts: "outside-only" });
window.eval(`
  function esc(s) {
    var el = document.createElement("span");
    el.textContent = s;
    return el.innerHTML;
  }
  ${app.slice(start, end)}
`);

const render = window.document.querySelector("main");
const samples = [
  "林老师您好，\n\n会议调整至下周一。<请确认> & 谢谢。",
  "Forwarded message:\nFrom: assistant@example.invalid\nLiteral text: </p> & <script>bad()</script>",
  "Formula: \\href{https://example.invalid}{reference}\n日本語 café 🚀",
];
for (const sample of samples) {
  const html = window.esc(sample).replaceAll("\n", "<br>");
  render.innerHTML = window.sanitizeHtml(html);
  render.querySelectorAll("br").forEach(node => node.replaceWith("\n"));
  assert.equal(render.textContent, sample);
  assert.equal(render.querySelector("script"), null);
}
console.log(`Passed ${samples.length} synthetic plain-text render cases.`);
