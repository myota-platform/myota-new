import { chromium } from 'playwright';
import fs from 'node:fs'; import http from 'node:http'; import path from 'node:path';
const dir = path.resolve(process.argv[2]);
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
const p = await b.newPage();
await p.goto(`http://127.0.0.1:${port}/index.html`, { waitUntil: 'networkidle' });
await p.waitForTimeout(1000);
console.log(await p.evaluate(() => {
  const w = window.structurizr?.workspace;
  if (!w) return 'no workspace';
  const v = w.views || {};
  return JSON.stringify({
    workspaceName: w.name,
    systemContext: (v.systemContextViews || []).map(x => x.key),
    containers: (v.containerViews || []).map(x => x.key),
    dynamic: (v.dynamicViews || []).map(x => x.key),
    deployment: (v.deploymentViews || []).map(x => x.key),
    defaultView: v.configuration?.defaultView,
  });
}));
await b.close(); server.close();
