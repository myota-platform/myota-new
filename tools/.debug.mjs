import { chromium } from 'playwright';
import fs from 'node:fs';
import http from 'node:http';
import path from 'node:path';
const dir = path.resolve(process.argv[2]);
const view = process.argv[3];
const types = { '.html': 'text/html', '.js': 'application/javascript', '.css': 'text/css', '.json': 'application/json' };
const server = http.createServer((req, res) => {
  const rel = decodeURIComponent(req.url.split('?')[0]).replace(/^\/+/, '') || 'index.html';
  const file = path.join(dir, rel);
  if (!file.startsWith(dir) || !fs.existsSync(file)) { res.writeHead(404); res.end(); return; }
  res.writeHead(200, { 'content-type': types[path.extname(file)] ?? 'application/octet-stream' });
  fs.createReadStream(file).pipe(res);
});
await new Promise(r => server.listen(0, '127.0.0.1', r));
const port = server.address().port;
const b = await chromium.launch();
const p = await b.newPage({ viewport: { width: 1600, height: 1000 } });
p.on('console', m => console.log('CONSOLE', m.type(), m.text().slice(0, 200)));
p.on('pageerror', e => console.log('PAGEERROR', e.message.slice(0, 200)));
await p.goto(`http://127.0.0.1:${port}/index.html#${view}`, { waitUntil: 'networkidle' });
await p.waitForTimeout(2500);
console.log('--- body text ---');
console.log((await p.textContent('body')).replace(/\s+/g, ' ').slice(0, 400));
console.log('--- svg visibility ---');
console.log(await p.evaluate(() => {
  const svg = document.querySelector('#diagram svg');
  if (!svg) return 'no svg';
  const cs = getComputedStyle(svg);
  const parent = getComputedStyle(svg.parentElement);
  return JSON.stringify({ display: cs.display, visibility: cs.visibility, parentDisplay: parent.display, parentH: svg.parentElement.getBoundingClientRect().height });
}));
await b.close(); server.close();
