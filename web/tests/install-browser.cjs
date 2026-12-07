// Isolated browser/download fixture. No production URL or mutation requests.
const { chromium } = require(process.env.PLAYWRIGHT_MODULE || 'playwright');
const http = require('http');
const fs = require('fs');
const path = require('path');
const assert = require('assert/strict');
let mode = 'available', metadataReads = 0, mutations = 0;
const server = http.createServer((req, res) => {
  if (!['GET', 'HEAD'].includes(req.method)) { mutations++; res.writeHead(405); res.end(); return; }
  if (req.url === '/api/v1/events') { res.writeHead(200, {'Content-Type':'text/event-stream'}); res.write(': fixture\n\n'); return; }
  if (req.url === '/api/v1/distribution') {
    metadataReads++;
    res.setHeader('Content-Type', 'application/json');
    if (mode === 'error') { res.writeHead(503); res.end(JSON.stringify({error:'fixture unavailable'})); return; }
    res.end(JSON.stringify({available:mode === 'available', compatibility:'Linux x86_64/glibc',reason:mode === 'mismatch' ? 'Archive daemon does not match the running executable' : null,filename:'localbyte.tar.gz',sha256:'a'.repeat(64),daemon_sha256:'b'.repeat(64),size:123,platform:'glibc runtime fixture'})); return;
  }
  if (req.url === '/api/v1/distribution/localbyte.tar.gz') { res.writeHead(200, {'Content-Type':'application/gzip','Content-Disposition':'attachment; filename="localbyte.tar.gz"'}); res.end('isolated download fixture'); return; }
  if (req.url === '/api/v1/nodes') { res.setHeader('Content-Type','application/json'); res.end(JSON.stringify({local_node_id:'fixture',nodes:[],boot_id:'b',revision:1})); return; }
  const name = {'/':'index.html','/app.js':'app.js','/style.css':'style.css'}[req.url];
  if (!name) { res.writeHead(404); res.end(); return; }
  res.setHeader('Content-Type',name.endsWith('.js')?'text/javascript':name.endsWith('.css')?'text/css':'text/html');
  res.end(fs.readFileSync(path.join(__dirname,'../dist',name)));
});
(async () => {
  await new Promise(resolve => server.listen(0,'127.0.0.1',resolve));
  const browser = await chromium.launch({headless:true,executablePath:process.env.CHROMIUM_EXECUTABLE_PATH || undefined});
  const errors = []; let interceptedMutations = 0;
  try {
    const page = await browser.newPage({viewport:{width:375,height:812}});
    page.on('pageerror', e => errors.push(String(e)));
    await page.route('**/*', route => { if (['GET', 'HEAD'].includes(route.request().method())) return route.continue(); interceptedMutations++; return route.abort(); });
    await page.addInitScript(() => {
      window.__copied = [];
      Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { writeText: async text => { window.__copied.push(text); } } });
    });
    await page.goto(`http://127.0.0.1:${server.address().port}/`);
    const summary = page.locator('.install-panel > summary');
    await summary.waitFor();
    assert.equal(metadataReads, 0, 'No download work until requested');
    await summary.focus(); await page.keyboard.press('Enter');
    const download = page.getByRole('link',{name:'Download Localbyte release (.tar.gz)'});
    await download.waitFor();
    assert.match(await page.getByRole('region',{name:'Manual workstation installation'}).innerText(), /Linux x86_64\/glibc.*Other platforms/s);
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true, 'No mobile overflow');
    const automatic = page.getByRole('region', { name: 'Automated install command', exact: true });
    await automatic.getByRole('button').click();
    await automatic.getByRole('status').filter({ hasText: 'Copied' }).waitFor();
    assert.equal(await page.evaluate(() => window.__copied.at(-1)), await automatic.locator('pre code').textContent());
    assert.match(await automatic.locator('pre').innerText(), /\/install\.sh/);
    await page.getByText('Manual Step-by-Step Installation', { exact: true }).click();
    const steps = page.locator('.manual-install-steps .install-command-section');
    assert.equal(await steps.count(), 5);
    for (let i = 0; i < 5; i++) {
      const step = steps.nth(i);
      await step.getByRole('button').click();
      await step.getByRole('status').filter({ hasText: 'Copied' }).waitFor();
      assert.equal(await page.evaluate(() => window.__copied.at(-1)), await step.locator('pre code').textContent());
    }
    assert.match(await steps.first().locator('pre').innerText(), new RegExp(`http://127.0.0.1:${server.address().port}/api/v1/distribution/localbyte.tar.gz`));
    // Plain-HTTP LAN / rejected clipboard API fallback, without touching the real clipboard.
    await page.evaluate(() => {
      navigator.clipboard.writeText = async () => { throw new Error('insecure context'); };
      document.execCommand = command => { if (command !== 'copy') return false; window.__fallbackCopy = document.activeElement.value; return true; };
    });
    await steps.first().getByRole('button').click();
    assert.equal(await page.evaluate(() => window.__fallbackCopy), await steps.first().locator('pre code').textContent());
    assert.equal(await page.locator('textarea').count(), 0);
    await page.evaluate(() => { document.execCommand = () => false; });
    await steps.nth(1).getByRole('button').click();
    await steps.nth(1).getByRole('status').filter({ hasText: 'Select and copy' }).waitFor();
    const event = page.waitForEvent('download'); await download.click();
    assert.equal((await event).suggestedFilename(), 'localbyte.tar.gz');
    await summary.click(); mode = 'mismatch'; await summary.click();
    await page.getByRole('status').filter({hasText:'Archive daemon does not match'}).waitFor();
    assert.equal(await download.count(),0);
    await summary.click(); mode = 'error'; await summary.click();
    await page.getByRole('status').filter({hasText:'Download unavailable:'}).waitFor();
    assert.equal(await download.count(),0);
    assert.equal(mutations,0); assert.equal(interceptedMutations,0); assert.deepEqual(errors,[]);
    await page.keyboard.press('Escape');
    assert.equal(await page.locator('.install-panel').getAttribute('open'), null);
    assert.equal(await page.locator(':focus').getAttribute('title'), 'Install on another workstation');
    console.log('Install browser: keyboard entry, compatibility, mobile layout, download filename, mismatch and read failure pass; no mutations.');
  } finally { await browser.close(); server.closeAllConnections(); await new Promise(resolve => server.close(resolve)); }
})().catch(error => { console.error(error); process.exitCode = 1; });
