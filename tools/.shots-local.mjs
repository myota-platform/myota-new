import { chromium } from 'playwright';
import fs from 'node:fs';
import http from 'node:http';
import path from 'node:path';

const dir = path.resolve(process.argv[2]);
const views = process.argv.slice(3);
const types = { '.html': 'text/html', '.js': 'application/javascript', '.css': 'text/css', '.json': 'application/json' };

const server = http.createServer((req, res) => {
  const rel = decodeURIComponent(req.url.split('?')[0]).replace(/^\/+/, '') || 'index.html';
  const file = path.join(dir, rel);
  if (!file.startsWith(dir) || !fs.existsSync(file) || fs.statSync(file).isDirectory()) {
    res.writeHead(404); res.end(); return;
  }
  res.writeHead(200, { 'content-type': types[path.extname(file)] ?? 'application/octet-stream' });
  fs.createReadStream(file).pipe(res);
});
await new Promise(r => server.listen(0, '127.0.0.1', r));
const port = server.address().port;
fs.mkdirSync('/tmp/shots', { recursive: true });

const b = await chromium.launch();
const ctx = await b.newContext({ viewport: { width: 1600, height: 1000 } });
const p = await ctx.newPage();

async function dismissModal() {
  const close = p.getByRole('button', { name: /^close$/i });
  if (await close.count()) await close.first().click({ timeout: 2000 }).catch(() => {});
}

for (const view of views) {
  await p.goto('about:blank');
  await p.goto(`http://127.0.0.1:${port}/index.html#${view}`, { waitUntil: 'networkidle' });
  await dismissModal();
  await p.waitForSelector('#diagram svg', { state: 'visible', timeout: 20000 });
  await p.waitForTimeout(1200);
  await p.screenshot({ path: `/tmp/shots/local-${view}.png` });
  const title = await p.evaluate(() => (document.querySelector('#diagram-title, h2, .diagram-title')?.textContent ?? '').trim().slice(0, 60));
  console.log('shot', view, '|', title);
}
await b.close();
server.close();
