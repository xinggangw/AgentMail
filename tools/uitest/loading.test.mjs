// Fictional messages only; hold remote responses to verify non-blocking reading.
import {chromium} from 'playwright';
import {readFileSync} from 'node:fs';
import {fileURLToPath,pathToFileURL} from 'node:url';
import path from 'node:path';
import assert from 'node:assert/strict';
const here=path.dirname(fileURLToPath(import.meta.url));
const root=path.resolve(here,'../..');
const mock=readFileSync(path.join(here,'mock.js'),'utf8').replace(/^module\.exports[\s\S]*$/m,'');
const browser=await chromium.launch({channel:'chrome'});
try{
 const page=await browser.newPage();const errors=[];page.on('pageerror',e=>errors.push(e.message));
 await page.addInitScript(`(function(){${mock}\ninstall('main');})();`);
 await page.goto(pathToFileURL(path.join(root,'frontend/index.html')).href);
 await page.waitForSelector('#rows .row');
 const result=await page.evaluate(async()=>{
   const original=invoke,folder=app.folder;
   const base=await original('fetch_message',{folder,uid:app.messages[0]?.uid || app.threads[0].uid});
   const calls=[],pending={};
   invoke=(cmd,args)=>{
     if(cmd!=='fetch_message')return original(cmd,args);
     calls.push({...args});
     if(args.refreshHtml)return new Promise((resolve,reject)=>pending[args.uid]={resolve,reject});
     return Promise.resolve({...base,uid:args.uid,body_html:'',body_text:'Immediate local '+args.uid,html_pending:true});
   };
   const tm={...app.threads[0],uids:[901,902,903],count:3};
   await openThread(tm);
   const latestFirst=calls.length===2 && calls.every(c=>c.uid===903) && $('rBody').textContent.includes('Immediate local 903');
   await expandThreadMessage(901);
   const lazyHistory=calls.filter(c=>!c.refreshHtml).map(c=>c.uid).join(',')==='903,901'
     && app.threadExpanded[901] && !$('rBody').querySelector('[data-tuid="902"]');
   await openMail(904);
   const immediate=app.current.uid===904 && $('rBody').textContent.includes('Immediate local 904');
   $('qBody').value='Unsent fictional reply';
   pending[904].resolve({...base,uid:904,body_html:'<p>Upgraded formatting</p>',body_text:'Upgraded formatting',html_pending:false});
   await new Promise(resolve=>setTimeout(resolve,0));
   const upgraded=$('rBody').textContent.includes('Upgraded formatting') && $('qBody').value==='Unsent fictional reply';
   pending[903].resolve({...base,uid:903,body_html:'<p>Stale thread</p>'});
   pending[901].resolve({...base,uid:901,body_html:'<p>Stale history</p>'});
   await new Promise(resolve=>setTimeout(resolve,0));
   const staleSafe=app.current.uid===904 && !$('rBody').textContent.includes('Stale');
   await openMail(905);
   pending[905].reject(new Error('Fictional offline response'));
   await new Promise(resolve=>setTimeout(resolve,0));
   const offline=$('rBody').textContent.includes('Immediate local 905');
   await openMail(906);showSplash('Account switch');resetAppState();
   pending[906].resolve({...base,uid:906,body_html:'<p>Previous account body</p>'});
   await new Promise(resolve=>setTimeout(resolve,0));
   const accountSafe=app.current===null && !$('rBody').textContent.includes('Previous account body');
   invoke=original;
   return {latestFirst,lazyHistory,immediate,upgraded,staleSafe,offline,accountSafe};
 });
 for(const[name,ok]of Object.entries(result)){assert.ok(ok,name);console.log('✓ '+name);}
 assert.deepEqual(errors,[]);
}finally{await browser.close();}
