import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { chromium } from "playwright";

const mock = readFileSync(new URL("mock.js", import.meta.url), "utf8")
  .replace(/^module\.exports[\s\S]*$/m, "");
const url = new URL("../../frontend/index.html", import.meta.url).href;
const browser = await chromium.launch({ channel: "chrome" });

async function open(overrides = "") {
  const page = await browser.newPage();
  await page.addInitScript(`(function(){ ${mock}
    install("main");
    localStorage.setItem("agentmail-lang", "en");
    ${overrides}
  })();`);
  await page.goto(url);
  await page.locator("#rows .row").first().waitFor();
  return page;
}

try {
  const offline = await open(`
    const base = window.__TAURI__.core.invoke;
    window.__TAURI__.core.invoke = (cmd, args) => cmd === "sync"
      ? Promise.reject(new Error("offline fixture")) : base(cmd, args);
  `);
  await offline.locator("#stSync.err").waitFor();
  assert.match(await offline.locator("#stSyncText").innerText(), /cached mail/i);
  await offline.locator("#composeBtn").click();
  await offline.locator("#cTo").fill("recipient@example.invalid");
  await offline.locator("#cSubject").fill("Draft after disconnect");
  await offline.locator("#cBody").evaluate((el) => {
    el.innerHTML = "<strong>Kept formatting</strong>";
    el.dispatchEvent(new Event("input", { bubbles: true }));
  });
  await offline.locator("#cAttInput").setInputFiles({
    name: "notes.txt", mimeType: "text/plain", buffer: Buffer.from("test"),
  });
  await offline.locator("#cAtts").getByText("notes.txt").waitFor();
  await offline.keyboard.press("Escape");
  await offline.locator("#composeOverlay").waitFor({ state: "hidden" });
  assert.equal(await offline.evaluate(() => document.activeElement.id), "composeBtn");
  await offline.locator("#localDraftsBtn").click();
  await offline.getByRole("button", { name: "Draft after disconnect" }).click();
  await offline.locator("#cBody strong").getByText("Kept formatting").waitFor();
  await offline.locator("#cAtts").getByText("notes.txt").waitFor();
  await offline.close();

  const quickReply = await open(`
    const base = window.__TAURI__.core.invoke;
    window.reviewSends = [];
    window.__TAURI__.core.invoke = (cmd, args) => {
      if(cmd !== "send_message") return base(cmd, args);
      window.reviewSends.push(args.requestId);
      return new Promise(() => {});
    };
  `);
  await quickReply.locator('#viewSeg [data-view="list"]').click();
  await quickReply.locator("#rows .row").first().click();
  await quickReply.locator("#qBody").fill("One message");
  await quickReply.locator("#qBody").press("Meta+Enter");
  await quickReply.locator("#qBody").press("Meta+Enter");
  const ids = await quickReply.evaluate(() => window.reviewSends);
  assert.equal(ids.length, 1);
  assert.match(ids[0], /^[0-9a-f-]{36}$/i);
  await quickReply.close();

  const search = await open(`
    const base = window.__TAURI__.core.invoke;
    window.__TAURI__.core.invoke = (cmd, args) => {
      if(cmd !== "search_messages") return base(cmd, args);
      return Promise.resolve(Array.from({length:Math.min(110,args.limit)}, (_, index) => ({
        folder:"INBOX", folder_display:"Inbox", uid:index+1, subject:"Sample result " + index,
        from_name:"Fixture", date_unix:1, snippet:"fixture", seen:false
      })));
    };
  `);
  await search.locator("#filterToggle").click();
  await search.locator("#fDateFrom").fill("2026-01-01");
  await search.locator("#fDateFrom").fill("");
  assert.equal(await search.evaluate(() => app.searchFilter.date_from), 0);
  await search.locator("#searchInput").fill("Sample");
  await search.locator("#searchInput").press("Enter");
  await search.getByRole("button", { name: "Show more results" }).click();
  await search.waitForFunction(() => document.querySelectorAll("#rows .row").length === 110);
  assert.match(await search.locator("#listSummary").innerText(), /Local cache/);
  await search.locator("#historyBtn").click();
  await search.waitForFunction(() => window.__MOCK_CALLS__.some((entry) => entry.cmd === "backfill_history"));
  await search.close();

  const progress = await open(`
    const base = window.__TAURI__.core.invoke;
    window.__TAURI__.event = {
      listen: (_, listener) => { window.reportSync = (payload) => listener({payload}); return Promise.resolve(() => {}); },
    };
    window.__TAURI__.core.invoke = (cmd, args) => {
      if(cmd !== "sync") return base(cmd, args);
      window.progressId = args.requestId;
      return new Promise(resolve => { window.finishSync = resolve; });
    };
  `);
  await progress.waitForFunction(() => typeof window.finishSync === "function");
  await progress.locator("#stSync").click();
  await progress.getByRole("dialog", {name:"Sync details"}).waitFor();
  await progress.evaluate(() => {
    window.reportSync({id:window.progressId, progress:{folder_index:1,folder_total:4,examined:25,messages:52,compatible:true}});
    window.reportSync({id:"stale", progress:{folder_index:1,folder_total:1,examined:1,messages:1,compatible:false}});
  });
  assert.match(await progress.locator("#syncDetailsStatus").innerText(), /25\/52/);
  assert.equal(await progress.locator("#syncProgressBar").getAttribute("value"), "25");
  assert.equal(await progress.locator("#syncRetry").isDisabled(), true);
  await progress.evaluate(() => window.finishSync({new_messages:0,outbox_sent:0,failed_folders:[],synced_at:Math.floor(Date.now()/1000)}));
  await progress.waitForFunction(() => !document.getElementById("syncRetry").disabled);
  assert.match(await progress.locator("#syncDetailsLast").innerText(), /Last successful sync/);
  await progress.keyboard.press("Escape");
  await progress.locator("#syncOverlay").waitFor({state:"hidden"});
  await progress.close();

  const queue = await open();
  await queue.waitForFunction(() => refreshingAccount === null);
  const syncDelta = await queue.evaluate(async () => {
    const count = () => window.__MOCK_CALLS__.filter((entry) => entry.cmd === "sync").length;
    switchOutbox();
    const before = count();
    await refreshAll();
    return count() - before;
  });
  assert.equal(syncDelta, 1);
  const firstFolder = queue.locator("#folderList button[data-folder]").first();
  await firstFolder.focus();
  await firstFolder.press("Enter");
  await firstFolder.waitFor();
  assert.equal(await firstFolder.getAttribute("aria-current"), "true");
  await queue.close();
  const progressive = await open(`
    const base = window.__TAURI__.core.invoke;
    window.syncFixture = {};
    window.__TAURI__.event = {listen: (name, callback) => {
      if (name === "mail-sync-progress") window.syncFixture.report = callback;
      return Promise.resolve(() => {});
    }};
    window.__TAURI__.core.invoke = (cmd, args) => {
      const f = window.syncFixture;
      if (cmd === "sync") {
        f.id = args.requestId;
        return new Promise(resolve => { f.finish = resolve; });
      }
      if (f.committed && cmd === "fetch_threads") return Promise.resolve([
        {...THREADS[0], uid:9999, subject:"Inbox batch already available"}, ...THREADS
      ]);
      if (f.committed && cmd === "fetch_messages") return Promise.resolve([
        {...MESSAGES[0], uid:9999, subject:"Inbox batch already available"}, ...MESSAGES
      ]);
      return base(cmd, args);
    };
  `);
  await progressive.waitForFunction(() => window.syncFixture.id && window.syncFixture.report);
  await progressive.evaluate(() => {
    const f = window.syncFixture;
    f.committed = true;
    f.report({payload:{id:f.id,progress:{inbox:true,committed:true,examined:1,messages:25}}});
  });
  await progressive.locator("#rows").getByText("Inbox batch already available").waitFor();
  assert.ok(await progressive.evaluate(() => !!app.syncId));
  await progressive.close();

  const providerLogin = await browser.newPage();
  await providerLogin.addInitScript(`(function(){ ${mock}
    install("login");
    localStorage.setItem("agentmail-lang", "en");
    const base = window.__TAURI__.core.invoke;
    window.__TAURI__.core.invoke = (cmd, args) => {
      if (cmd === "oauth_providers") return Promise.resolve(["google", "microsoft"]);
      if (cmd === "test_servers") return Promise.resolve({imap_ok:true,smtp_ok:false,smtp_error:"fixture rejected"});
      if (cmd === "login_with_oauth") {
        window.oauthRequest = args;
        return Promise.resolve({...ACCOUNT, oauth_provider:"google", imap_host:"imap.gmail.com",
          imap_port:993, smtp_host:"smtp.gmail.com", smtp_port:587});
      }
      return base(cmd, args);
    };
  })();`);
  await providerLogin.goto(url);
  if (!(await providerLogin.locator("#lEmail").isVisible())) await providerLogin.locator("#newAcctBtn").click();
  await providerLogin.locator("#lEmail").fill("fixture@example.invalid");
  await providerLogin.locator("#srvToggle").click();
  await providerLogin.locator("#loginTestBtn").click();
  await providerLogin.locator("#loginTestResults .ok").getByText("IMAP secure connection OK").waitFor();
  await providerLogin.locator("#loginTestResults .bad").getByText(/SMTP.*fixture rejected/).waitFor();
  await providerLogin.locator("#oauthGoogle").click();
  await providerLogin.locator("#mainScreen.on").waitFor();
  assert.deepEqual(await providerLogin.evaluate(() => window.oauthRequest),
    { provider: "google", email: "fixture@example.invalid", remember: true });
  await providerLogin.evaluate(() => openSettings());
  assert.equal(await providerLogin.locator("#sImapHost").inputValue(), "imap.gmail.com");
  assert.ok(await providerLogin.locator("#sSmtpHost").evaluate(input => input.readOnly));
  await providerLogin.close();

  const review = await open(`
    const base = window.__TAURI__.core.invoke;
    window.__TAURI__.core.invoke = (cmd, args) => {
      if (cmd === "list_approvals") return Promise.resolve([{
        ...APPROVALS[0], sha256:window.latestApprovalSha || "seen-fixture", source_message:{folder:"inbox",uid:1,message_id:"<fixture@example.invalid>"}
      }]);
      if (cmd === "approve_draft") {
        window.approvedSha = args.expectSha;
        return Promise.reject(new Error("Changed on disk"));
      }
      if (cmd === "approval_source") {
        window.sourceRequest = args;
        return Promise.resolve("Original <script> display as plain text");
      }
      if (cmd === "updates_enabled") return Promise.resolve(true);
      if (cmd === "check_app_update") return Promise.resolve("0.4.0");
      if (cmd === "install_app_update") { window.updateVersion = args.version; return Promise.resolve(); }
      return base(cmd, args);
    };
  `);
  await review.locator('[data-folder="__APPROVAL__"]').click();
  await review.locator("#rows .row").first().click();
  await review.getByText("View original message", { exact: true }).click();
  await review.locator("#rBody pre").getByText("Original <script> display as plain text").waitFor();
  assert.equal(await review.locator("#rBody script").count(), 0);
  assert.equal(await review.evaluate(() => window.sourceRequest.expectSha), "seen-fixture");
  await review.evaluate(async () => {
    window.latestApprovalSha = "replaced-after-opening";
    await refreshApprovalBadge();
  });
  await review.locator('[data-apact="approve"]').click();
  assert.equal(await review.evaluate(() => window.approvedSha), "seen-fixture");
  await review.evaluate(() => openSettings());
  await review.locator("#checkAppUpdate").click();
  await review.getByText("Version 0.4.0 is available").waitFor();
  assert.equal(await review.evaluate(() => window.updateVersion), undefined);
  await review.locator("#installAppUpdate").click();
  await review.getByText("Update installed. Restart AgentMail to finish.").waitFor();
  assert.equal(await review.evaluate(() => window.updateVersion), "0.4.0");
  await review.close();
} finally {
  await browser.close();
}
console.log("Passed: offline reading and drafts, idempotent submission, search, queue refresh, keyboard focus, incremental inbox, OAuth entry, original-message review and update consent.");
