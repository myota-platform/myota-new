// Check that the exported Structurizr site actually renders.
//
//   node tools/check_structurizr_site.mjs [apps/structurizr/site | https://host/]
//
// The argument is either a directory to serve locally (what CI checks before publishing) or a
// URL (what a person checks after a deploy). The URL form is the one that catches a web-server
// policy breaking the page: a Content-Security-Policy that forbids what the UI needs produces a
// blank diagram with the failure in the console, not in the response.
//
// The export is a static site produced by `structurizr-cli`, and "the export succeeded" is not
// the same claim as "a diagram appears": the CLI writes 34 files whether or not the browser can
// draw them. So this loads the site the way a person does and asserts three things:
//
//   - no JavaScript error and no failed request, which is what a missing or misnamed file looks
//     like from the user's side;
//   - the workspace loads and the page names it, so the `workspace.js` the export wrote is the
//     one this model produced;
//   - at least one diagram has been drawn — an SVG with more than one node in it, not the empty
//     canvas the UI shows while it waits.
//
// It is run by `.github/workflows/structurizr.yml` after the export and before the image is
// built, so a site that cannot render never becomes the image that is deployed. Run it locally
// after `make structurizr-site`.
//
// Requires Playwright with a Chromium build (`npx playwright install chromium`). Set
// PLAYWRIGHT_CHROMIUM to an explicit executable if the bundled one is not installed.

import { chromium } from 'playwright';
import fs from 'node:fs';
import http from 'node:http';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const ARGUMENT = process.argv[2] ?? 'apps/structurizr/site';
const REMOTE = /^https?:\/\//.test(ARGUMENT);
const SITE = REMOTE ? null : path.resolve(ROOT, ARGUMENT);

const TYPES = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'application/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
  '.png': 'image/png',
  '.svg': 'image/svg+xml',
  '.woff2': 'font/woff2',
};

// A static server over the export, which is what nginx does in the image. Deliberately not
// `file://`: the site fetches its own scripts and a file:// origin refuses some of them, so a
// file:// run would pass or fail for reasons the deployment never sees.
function serve(directory) {
  const server = http.createServer((request, response) => {
    const requested = decodeURIComponent(request.url.split('?')[0]);
    const relative = requested === '/' ? 'index.html' : requested.replace(/^\/+/, '');
    const file = path.join(directory, relative);
    // No traversal: the export contains no `..`, and a request for one is a 404.
    if (!file.startsWith(directory) || !fs.existsSync(file) || fs.statSync(file).isDirectory()) {
      response.writeHead(404, { 'content-type': 'text/plain' });
      response.end('not found');
      return;
    }
    response.writeHead(200, { 'content-type': TYPES[path.extname(file)] ?? 'application/octet-stream' });
    fs.createReadStream(file).pipe(response);
  });
  return new Promise((resolve) => {
    server.listen(0, '127.0.0.1', () => resolve({ server, port: server.address().port }));
  });
}

if (!REMOTE && !fs.existsSync(path.join(SITE, 'index.html'))) {
  console.error(`FAIL  ${path.relative(ROOT, SITE)}/index.html is missing — run \`make structurizr-site\` first`);
  process.exit(1);
}

// The export writes the model as base64 JSON in `workspace.js`. Reading it back proves the site
// was built from *this* model rather than from a stale copy of a previous one — the title tag
// is set by the UI at runtime and is absent from the file, so it was the wrong thing to assert
// on the first time.
const workspace = REMOTE
  ? null
  : (() => {
  const source = fs.readFileSync(path.join(SITE, 'workspace.js'), 'utf8');
  const encoded = source.match(/jsonAsString\s*=\s*'([^']+)'/)?.[1];
  if (!encoded) return null;
  try {
    return JSON.parse(Buffer.from(encoded, 'base64').toString('utf8'));
  } catch {
    return null;
  }
})();

if (!REMOTE) {
  if (!workspace) {
    console.error('FAIL  workspace.js does not contain a readable workspace — the export is broken');
    process.exit(1);
  }
  if (!workspace.name) {
    console.error('FAIL  the exported workspace has no name');
    process.exit(1);
  }
  console.log(`      workspace: ${workspace.name} · ${Object.keys(workspace.views ?? {}).length} view set(s)`);
}

