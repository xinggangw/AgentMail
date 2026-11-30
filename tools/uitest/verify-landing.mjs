import assert from "node:assert/strict";
import { chromium } from "playwright";

const url = new URL("../../docs/index.html", import.meta.url).href;
const browser = await chromium.launch({ channel: "chrome" });
try {
  for (const width of [1280, 390]) {
    const page = await browser.newPage({ viewport: { width, height: 900 } });
    const errors = [];
    page.on("pageerror", error => errors.push(error.message));
    page.on("console", message => { if (message.type() === "error") errors.push(message.text()); });
    await page.goto(url, { waitUntil: "load" });
    for (const image of await page.locator("img").all()) {
      await image.scrollIntoViewIfNeeded();
      assert.ok(await image.evaluate(async el => {
        try { await el.decode(); return el.naturalWidth > 0; } catch { return false; }
      }), await image.getAttribute("src"));
    }
    assert.deepEqual(errors, []);
    assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    assert.equal(await page.getByRole("link", { name: "下载安装" }).getAttribute("href"),
      "https://github.com/xwcv/AgentMail/releases/latest");
    assert.equal(await page.getByRole("link", { name: "试用示例邮箱" }).getAttribute("href"), "demo/index.html");
    await page.getByRole("navigation").getByRole("link", {name:"安装",exact:true}).click();
    assert.ok(page.url().endsWith("#install"));
    console.log(`Landing page passed at ${width}px.`);
    await page.close();
  }
} finally {
  await browser.close();
}
