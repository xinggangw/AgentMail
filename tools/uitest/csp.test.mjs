// Reproduce Tauri's release nonce injection rather than testing only file:// pages.
import {chromium} from 'playwright';
import {createServer} from 'node:http';
import {readFileSync} from 'node:fs';
import {fileURLToPath} from 'node:url';
import path from 'node:path';
import assert from 'node:assert/strict';
const here=path.dirname(fileURLToPath(import.meta.url));
const root=path.resolve(here,'../..');
const config=JSON.parse(readFileSync(path.join(root,'src-tauri/tauri.conf.json'),'utf8'));
const mock=readFileSync(path.join(here,'mock.js'),'utf8').replace(/^module\.exports[\s\S]*$/m,'');
const html=readFileSync(path.join(root,'frontend/index.html'),'utf8')
  .replace('<body>', '<body><div id="cspInlineProbe" style="padding-left:13px" hidden></div>')
  .replace(/<script\b/g,'<script nonce="release-test"')
  .replace(/<style\b/g,'<style nonce="release-test"');
const fixed=config.app.security.csp.replace('script-src ',"script-src 'nonce-release-test' ")
  .replace('style-src ',"style-src 'nonce-release-test' ");
const old=fixed.replace(/style-src-attr[^;]*;/,'');
const server=createServer((req,res)=>{
  if(req.url==='/experience.js'){
    res.setHeader('Content-Type','application/javascript');
    res.end(readFileSync(path.join(root,'frontend/experience.js')));return;
  }
  if(req.url==='/ui.css'){
    res.setHeader('Content-Type','text/css');
    res.end(readFileSync(path.join(root,'frontend/ui.css')));return;
  }
  res.setHeader('Content-Type','text/html; charset=utf-8');
  res.setHeader('Content-Security-Policy',req.url==='/old'?old:fixed);
  res.end(html);
});
await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));
const browser=await chromium.launch({channel:'chrome'});
try {
  for(const variant of ['old','fixed']){
    const page=await browser.newPage({viewport:{width:1280,height:800}});
    await page.addInitScript(`(function(){${mock}\ninstall('main');})();`);
    await page.goto(`http://127.0.0.1:${server.address().port}/${variant}`);
    await page.waitForSelector('#rows .row');
    await page.click('#viewSeg button[data-view="list"]');
    await page.click('#rows .row');
    await page.waitForFunction(()=>!!app.current);
    const result=await page.evaluate(()=>({
      inlinePadding:getComputedStyle($('cspInlineProbe')).paddingLeft,
      direction:getComputedStyle($('readerFull')).flexDirection,
      filterHidden:getComputedStyle($('filterBar')).display==='none',
      mailColor:getComputedStyle($('rBody').querySelector('td')).color,
      bodyInside:$('rBody').getBoundingClientRect().right<=innerWidth,
      bodyText:$('rBody').textContent.trim().length>0,
      scriptRemoved:!$('rBody').querySelector('script'),
    }));
    if(variant==='old'){
      assert.equal(result.direction,'row');
      assert.equal(result.inlinePadding,'0px');
      assert.notEqual(result.mailColor,'rgb(34, 34, 34)');
      console.log('✓ reproduced release CSP: blocked inline attributes, broken layout and mail styles');
    }else{
      assert.equal(result.direction,'column');
      assert.equal(result.inlinePadding,'13px');
      assert.equal(result.filterHidden,true);
      assert.equal(result.mailColor,'rgb(34, 34, 34)');
      assert.equal(result.bodyInside,true);
      assert.equal(result.bodyText,true);
      assert.equal(result.scriptRemoved,true);
      console.log('✓ fixed release CSP: vertical reader, hidden filters, mail presentation preserved');
    }
    await page.close();
  }
}finally{await browser.close();await new Promise(resolve=>server.close(resolve));}