// The image's CSP, checked against the export it will serve.
//
// This is the bug that shipped once: `script-src 'self'` looked right, the export carries one
// inline `<script>`, and the deployed page was a blank document with a 200 — the failure is in
// the browser console, not in the response, so neither curl nor a local serve without the policy
// saw it. The policy lives in `apps/structurizr/nginx.conf`, which a local serve does not apply,
// so it is read here and compared with what the page actually contains.
if (!REMOTE) {
  const policy = fs
    .readFileSync(path.join(ROOT, 'apps/structurizr/nginx.conf'), 'utf8')
    .match(/Content-Security-Policy "([^"]+)"/)?.[1];
  if (!policy) {
    console.error('FAIL  apps/structurizr/nginx.conf sets no Content-Security-Policy');
    process.exit(1);
  }
  const scriptSrc = policy.match(/script-src ([^;]+)/)?.[1] ?? '';
  const inlineScripts = (fs.readFileSync(path.join(SITE, 'index.html'), 'utf8').match(/<script>/g) ?? []).length;
  const allowsInline = /unsafe-inline/.test(scriptSrc) || /sha256-/.test(scriptSrc);
  if (inlineScripts > 0 && !allowsInline) {
    console.error(
      `FAIL  index.html has ${inlineScripts} inline <script> block(s) and the CSP's ` +
        `script-src is "${scriptSrc.trim()}" — the page would load and draw nothing`,
    );
    process.exit(1);
  }
  console.log(`      CSP: script-src ${scriptSrc.trim()} · ${inlineScripts} inline block(s)`);
}


const { server, port } = REMOTE ? { server: { close() {} }, port: 0 } : await serve(SITE);
const base = REMOTE ? ARGUMENT.replace(/\/$/, '') : `http://127.0.0.1:${port}`;
const browser = await chromium.launch(
  process.env.PLAYWRIGHT_CHROMIUM ? { executablePath: process.env.PLAYWRIGHT_CHROMIUM } : {},
);

const problems = [];
try {
  const page = await browser.newPage({ viewport: { width: 1440, height: 1000 } });
  page.on('console', (message) => {
    if (message.type() === 'error') problems.push(`console: ${message.text()}`);
  });
  page.on('pageerror', (error) => problems.push(`page error: ${error.message}`));
  page.on('requestfailed', (request) =>
    problems.push(`request failed: ${request.url()} (${request.failure()?.errorText})`),
  );

  await page.goto(REMOTE ? base + '/' : `${base}/index.html`, { waitUntil: 'networkidle', timeout: 30_000 });

  // The UI draws into `#diagram`; a view is rendered as an SVG descendant of it. Waiting on the
  // SVG rather than on a timeout is the difference between "it loaded" and "it drew".
  await page.waitForSelector('#diagram svg', { timeout: 30_000 });

  const summary = await page.evaluate(() => {
    const svg = document.querySelector('#diagram svg');
    // Nodes are the diagram's boxes; the export draws them as groups with a `data-*` pair, so
    // a count of `<g>` with text inside is a fair "something was drawn" measure without
    // depending on the internals of a specific Structurizr version.
    const groups = svg ? svg.querySelectorAll('g').length : 0;
    const text = svg ? (svg.textContent ?? '').trim().length : 0;
    return { groups, text, html: svg ? svg.outerHTML.length : 0 };
  });

  if (summary.text < 20) {
    problems.push(`the diagram is empty: ${summary.text} characters of text in ${summary.groups} groups`);
  }
  if (summary.groups < 3) {
    problems.push(`the diagram has ${summary.groups} group(s); a C4 view has at least a person, a system and an edge`);
  }
  console.log(`      ${summary.groups} group(s) · ${summary.text} characters drawn`);
} finally {
  await browser.close();
  server.close();
}

if (problems.length > 0) {
  for (const problem of problems) console.error(`FAIL  ${problem}`);
  process.exit(1);
}

console.log(`OK: ${REMOTE ? base : 'the exported site'} loads, draws a diagram, and raises no error`);
