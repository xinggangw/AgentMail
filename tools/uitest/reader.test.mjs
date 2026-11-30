// Offline regressions: async read ordering, fallback text, remote-image policy and layout.
import {chromium} from 'playwright';
import {readFileSync} from 'node:fs';
import {fileURLToPath, pathToFileURL} from 'node:url';
import path from 'node:path';
import assert from 'node:assert/strict';
const here = path.dirname(fileURLToPath(import.meta.url));
const root = path.resolve(here, '../..');
const mock = readFileSync(path.join(here, 'mock.js'), 'utf8').replace(/^module\.exports[\s\S]*$/m, '');
const browser = await chromium.launch({channel:'chrome'});
try {
  const page = await browser.newPage({viewport:{width:1280,height:800}});
  const errors = [];
  page.on('pageerror', e => errors.push(e.message));
  await page.addInitScript(`(function(){${mock}\ninstall('main');})();`);
  await page.addInitScript(() => {localStorage.setItem('agentmail-lang','zh');localStorage.setItem('agentmail-theme','light');});
  await page.goto(pathToFileURL(path.join(root,'frontend/index.html')).href);
  await page.waitForSelector('#rows .row');
  await page.click('#viewSeg button[data-view="list"]');
  await page.waitForSelector('#rows .row');
  const result = await page.evaluate(async () => {
    const original = invoke;
    const uids = app.messages.slice(0,2).map(m=>m.uid);
    const base = await original('fetch_message',{folder:app.folder,uid:uids[0]});
    const pending = {};
    invoke = (cmd,args) => cmd==='fetch_message'
      ? new Promise(resolve => {pending[args.uid]=resolve;}) : original(cmd,args);
    const first = openMail(uids[0]);
    const second = openMail(uids[1]);
    pending[uids[1]]({...base,uid:uids[1],subject:'Second',body_html:'<p>Latest body</p>'});
    await second;
    pending[uids[0]]({...base,uid:uids[0],subject:'First',body_html:'<p>Stale body</p>'});
    await first;
    const latest = app.current.uid===uids[1] && $('rBody').textContent.includes('Latest body');
    const thread = openThread({...app.threads[0],uids:[uids[0]]});
    const mail = openMail(uids[1]);
    pending[uids[1]]({...base,uid:uids[1],subject:'Selected',body_html:'<p>Selected body</p>'});
    await mail;
    pending[uids[0]]({...base,uid:uids[0],body_html:'<p>Stale thread</p>'});
    await thread;
    const threadSafe = app.current.uid===uids[1] && $('rBody').textContent.includes('Selected body');
    const read = openMail(uids[0]);
    renderReaderEmpty();
    pending[uids[0]]({...base,uid:uids[0]});
    await read;
    const emptySafe = $('readerFull').style.display==='none';
    const savedMessages = app.messages.slice();
    const lists = [];
    invoke = (cmd,args) => cmd==='fetch_messages'
      ? new Promise(resolve => lists.push(resolve))
      : cmd==='fetch_message' ? new Promise(resolve => {pending[args.uid]=resolve;}) : original(cmd,args);
    const oldList = loadMessages(false);
    const newList = loadMessages(false);
    lists[1]([{...savedMessages[0],subject:'New list'}]);
    await newList;
    lists[0]([{...savedMessages[0],subject:'Old list'}]);
    await oldList;
    const listSafe = app.messages[0].subject==='New list';
    app.messages = savedMessages;
    const accountRead = openMail(uids[0]);
    showSplash('Switching account');
    pending[uids[0]]({...base,uid:uids[0],subject:'Previous account'});
    await accountRead;
    const accountSafe = app.current===null;
    showMain();
    invoke = original;
    renderList();
    renderFullMessage({...base,body_html:'<style>.bad{}</style>',body_text:'中文纯文本\n<not-a-tag> & safe'});
    const fallback = $('rBody').textContent.includes('<not-a-tag> & safe') && !$('rBody').querySelector('not-a-tag');
    renderFullMessage({...base,body_html:'<img src="https://example.com/tracker.png">',body_text:''});
    const blocked = !$('rBody').querySelector('img') && $('remoteImgBar').style.display==='block';
    renderFullMessage({...base,body_html:'',body_text:'Plain only'});
    const reset = $('remoteImgBar').style.display==='none';
    return {latest,threadSafe,emptySafe,listSafe,accountSafe,fallback,blocked,reset};
  });
  for(const [name,ok] of Object.entries(result)){assert.ok(ok,name);console.log('✓ '+name);}
  await page.click('#rows .row');
  await page.waitForFunction(() => !!app.current);
  for(const theme of ['light','dark']) {
    await page.evaluate(theme=>document.body.dataset.theme=theme,theme);
    for(const width of [1024,1100,1280,1600]) {
      await page.setViewportSize({width,height:800});
      const metrics=await page.evaluate(()=>({
        overflow:document.documentElement.scrollWidth>innerWidth,
        bodyWidth:$('rBody').getBoundingClientRect().width,
        ink:getComputedStyle($('rBody')).color,
        paper:getComputedStyle($('rBody')).backgroundColor
      }));
      assert.equal(metrics.overflow,false,`${theme} ${width} viewport overflow`);
      assert.ok(metrics.bodyWidth>300,`${theme} ${width} reading width`);
      assert.equal(metrics.ink,'rgb(38, 51, 70)');
      assert.equal(metrics.paper,'rgb(255, 255, 255)');
    }
    await page.setViewportSize({width:1280,height:800});
    await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
    await page.screenshot({path:`/tmp/agentmail-ui-${theme}.png`});
  }
  await page.evaluate(() => {
    renderFullMessage({...app.current,body_html:'<table width="1200"><tr><td>Wide newsletter</td></tr></table>',body_text:''});
  });
  assert.equal(await page.evaluate(()=>document.documentElement.scrollWidth>innerWidth),false,'wide email overflow contained');
  assert.deepEqual(errors,[]);
  console.log('✓ light/dark at 1024, 1100, 1280, 1600; wide newsletter; no page errors');
} finally {await browser.close();}
