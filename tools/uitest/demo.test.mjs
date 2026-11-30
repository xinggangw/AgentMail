import assert from "node:assert/strict";
import { pathToFileURL } from "node:url";
import { chromium } from "playwright";

const url = process.argv[2] ? pathToFileURL(process.argv[2]).href : new URL("../../docs/demo/index.html", import.meta.url).href;
const browser = await chromium.launch({ channel: "chrome" });
try {
  for (const width of [1280, 390]) {
    const page = await browser.newPage({ viewport: { width, height: 900 } });
    const requests = [], errors = [];
    page.on("request", request => { if (/^https?:/.test(request.url())) requests.push(request.url()); });
    page.on("pageerror", error => errors.push(error.message));
    await page.goto(url);
    assert.equal(await page.locator("#subject").textContent(), "春季项目 · 周会纪要");
    const query = page.getByRole("searchbox");
    await query.fill("春季项目");
    assert.ok((await page.locator("#rows button").first().textContent()).includes("春季项目"));
    await query.fill("找不到的示例");
    assert.ok((await page.locator("#empty").textContent()).includes("没有匹配"));
    await page.getByRole("button", { name: "用示例生成跟进草稿" }).click();
    assert.ok((await page.locator("#from").textContent()).includes("lin@example.invalid"));
    assert.equal(await page.locator("#attachment").textContent(), "评审议程.txt");
    await page.locator("#source").click();
    assert.equal(await page.locator("#subject").textContent(), "春季项目 · 周会纪要");
    await page.getByRole("button", { name: "返回草稿" }).click();
    await page.getByRole("button", { name: "模拟批准", exact: true }).click();
    assert.equal(await page.getByRole("status").textContent(), "模拟批准完成。没有发送邮件。");
    await page.getByRole("button", { name: "重置示例" }).click();
    assert.equal(await page.locator("#listTitle").textContent(), "收件箱");
    assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    assert.deepEqual(requests, []);
    assert.deepEqual(errors, []);
    await page.close();
    console.log(`Demo passed at ${width}px.`);
  }
} finally {
  await browser.close();
}
