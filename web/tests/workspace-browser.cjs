// Isolated UI regression. No production URL; every mutation intercepted before network.
const { chromium } = require(process.env.PLAYWRIGHT_MODULE || 'playwright');
const http = require('http');
const fs = require('fs');
const path = require('path');
const assert = require('assert/strict');
const root = path.join(__dirname, '../dist');
const evidenceDir = process.env.UX_EVIDENCE_DIR || '/tmp/localbyte-redesign/evidence';
fs.mkdirSync(evidenceDir, { recursive: true });
let networkMutations = 0;
const longModel = 'models/' + 'Long-model-name-with-full-weights-'.repeat(5) + 'Q4_K_M.gguf';
const summary = id => ({ node_id: id, name: {a:'tuf-env',b:'ms7996-env',c:'rog-env'}[id], api_version:'1',is_local:id==='a',status:'online',stale:false,last_seen:Math.floor(Date.now()/1000),endpoint:null,error:null });
function snapshot(id) {
 const model = {id:'m',path:longModel,size:10,files:['weights.gguf']};
 const env = (name, project, service, server) => ({ node:id,environment:name,project,service,version:'installed',model:longModel,requested:null,active:server==='ready'?{version:'installed',model:'m'}:null,versions:['installed','fast'],models:[model,{id:'mmproj',path:'mmproj-F16.gguf',files:['mmproj-F16.gguf'],size:1}],inventory_error:null,container:'running',server,busy:false,error:name==='secondary'?'Current secondary observation error':null,runner:server==='ready'?{pid:42,generation:1,diagnostics:'',launch:{model:'m',version:'installed',args:['--ctx-size','129024']}}:null,operation:null });
 return {...summary(id), snapshot:{node:id,observed_at:Math.floor(Date.now()/1000),projects:[{id:'llama',project_name:'compose-llama',compose_file:'/workspace/compose.yaml',services:['svc','other-svc'],busy:false,operation:{id:'old',action:'project/llama/*/stop',state:'failed',error:'Historical stop failed'}},{id:'tools',project_name:'compose-tools',compose_file:'tools.yaml',services:['tools-svc'],busy:false,operation:{id:'working',action:'project/tools/*/start',state:'running',error:null}}],environments:[env('primary','llama','svc',id==='a'?'ready':id==='b'?'stopped':'unknown'),env('secondary','llama','other-svc','stopped')],metrics:{status:'available',sampled_at:Math.floor(Date.now()/1000),cpu:{status:'available',usage_percent:37,logical_cores:16},memory:{status:'available',used_bytes:8*1024**3,total_bytes:32*1024**3},gpus:{status:'available',devices:[0,1].map(index=>({index,uuid:'GPU-'+index+'-unique',name:'Example GPU '+index,status:'available',utilization_percent:index?75:0,vram_used_bytes:6*1024**3,vram_total_bytes:8*1024**3,error:null}))}}}};
}
const server = http.createServer((req,res)=>{
 if (!['GET','HEAD'].includes(req.method)) {networkMutations++;res.writeHead(405);res.end();return;}
 if(req.url==='/api/v1/events'){res.writeHead(200,{'Content-Type':'text/event-stream'});res.write(': connected\n\n');return;}
 if(req.url.startsWith('/api/')){
  res.setHeader('Content-Type','application/json');
  if(req.url==='/api/v1/nodes')res.end(JSON.stringify({local_node_id:'a',nodes:['a','b','c'].map(summary),boot_id:'b',revision:1}));
  else res.end(JSON.stringify(snapshot(req.url.split('/')[4])));
  return;
 }
 const file=req.url==='/'?'index.html':req.url.slice(1);
 res.setHeader('Content-Type',file.endsWith('.js')?'text/javascript':file.endsWith('.css')?'text/css':'text/html');
 res.end(fs.readFileSync(path.join(root,file)));
});
(async()=>{
 await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));
 const browser=await chromium.launch({headless:true,executablePath:process.env.CHROMIUM_EXECUTABLE_PATH||undefined});
 const errors=[], intercepted=[], screenshots=[], contrast=[];
 try {
  let releaseMutation;
  const context=await browser.newContext({viewport:{width:1280,height:800}});
  const page=await context.newPage();
  page.on('pageerror',e=>errors.push(String(e)));
  await page.route('**/*',async route=>{
   if(['GET','HEAD'].includes(route.request().method())) return route.continue();
   intercepted.push({url:route.request().url(),body:route.request().postData()});
   await new Promise(resolve=>{releaseMutation=resolve;});
   return route.fulfill({status:504,contentType:'application/json',body:JSON.stringify({error:'mock uncertain',code:'peer_timeout_uncertain'})});
  });
  await page.goto(`http://127.0.0.1:${server.address().port}`);
  await page.locator('.running-now strong').filter({hasText:'llama.cpp: ready'}).first().waitFor();
  const selectNode=id=>page.locator(`.node-chip[data-node-id="${id}"]`).click();
  assert.equal(await page.getByRole('combobox',{name:'Choose node (navigation only)'}).count(),0);
  assert.equal(await page.locator('.node-chip .node-indicator-online[aria-label="Node reachable — verified"]').count(),3);
  assert.doesNotMatch(await page.locator('.node-summary-bar').innerText(), /Node reachable|observed \d/);
  const indicatorBox = await page.locator('.node-chip .node-indicator').first().boundingBox();
  const chipBox = await page.locator('.node-chip').first().boundingBox();
  assert.ok(indicatorBox.x > chipBox.x + chipBox.width / 2 && indicatorBox.y < chipBox.y + 35, 'Status indicator is in the top-right corner');
  const fleetReady = page.locator('.node-chip[data-node-id="a"] .fleet-environment').first();
  assert.match(await fleetReady.locator('.fleet-server-ready').innerText(), /⚙\s*llama\.cpp: ready/);
  assert.equal(await fleetReady.locator('.fleet-model').getAttribute('title'), 'Loaded model: '+longModel);
  assert.equal(await fleetReady.locator('.fleet-preset').getAttribute('title'), 'Confirmed preset: installed');
  assert.equal(await fleetReady.locator('.fleet-model .fleet-glyph').innerText(), '✓');
  assert.equal(await fleetReady.locator('.fleet-preset .fleet-glyph').innerText(), '✓');
  assert.match(await fleetReady.innerText(), /Container: running/);
  assert.equal(await fleetReady.locator('svg.docker-icon').count(), 1);
  assert.equal(await fleetReady.locator(':scope > .fleet-row-active').count(), 4);
  const stoppedFleet = page.locator('.node-chip[data-node-id="b"] .fleet-environment').first();
  assert.equal(await stoppedFleet.locator(':scope > .fleet-row-active').count(), 1, 'Only the running container is green when inference is stopped');
  assert.doesNotMatch(await page.locator('.fleet').innerText(), /Fleet overview|Environment:|Context \(launch\)/);
  assert.equal(await page.locator('.fleet-overview summary').count(), 0);
  assert.equal(await page.locator('.node-chip[data-node-id="a"] strong').innerText(), 'tuf-env');
  assert.equal(await page.locator('.node-chip[data-node-id="a"] .node-role').innerText(), 'Local');
  assert.equal(await page.locator('.node-chip .fleet-environment').count(), 6);
  assert.equal(await page.locator('.node-chip[data-node-id="b"] .fleet-model').first().getAttribute('title'), 'Loaded model: None');
  assert.equal(await page.locator('.node-chip[data-node-id="b"] .fleet-model .fleet-glyph').first().innerText(), '—');
  const stateBox = await fleetReady.locator('.fleet-server-state').boundingBox();
  const modelBox = await fleetReady.locator('.fleet-model').boundingBox();
  assert.ok(modelBox.y >= stateBox.y + stateBox.height, 'Fleet model appears on a separate line');
  const primary=()=>page.locator('.env-card').first();
  const shot=async name=>{const file=path.join(evidenceDir,name+'.png');await page.screenshot({path:file,fullPage:false});screenshots.push(file);};
  const contrastAudit=async scheme=>{
   const ratios=await page.evaluate(()=>{
    const ctx=document.createElement('canvas').getContext('2d');
    const rgba=color=>{ctx.clearRect(0,0,1,1);ctx.fillStyle=color;ctx.fillRect(0,0,1,1);return [...ctx.getImageData(0,0,1,1).data].map((v,i)=>i===3?v/255:v);};
    const blend=(fg,bg)=>fg.slice(0,3).map((v,i)=>v*fg[3]+bg[i]*(1-fg[3]));
    const luminance=rgb=>rgb.map(v=>v/255).map(v=>v<=0.04045?v/12.92:((v+0.055)/1.055)**2.4).reduce((s,v,i)=>s+v*[0.2126,0.7152,0.0722][i],0);
    return ['.badge-online','.running-now','.active-model','.hint','[role=alert]'].map(selector=>{
     const el=[...document.querySelectorAll(selector)].find(e=>e.getBoundingClientRect().height>0);
     if(!el)return null;
     const chain=[];for(let e=el;e;e=e.parentElement)chain.unshift(e);
     let bg=rgba('Canvas').slice(0,3),opacity=1;
     for(const e of chain){const style=getComputedStyle(e);bg=blend(rgba(style.backgroundColor),bg);opacity*=Number(style.opacity);}
     const fg=rgba(getComputedStyle(el).color);fg[3]*=opacity;
     const a=luminance(blend(fg,bg)),b=luminance(bg);
     return {selector,ratio:(Math.max(a,b)+0.05)/(Math.min(a,b)+0.05)};
    }).filter(Boolean);
   });
   assert.ok(ratios.every(r=>r.ratio>=4.5),JSON.stringify({scheme,ratios}));contrast.push({scheme,ratios});
  };
  const noOverflow=async()=>assert.equal(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth),true);
  const currentAboveFold=async()=>{
   for(const selector of ['.running-now strong','.running-now .active-model','.running-now .node-meta']){
    const box=await page.locator(selector).first().boundingBox();assert.ok(box.y>=0&&box.y+box.height<=page.viewportSize().height,`${selector} must be in first viewport: ${JSON.stringify(box)}`);
   }
  };
  assert.match(await page.locator('.node-status-line').innerText(), /^Local - Node reachable - observed /);
  assert.doesNotMatch(await page.locator('.node-status-line').innerText(), /dashboard host|remote host/);
  const nodeTitleBox = await page.locator('.node-header h2').boundingBox();
  const nodeStatusBox = await page.locator('.node-status-line').boundingBox();
  assert.ok(nodeStatusBox.x > nodeTitleBox.x && Math.abs(nodeStatusBox.y - nodeTitleBox.y) < 20, 'Node status is top-right beside the title');
  assert.equal(await page.locator('.running-now strong').first().innerText(), 'llama.cpp: ready');
  assert.equal(await page.locator('.running-now .node-meta').first().innerText(), 'installed');
  assert.doesNotMatch(await page.locator('.running-now').first().innerText(), /Container running|Preset /);
  assert.equal(await page.getByRole('button',{name:'Refresh status',exact:true}).count(),0);
  assert.equal(await page.locator('.node-header details').count(),0);
  assert.equal(await page.locator('.node-card').evaluate(el=>el.lastElementChild.matches('.node-details')),true);
  assert.doesNotMatch(await page.locator('.env-card').first().innerText(), /Inference server ·|Target:/);
  assert.equal(await page.locator('.env-card').count(),2,'all configured environments preserved');
  assert.equal(await page.locator('.project-card').count(),2,'projects without environments preserved');
  assert.equal(await page.getByRole('button',{name:'Stop all project containers'}).count(),0,'broad controls hidden by default');
  assert.equal(await page.getByRole('button',{name:'Stop service container',exact:true}).count(),0);
  assert.equal(await page.getByText('Current secondary observation error',{exact:false}).isVisible(),true);
  assert.equal(await page.getByText('In progress: project/tools/*/start — running',{exact:false}).isVisible(),true);
  assert.equal(await page.getByText('Historical stop failed',{exact:false}).isVisible(),false);
  assert.equal(await page.getByText('UUID GPU-0-unique',{exact:false}).isVisible(),false);
  assert.equal(await page.locator('[role=meter]').count(),6);
  assert.equal(await page.locator('.resource-chart svg[role=img]').count(),6);
  assert.match(await page.locator('.metrics-legend').textContent(), /Compute busy/);
  assert.match(await page.locator('.refresh-row').innerText(), /Verified \d+s ago/);
  assert.equal(await page.locator('.connection-status > .badge').innerText(), 'SSE connected');
  const connectionBox = await page.locator('.connection-status > .badge').boundingBox();
  const verifiedBox = await page.locator('.connection-status .refresh-row p').boundingBox();
  assert.ok(verifiedBox.y >= connectionBox.y + connectionBox.height, 'Verification age is below SSE status');
  assert.doesNotMatch(await page.locator('.refresh-row').innerText(), /Inventory verified|Last successful inventory read/);
  assert.doesNotMatch(await page.locator('.metrics-panel').innerText(), /Collection begins|Dots = measured|Memory: solid/);
  await currentAboveFold();await noOverflow();await contrastAudit('light');await shot('desktop-1280-light');
  // First keyboard destination is the skip link, not a mutation.
  await page.keyboard.press('Tab');assert.equal(await page.locator(':focus').innerText(),'Skip to selected inference workspace');
  await shot('desktop-keyboard');await page.keyboard.press('Enter');
  assert.equal(await page.locator(':focus').getAttribute('id'),'workspace');
  await page.evaluate(()=>scrollTo(0,0));
  // Real keyboard activation of a fleet button. No launch requests.
  const bButton=page.getByRole('button',{name:/ms7996-env Peer/});
  await bButton.focus();await page.keyboard.press('Enter');
  assert.equal(await bButton.getAttribute('aria-pressed'),'true');
  await primary().getByRole('button',{name:'Start inference',exact:true}).waitFor();
  await primary().getByRole('combobox',{name:'Runtime preset',exact:true}).selectOption('fast');
  await primary().getByRole('combobox',{name:'Model',exact:true}).selectOption('mmproj');
  assert.equal(intercepted.length,0);
  await selectNode('c');
  await primary().getByRole('button',{name:'Start / switch inference — state unknown'}).waitFor();
  assert.equal(await primary().getByRole('combobox',{name:'Runtime preset',exact:true}).inputValue(),'installed');
  await selectNode('b');
  assert.equal(await page.locator('.env-card').nth(1).getByRole('combobox',{name:'Model',exact:true}).inputValue(),'m','a second environment keeps its independent draft');
  assert.equal(await primary().getByRole('combobox',{name:'Runtime preset',exact:true}).inputValue(),'fast');
  assert.equal(await primary().getByRole('combobox',{name:'Model',exact:true}).inputValue(),'mmproj');
  await selectNode('a');
  await primary().getByRole('button',{name:'Restart inference',exact:true}).waitFor();
  await primary().getByRole('combobox',{name:'Runtime preset',exact:true}).selectOption('fast');
  await primary().getByRole('button',{name:'Switch model',exact:true}).waitFor();
  // Scoped broad-stop review: cancel must send nothing.
  await page.getByText('Project-wide controls · llama · ALL SERVICES',{exact:true}).click();
  assert.match(await page.locator('.project-card').first().innerText(),/2 configured service\(s\), not a complete Compose inventory/);
  let dialogText='';
  page.once('dialog',async dialog=>{dialogText=dialog.message();await dialog.dismiss();});
  await page.getByRole('button',{name:'Stop all project containers',exact:true}).click();
  assert.match(dialogText,/ALL Compose services.*project llama.*tuf-env \(Local\).*a/);
  assert.equal(intercepted.length,0);
  await page.getByText('Project-wide controls · llama · ALL SERVICES',{exact:true}).click();
  // Mobile reload exposes fleet navigation; selected inference remains easy to reach.
  await page.setViewportSize({width:375,height:812});await page.reload();
  await page.locator('.running-now strong').filter({hasText:'llama.cpp: ready'}).first().waitFor();
  await currentAboveFold();await noOverflow();await shot('mobile-375-light');
  const modelSelect = primary().getByRole('combobox',{name:'Model',exact:true});
  assert.equal(await modelSelect.getAttribute('title'), longModel);
  assert.equal(await primary().locator('.selected-model').count(), 0);
  assert.doesNotMatch(await primary().innerText(), /Launch configuration|Selected for next launch|Selected model:|Changing fields sends no command/);
  for(const selector of ['button:visible','select:visible','summary:visible']){
   const boxes=await page.locator(selector).evaluateAll(es=>es.map(e=>({tag:e.tagName,h:e.getBoundingClientRect().height})));
   assert.ok(boxes.every(b=>b.h>=44),JSON.stringify(boxes));
  }
  await page.emulateMedia({colorScheme:'dark'});await shot('mobile-375-dark');await noOverflow();
  await page.setViewportSize({width:1280,height:800});await page.reload();await page.locator('.running-now strong').filter({hasText:'llama.cpp: ready'}).first().waitFor();
  await currentAboveFold();await contrastAudit('dark');await shot('desktop-1280-dark');
  // 200% equivalent layout viewport and forced-colors smoke (not full accessibility certification).
  await page.setViewportSize({width:640,height:400});await noOverflow();await shot('desktop-200pct-layout');
  await page.emulateMedia({forcedColors:'active'});await noOverflow();await shot('forced-colors');
  await page.emulateMedia({forcedColors:'none'});
  // Pending/uncertain submission remains bound to original node after UI navigation.
  await selectNode('a');
  await primary().getByRole('button',{name:'Restart inference',exact:true}).click();
  await page.getByRole('heading',{name:'Submitting request…'}).waitFor();
  await selectNode('b');
  assert.match(await page.locator('.submission-banner').innerText(),/on node a/);
  assert.equal(await page.locator('.env-card button:not(:disabled)').count(),0);
  await page.waitForFunction(()=>document.querySelector('.submission-banner')?.textContent.includes('Submitting'));
  assert.equal(typeof releaseMutation,'function');releaseMutation();
  await page.getByRole('button',{name:'Check outcome',exact:true}).waitFor();
  assert.match(await page.locator('.submission-banner').innerText(),/on node a/);
  assert.equal(await page.locator('.env-card button:not(:disabled)').count(),0);
  assert.equal(intercepted.length,1);
  assert.match(intercepted[0].url,/\/nodes\/a\/environments\/primary\/start$/);
  const body=JSON.parse(intercepted[0].body);
  assert.equal(body.version,'installed');assert.equal(body.model,'m');assert.ok(body.request_id);
  assert.equal(networkMutations,0);assert.deepEqual(errors,[]);
  const evidence={result:'passed',networkMutations,interceptedMockMutations:intercepted.length,pageErrors:errors,screenshots,contrast,checks:['first viewport ready/model desktop and mobile','all projects/environments preserved','no horizontal overflow','keyboard skip and fleet activation','drafts scoped to node/environment; zero selector mutations','state-appropriate labels','advanced broad scope hidden; confirmation cancellation','errors/progress visible; terminal history secondary','2 GPUs and 6 semantic meters','touch target heights','dark and forced colors smoke','200% equivalent layout width','uncertain operation bound to original node; global command block']};
  fs.writeFileSync(path.join(evidenceDir,'workspace-evidence.json'),JSON.stringify(evidence,null,2));console.log(JSON.stringify(evidence,null,2));
  await context.close();
 } finally {await browser.close();server.closeAllConnections();await new Promise(resolve=>server.close(resolve));}
})().catch(error=>{console.error(error);server.closeAllConnections();server.close();process.exitCode=1;});
