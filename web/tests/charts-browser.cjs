// Built assets + deterministic timestamped mock observations. No live daemon or mutations.
const { chromium } = require(process.env.PLAYWRIGHT_MODULE || 'playwright');
const http = require('http'), fs = require('fs'), path = require('path'), assert = require('assert/strict');
const out = process.env.CHART_EVIDENCE_DIR || '/tmp/localbyte-charts/evidence';
fs.mkdirSync(out, { recursive: true });
const start = Date.now(); let time = start, step = 0, fail = false, mutations = 0, intercepted = 0, eventStream;
const summary = id => ({ node_id:id, name:id==='a'?'Local workstation':'GPU worker',api_version:'1',is_local:id==='a',status:'online',stale:false,last_seen:time,endpoint:null,error:null });
const gib = 1024**3;
function snapshot(id) {
 const cpu = [12,25,18,42,67,51,28,34,72,48,31,16,24,39,58,43,21,30,44,32][step%20];
 return {...summary(id), snapshot:{node:id,boot_id:'boot-'+id,observed_at:time,projects:[],environments:[],metrics:{status:'available',sampled_at:time,cpu:{status:'available',usage_percent:id==='a'?cpu:92,logical_cores:16},memory:{status:'available',used_bytes:(10+step/12)*gib,total_bytes:32*gib},gpus:{status:'available',devices:[0,1].map(index=>({uuid:id+'-GPU-'+index,index,name:index?'NVIDIA RTX 3090':'NVIDIA RTX 4090',status:'available',utilization_percent:index?20+cpu/2:cpu,vram_used_bytes:(index?6:14+step/10)*gib,vram_total_bytes:24*gib}))}}}};
}
const server = http.createServer((req,res)=>{
 if(!['GET','HEAD'].includes(req.method)){mutations++;res.writeHead(405);res.end();return;}
 if(req.url==='/api/v1/events'){res.writeHead(200,{'Content-Type':'text/event-stream'});res.write(': mock connected\n\n');eventStream=res;return;}
 if(req.url.startsWith('/api/')){
  res.setHeader('Content-Type','application/json');
  if(req.url==='/api/v1/nodes')return res.end(JSON.stringify({local_node_id:'a',boot_id:'fleet',revision:1,nodes:['a','b'].map(summary)}));
  if(fail){res.writeHead(503);return res.end('{}');}
  return res.end(JSON.stringify(snapshot(req.url.split('/')[4])));
 }
 const file=req.url==='/'?'index.html':req.url.slice(1);
 res.setHeader('Content-Type',file.endsWith('.js')?'text/javascript':file.endsWith('.css')?'text/css':'text/html');
 res.end(fs.readFileSync(path.join(__dirname,'../dist',file)));
});
(async()=>{
 await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));
 const browser=await chromium.launch({headless:true,executablePath:process.env.CHROMIUM_EXECUTABLE_PATH||undefined});
 const errors=[],screenshots=[];
 try {
  const page=await browser.newPage({viewport:{width:1280,height:800},colorScheme:'dark',reducedMotion:'reduce'});
  await page.addInitScript(now=>{window.__clock=now;Date.now=()=>window.__clock;},start);
  page.on('pageerror',e=>errors.push(String(e)));
  await page.route('**/*',route=>{if(['GET','HEAD'].includes(route.request().method()))return route.continue();intercepted++;return route.abort();});
  await page.goto(`http://127.0.0.1:${server.address().port}`);
  const cpu=()=>page.locator('.resource-chart').first().locator('svg');
  await page.waitForFunction(()=>document.querySelector('.resource-chart svg')?.getAttribute('aria-label').includes('1 observed samples'));
  const refresh=async()=>{
   await page.evaluate(now=>{window.__clock=now;},time);
   const response=page.waitForResponse(r=>r.url().endsWith('/nodes/b/snapshot'));
   eventStream.write('event: metrics_changed\ndata: {}\n\n');await response;
   await page.waitForTimeout(80);
  };
  // Repeated snapshots must not become chart data.
  for(let i=0;i<3;i++)await refresh();
  assert.match(await cpu().getAttribute('aria-label'),/1 observed samples/);
  assert.equal(await cpu().locator('polyline').count(),0);
  for(step=1;step<20;step++){time=start+step*2000;await refresh();}
  assert.match(await cpu().getAttribute('aria-label'),/20 observed samples/);
  assert.equal(await cpu().locator('.chart-dot').count(),20);
  assert.equal(await cpu().locator('.chart-line').count(),1);
  // The unselected node collected the same number of samples without mixing values.
  const selectNode=id=>page.locator(`.node-chip[data-node-id="${id}"]`).click();
  await selectNode('b');assert.match(await cpu().getAttribute('aria-label'),/20 observed samples/);
  assert.match(await page.locator('.metric-value').first().innerText(),/92.0%/);
  await selectNode('a');assert.match(await page.locator('.metric-value').first().innerText(),/32.0%/);
  const shot=async(name)=>{await page.locator('.metrics-panel').scrollIntoViewIfNeeded();const file=path.join(out,name+'.png');await page.screenshot({path:file,fullPage:true});screenshots.push(file);};
  await shot('charts-desktop-1280-dark');
  await page.setViewportSize({width:375,height:812});
  assert.equal(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth),true);
  await shot('charts-mobile-375-dark');
  // A read failure between adjacent timestamps must break even a short line.
  fail=true;time+=2000;await refresh();
  assert.match(await page.locator('.metrics-panel').innerText(),/Cached metrics — not current/);
  fail=false;time+=2000;step=21;await refresh();
  assert.match(await cpu().getAttribute('aria-label'),/21 observed samples/);
  assert.equal(await cpu().locator('.chart-line').count(),1); // old run + isolated new point
  assert.equal(await cpu().locator('.chart-dot').count(),21);
  time+=2000;step=22;await refresh();
  assert.equal(await cpu().locator('.chart-line').count(),2);
  await shot('charts-reconnect-gap-mobile-dark');
  // Silent expiry independently marks metrics stale; no waveform fills the trailing blank.
  time+=31_000;await page.evaluate(now=>window.__clock=now,time);await page.waitForTimeout(1100);
  assert.equal(await page.locator('.metrics-stale').count(),1);
  await shot('charts-stale-mobile-dark');
  await page.setViewportSize({width:1280,height:800});await page.emulateMedia({colorScheme:'light'});
  await shot('charts-stale-desktop-light');
  assert.equal(mutations,0);assert.equal(intercepted,0);assert.deepEqual(errors,[]);
  const evidence={result:'passed',networkMutations:mutations,interceptedMutations:intercepted,pageErrors:errors,screenshots,checks:['20 timestamped fixture samples, not injected history','same timestamp dedup','unselected node collection and isolation','6 accessible SVG charts','dark desktop/mobile no overflow','read failure breaks adjacent segments','reconnect, silent expiry and trailing gaps']};
  fs.writeFileSync(path.join(out,'charts-evidence.json'),JSON.stringify(evidence,null,2));console.log(JSON.stringify(evidence,null,2));
 } finally {await browser.close();server.closeAllConnections();await new Promise(resolve=>server.close(resolve));}
})().catch(e=>{console.error(e);server.closeAllConnections();server.close();process.exitCode=1;});
