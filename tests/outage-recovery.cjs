// Isolated Linux regression: a successful local echo, 125 s of packet loss,
// DNS expiry, recovery while DNS is still down, then a different host.
const fs = require('node:fs');
const path = require('node:path');
const os = require('node:os');
const {spawn, execFileSync} = require('node:child_process');
const assert = require('node:assert/strict');
const delay = ms => new Promise(resolve => setTimeout(resolve, ms));
const hz = Number(execFileSync('getconf',['CLK_TCK']));
assert.equal(String(execFileSync('ip',['route','show'])).trim(),'', 'use a private loopback-only namespace');
const tmp = fs.mkdtempSync(path.join(os.tmpdir(),'sa-outage-'));
const so = path.join(tmp,'fixture.so');
const drop = path.join(tmp,'drop');
const base = 'http://127.0.0.1:18429';
const here = name => path.join(tmp,name);
const schedule = {ping_enabled:true,ping_interval:1,sample_enabled:false,sample_interval:5};
execFileSync('gcc',['-shared','-fPIC','tests/fixtures/slow-dns.c','tests/fixtures/icmp-errors.c','-ldl','-o',so]);
fs.writeFileSync(here('auth'),'admin:test-only\n');
fs.writeFileSync(here('monitor.json'), JSON.stringify({...schedule,target:'outage.invalid'}));
const child = spawn('target/debug/simpleadmin-httpd',['--http','127.0.0.1:18429','--static','development/simpleadmin/www','--auth-file',here('auth'),'--ttl-file',here('ttl')],{env:{...process.env,SIMPLEADMIN_MANAGE_ROOTFS:'0',LD_PRELOAD:so,TEST_ICMP_DROP_FILE:drop,TEST_DNS_ONCE:'1'},stdio:['ignore','ignore','pipe']});
let dnsJobs = 0;
child.stderr.on('data',b=>{dnsJobs+=(String(b).match(/DNS start:/g)||[]).length;});
function usage() {
  const dir='/proc/'+child.pid;
  const stat=fs.readFileSync(dir+'/stat','utf8').split(' ');
  const info=fs.readFileSync(dir+'/status','utf8');
  return {time:Date.now(),ticks:Number(stat[13])+Number(stat[14]),rssKB:+info.match(/VmRSS:\s+(\d+)/)[1],threads:+info.match(/Threads:\s+(\d+)/)[1],fds:fs.readdirSync(dir+'/fd').length};
}
(async()=>{
  await delay(1500);
  const login=await fetch(base+'/api/login',{method:'POST',body:'username=admin&password=test-only'});
  assert.equal(login.status,200);
  const cookie=login.headers.get('set-cookie').split(';')[0];
  async function call(endpoint='/api/telemetry',body) {
    const r=await fetch(base+endpoint,{method:body?'POST':'GET',headers:{cookie,'content-type':'application/json'},body:body?JSON.stringify(body):undefined,signal:AbortSignal.timeout(3000)});
    assert.equal(r.status,200); return r.json();
  }
  assert.equal((await call()).ping.at(-1).status,'ok');
  fs.writeFileSync(drop,'1');
  await delay(3000);
  const initial=usage();
  for(const ms of [62000,60000]) {
    await delay(ms);
    const data=await call();
    const last=data.ping.at(-1);
    const current=usage();
    console.log(JSON.stringify({seconds:(current.time-initial.time)/1000,dnsJobs,last,initial,current,cpuPercent:100000*(current.ticks-initial.ticks)/hz/(current.time-initial.time)}));
    assert.equal(last.status,'timeout');
    assert(dnsJobs>=2 && dnsJobs<35);
    assert(current.threads<=initial.threads+1 && current.fds<=initial.fds+3);
    assert(current.rssKB<initial.rssKB+6144);
    assert((current.ticks-initial.ticks)/hz < (current.time-initial.time)/1000*0.15);
  }
  fs.unlinkSync(drop);
  await delay(2300);
  assert.equal((await call()).ping.at(-1).status,'ok');
  await call('/api/telemetry/target',{target:'other.invalid'});
  await delay(1800);
  assert.equal((await call()).ping.at(-1).status,'dns_error');
  console.log('PASS bounded resources, DNS expiry, ICMP recovery and target change');
})().catch(e=>{console.error(e);process.exitCode=1;}).finally(()=>{child.kill();fs.rmSync(tmp,{recursive:true,force:true});});
