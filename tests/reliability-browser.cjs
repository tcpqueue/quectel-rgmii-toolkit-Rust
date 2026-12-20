// Browser regression against an isolated local preview. All SMS responses are fixtures.
const assert = require('node:assert/strict');
const {spawn} = require('node:child_process');
const {chromium} = require(process.env.PLAYWRIGHT_MODULE || 'playwright');
const fs = require('node:fs');
const path = require('node:path');
const tmp = fs.mkdtempSync(path.join(require('node:os').tmpdir(),'sa-regression-'));
const root = path.resolve(__dirname,'..');
const base = 'http://127.0.0.1:18591';
const srv = spawn(path.join(root,'target/debug/simpleadmin-httpd'),[
  '--mock','--http','127.0.0.1:18591','--static',path.join(root,'development/simpleadmin/www'),
  '--auth-file',path.join(tmp,'auth'),'--ttl-file',path.join(tmp,'ttl')
],{stdio:'ignore'});
let browser;
(async()=>{
  for(let i=0;i<60;i++){
    try {await fetch(base+'/login.html');break;} catch {await new Promise(r=>setTimeout(r,100));}
  }
  browser=await chromium.launch({headless:true});
  const ctx=await browser.newContext({locale:'en'});
  const login=await ctx.newPage();
  await login.goto(base+'/login.html');
  await login.fill('#username','admin');
  await login.fill('#password','admin');
  await login.click('#loginButton');await login.waitForURL(base+'/');
  await login.close();
  for(let i=0;i<3;i++) {
    const p=await ctx.newPage();
    const pending=new Set();
    let peak=0,limited=0;
    const actions=[];
    p.on('websocket',ws=>{
      ws.on('framesent',({payload})=>{
        const m=JSON.parse(payload);
        pending.add(m.id);
        peak=Math.max(peak,pending.size);
        actions.push(new URLSearchParams(m.body).get('action'));
      });
      ws.on('framereceived',({payload})=>{
        const m=JSON.parse(payload);
        if(m.status===429)limited++;
        pending.delete(m.id);
      });
    });
    await p.goto(base+'/#cells');
    await p.waitForTimeout(1200);
    assert(peak>0&&peak<=6);
    assert.equal(limited,0);
    for(const action of ['freq_lock','scan_status'])assert.equal(actions.filter(a=>a===action).length,1);
    console.log('PASS cells peak',peak,'429',limited);
    await p.close();
  }
  const p=await ctx.newPage();
  await p.addInitScript(()=>{
    window.WebSocket=class extends WebSocket {
      send(req){
        const m=JSON.parse(req);
        let status=200, data;
        if(m.path==='/api/forwarding')data={sms_enabled:true,cleanup:{pending:0}};
        if(m.path==='/api/sms_data'){
          if(new URLSearchParams(m.body).get('action')==='delete_indices'){
            status=400;data={ok:false,error:'simulated failure'};
          }else data={messages:[{indices:[2],sender:'100',text:'成功',fingerprint:'fixture',storage:'ME'}]};
        }
        if(m.path==='/api/test-rate'){status=429;data=null;}
        if(data===undefined)return super.send(req);
        const reply={id:m.id,status,body:data?JSON.stringify(data):'',error:status===429?'rate limited':''};
        queueMicrotask(()=>this.onmessage({data:JSON.stringify(reply)}));
      }
    };
  });
  await p.goto(base+'/#sms');
  await p.evaluate(()=>SimpleAdmin.Lang.setLanguage('en'));
  const preview=p.locator('.sa-sms-summary-preview');
  await preview.click();
  await p.waitForTimeout(160);
  assert.equal(await preview.textContent(),'成功');
  assert.equal(await p.locator('.sa-sms-message-text').textContent(),'成功');
  await p.keyboard.press('Escape');
  await p.locator('.sa-sms-select-checkbox').check();
  await p.locator('.sa-sms-inbox .btn-danger').click();
  await p.locator('#notification').waitFor({state:'visible',timeout:2000});
  assert.match(await p.locator('#notification').textContent(),/simulated failure/);
  assert.equal(await p.evaluate(()=>SimpleAdmin.Api.postJSON('/api/test-rate').catch(e=>e.message)),'rate limited');
  console.log('PASS SMS text in English, visible delete failure, WS 429 rejection');
  await p.goto(base+'/#at');
  await p.waitForTimeout(450);
  const count=await p.evaluate(async()=>{
    let calls=0;
    SimpleAdmin.Api.settingsData=async q=>{
      if(q.action==='at_queue')calls++;
      await new Promise(r=>setTimeout(r,40));
      return {done:[]};
    };
    for(let i=0;i<2;i++)document.dispatchEvent(new Event('visibilitychange'));
    await new Promise(r=>setTimeout(r,120));
    return calls;
  });
  assert.equal(count,1);
  const idle=await p.evaluate(async()=>{
    const app=SimpleAdmin.Pages.settings();
    const native=window.setTimeout;
    let next;
    window.setTimeout=(f,t,...args)=>{if(t===1500){next=f;return 0;}return native(f,t,...args);};
    window.fetch=async()=>({ok:true,status:200,json:async()=>({phase:'idle',current:'1',mock:false})});
    app.otaPoll();
    const once=next;
    next=null;
    await once();
    return !next;
  });
  assert(idle);
  console.log('PASS coalesced refresh and idle OTA polling');
})().catch(e=>{console.error(e);process.exitCode=1;}).finally(async()=>{
  if(browser)await browser.close();
  srv.kill();fs.rmSync(tmp,{recursive:true,force:true});
});
