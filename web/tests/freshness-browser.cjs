const { chromium } = require(process.env.PLAYWRIGHT_MODULE || 'playwright');
const http = require('http');
const fs = require('fs');
const assert = require('assert/strict');
const root = require('path').join(__dirname, '../dist');
let failInventory = false, failB = false, posts = 0, serverPosts = 0, outcomeGets = 0;
const summary = id => ({ node_id: id, name: id, api_version: '1', is_local: id === 'a', status: 'online', stale: false, last_seen: Math.floor(Date.now()/1000), endpoint: null, error: null });
const snapshot = id => ({ ...summary(id), snapshot: { node: id, observed_at: Math.floor(Date.now()/1000), projects: [{ id: 'p', project_name: 'p', compose_file: 'compose.yaml', services: ['svc'], busy: false, operation: null }], environments: [{ node:id, environment:'env', project:'p', service:'svc', version:'installed', model:'model.gguf', requested:null, active:null, versions:['installed'], models:[{id:'m',path:'model.gguf',size:1,files:[]}], inventory_error:null, container:'running', server:'stopped', busy:false, error:null, runner:null, operation:null }], metrics: {status:'available', sampled_at: Math.floor(Date.now()/1000), cpu:{status:'available',usage_percent:37,logical_cores:4},memory:{status:'available',used_bytes:25,total_bytes:100},gpus:{status:'unsupported',devices:[]}} } });
const server = http.createServer((req,res) => {
 if (!['GET','HEAD'].includes(req.method)) { serverPosts++; res.writeHead(405); res.end(); return; }
 if (req.url === '/api/v1/events') { res.writeHead(200, {'Content-Type':'text/event-stream','Cache-Control':'no-cache'}); res.write(': open\n\n'); return; }
 if (req.url.startsWith('/api/')) {
  res.setHeader('Content-Type','application/json');
  if (req.url === '/api/v1/nodes') { if (failInventory) {res.writeHead(503);res.end(JSON.stringify({error:'mock inventory unavailable'}));} else res.end(JSON.stringify({local_node_id:'a',boot_id:'b',revision:1,nodes:['a','b'].map(summary)})); return; }
  if (/\/requests\//.test(req.url)) {assert.ok(req.url.startsWith('/api/v1/nodes/a/requests/'));outcomeGets++;res.end(JSON.stringify({operation:null}));return;}
  const id = req.url.split('/')[4];
  if (id === 'b' && failB) {res.writeHead(503);res.end(JSON.stringify({error:'mock b snapshot unavailable'}));return;}
  res.end(JSON.stringify(snapshot(id))); return;
 }
 const file = req.url === '/' ? 'index.html' : req.url.slice(1);
 res.setHeader('Content-Type', file.endsWith('.js')?'text/javascript':file.endsWith('.css')?'text/css':'text/html');
 res.end(fs.readFileSync(root+'/'+file));
});
(async()=> {
 await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));
 const browser = await chromium.launch({executablePath:process.env.CHROMIUM_EXECUTABLE_PATH || undefined,headless:true});
 try {
  const context = await browser.newContext();
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', e=>errors.push(String(e)));
  // Every mutation is intercepted before any network request; only mock responses.
  await page.route('**/*', route => {
   if (['GET','HEAD'].includes(route.request().method())) return route.continue();
   posts++;
   return route.fulfill({status:504,contentType:'application/json',body:JSON.stringify({error:'mock uncertain',code:'peer_timeout_uncertain'})});
  });
  await page.clock.install();
  await page.goto(`http://127.0.0.1:${server.address().port}`);
  const commands = page.locator('.node-card button');
  await page.waitForFunction(()=>document.querySelectorAll('.node-card button:not(:disabled)').length===6);
  assert.match(await page.locator('.topbar').innerText(),/SSE connected/);
  const initialValues = await page.locator('[role=meter]').evaluateAll(es=>es.map(e=>e.getAttribute('aria-valuenow')));
  assert.ok(await page.locator('.resource-chart svg[role=img]').count()>0,'accessible resource charts present');
  // Actual isolated browser offline test, SSE may still look connected.
  await context.setOffline(true);
  await page.getByRole('button',{name:'Refresh status',exact:true}).click();
  await page.waitForFunction(()=>document.body.innerText.includes('STALE — commands disabled'));
  assert.equal(await commands.count(),6);
  assert.equal(await page.locator('.node-card button:not(:disabled)').count(),0);
  assert.deepEqual(await page.locator('[role=meter]').evaluateAll(es=>es.map(e=>e.getAttribute('aria-valuenow'))),initialValues);
  assert.equal(await page.locator('[role=meter]').evaluateAll(es=>es.every(e=>e.getAttribute('aria-label').includes('cached, stale'))),true);
  // Bypass disabled presentation to prove the actual handler rejects stale commands.
  await page.locator('.node-card button').first().evaluate(e=>{e.disabled=false;e.click();});
  await page.waitForTimeout(100);
  assert.equal(posts,0);
  await context.setOffline(false);
  await page.getByRole('button',{name:'Refresh status',exact:true}).click();
  await page.waitForFunction(()=>document.querySelectorAll('.node-card button:not(:disabled)').length===6);
  assert.equal(posts,0);
  // Snapshot-only failure: a remains actionable, b retains data and blocks.
  failB = true;
  await page.getByRole('button',{name:'Refresh status',exact:true}).click();
  await page.waitForFunction(()=>document.querySelector('.node-chip[data-node-id="b"] .node-indicator-unverified') !== null);
  const cachedChip = page.locator('.node-chip[data-node-id="b"]');
  assert.equal(await cachedChip.locator('.fleet-server-ready').count(), 0);
  assert.match(await cachedChip.locator('.fleet-environment').first().innerText(), /Container: .*\(cached\).*llama.cpp server: .*\(cached\).*Model: .*\(cached\).*Context \(launch\): .*\(cached\)/s);
  assert.equal(await page.locator('.node-card button:not(:disabled)').count(),6);
  await page.locator('.node-chip[data-node-id="b"]').click();
  await page.waitForFunction(()=>document.body.innerText.includes('mock b snapshot unavailable'));
  assert.equal(await page.locator('.node-card button:not(:disabled)').count(),0);
  failB = false;
  await page.getByRole('button',{name:'Refresh status',exact:true}).click();
  await page.waitForFunction(()=>document.querySelectorAll('.node-card button:not(:disabled)').length===6);
  await page.locator('.node-chip[data-node-id="a"]').click();
  // Create only a mock uncertain outcome, then fail inventory. Status recovery
  // must not erase original request tracking or auto-replay the mock command.
  await commands.first().click();
  await page.getByRole('button',{name:'Check outcome',exact:true}).waitFor();
  assert.equal(posts,1);
  const requestId = await page.locator('.submission-banner code').first().innerText();
  failInventory = true;
  await page.getByRole('button',{name:'Refresh status',exact:true}).click();
  await page.waitForFunction(()=>document.body.innerText.includes('mock inventory unavailable'));
  await page.locator('.node-chip[data-node-id="b"]').click();
  await page.getByRole('button',{name:'Check outcome',exact:true}).click();
  await page.waitForFunction(()=>!document.body.innerText.includes('Outcome uncertain — do not re-send'));
  assert.equal(outcomeGets,1);
  assert.equal(await page.locator('.submission-banner code').first().textContent(),requestId);
  assert.equal(posts,1);
  failInventory = false;
  await page.getByRole('button',{name:'Refresh status',exact:true}).click();
  await page.waitForFunction(()=>document.querySelectorAll('.node-card button:not(:disabled)').length===6);
  // Advance only the browser clock. No transport event can extend observation age.
  await page.clock.setSystemTime(new Date(Date.now()+31_000));
  await page.clock.runFor(1000);
  assert.equal(await page.locator('.node-card button:not(:disabled)').count(),0);
  assert.match(await page.locator('.topbar').innerText(),/SSE connected/);
  await page.locator('.node-card button').first().evaluate(e=>{e.disabled=false;e.click();});
  await page.waitForTimeout(50);
  assert.equal(posts,1);
  assert.equal(serverPosts,0);
  assert.deepEqual(errors,[]);
  const evidence = {result:'passed',initialValues,interceptedMockMutations:posts,networkMutations:serverPosts,outcomeGets,requestId,pageErrors:errors,checks:['offline cached values and meters','handler stale rejection','read-only recovery','partial snapshot failure','stale outcome check preserves request ID','no command replay','silent expiry with connected transport']};
  fs.writeFileSync(require('path').join(require('os').tmpdir(),'localbyte-freshness-browser-evidence.json'),JSON.stringify(evidence,null,2));
  console.log(JSON.stringify(evidence,null,2));
  await context.close();
 } finally { await browser.close(); server.closeAllConnections(); await new Promise(resolve=>server.close(resolve)); }
})().catch(e=>{console.error(e);server.closeAllConnections();server.close();process.exitCode=1;});
