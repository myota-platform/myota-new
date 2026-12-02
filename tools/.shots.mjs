import { chromium } from 'playwright';
import fs from 'node:fs';

const base = 'https://myota-test-struct.ea7klk.es/';
const views = process.argv.slice(2);
fs.mkdirSync('/tmp/shots', { recursive: true });
const b = await chromium.launch();
const ctx = await b.newContext({ viewport: { width: 1600, height: 1000 } });
const p = await ctx.newPage();
await p.goto(base, { waitUntil: 'networkidle' });
await p.waitForSelector('#diagram svg', { timeout: 30000 });
// Tick "don't show again" and close, so the modal cannot hide the diagram.
const box = p.locator('input[type="checkbox"]').first();
if (await box.count()) await box.check().catch(() => {});
const close = p.getByRole('button', { name: /close/i });
if (await close.count()) await close.first().click().catch(() => {});
await p.waitForTimeout(500);
for (const view of views) {
  await p.goto(`${base}#${view}`, { waitUntil: 'networkidle' });
  await p.waitForSelector('#diagram svg', { timeout: 30000 });
  await p.waitForTimeout(1500);
  await p.screenshot({ path: `/tmp/shots/${view}.png` });
  const info = await p.evaluate(() => {
    const svg = document.querySelector('#diagram svg');
    if (!svg) return null;
    const box = svg.getBoundingClientRect();
    // How many text labels are inside the diagram, and how long is the longest?
    const texts = [...svg.querySelectorAll('text')].map(t => (t.textContent || '').trim()).filter(Boolean);
    return {
      w: Math.round(box.width), h: Math.round(box.height),
      labels: texts.length,
      longest: texts.reduce((a, t) => (t.length > a.length ? t : a), '').slice(0, 70),
    };
  });
  console.log(view, JSON.stringify(info));
}
await b.close();
