const assert = require('node:assert/strict');

// Exercise the built page in Chromium: jsdom cannot measure flex rows.
module.exports = async function shotsHeader(browser) {
  const page = await browser.newPage();
  try {
    await page.clock.setFixedTime(Date.UTC(2026, 11, 10));
    const gib = 2 ** 30;
    const host = { host: 'fixture', free_memory_mib: 93082, cpus: [], waiting: [], disk: [
      { filesystem: '/work', free_bytes: 389 * gib, total_bytes: 590 * gib, floor_bytes: 59 * gib, short: false },
    ] };
    const failures = [];
    for (const [name, disk, age] of [
      ['reported', host.disk, 3],
      ['long', [{ ...host.disk[0], total_bytes: 24000 * gib, floor_bytes: 2400 * gib, short: true }], 86400],
    ]) {
      const fixture = 'http://wrq.example.test/**';
      await page.route(fixture, async route => {
        const url = new URL(route.request().url());
        switch (url.pathname) {
          case '/api/v1/jobs': return route.fulfill({ json: [], headers: { 'X-Wrq-Snapshot-Age-Ms': String(age * 1000) } });
          case '/api/v1/hosts': return route.fulfill({ json: [{ ...host, disk }] });
          case '/api/v1/status': return route.fulfill({ json: { version: '0.1.0-c713c2e' } });
          default: return route.fulfill({ response: await route.fetch({ url: `http://127.0.0.1:8080${url.pathname}${url.search}` }) });
        }
      });
      await page.goto('http://wrq.example.test/');
      const header = page.getByRole('banner');
      await header.getByText(/job runner .*0\.1\.0/).waitFor();
      if (name === 'reported') {
        assert.doesNotMatch(await header.innerText(), /stale|disk|snapshot|hosts up/i);
      } else {
        await header.getByText(`stale · ${age}s`).waitFor();
        const alert = header.getByRole('link', { name: 'fixture disk short' });
        await alert.waitFor();
        assert.match(await alert.getAttribute('title'), /389\.0 GiB free/);
      }
      const row = async width => {
        await page.setViewportSize({ width, height: 900 });
        const [brand, hold, config] = await Promise.all([
          header.getByRole('link', { name: /job runner/ }).boundingBox(),
          header.getByRole('button', { name: 'Hold the queue' }).boundingBox(),
          header.getByRole('link', { name: 'Host config' }).boundingBox(),
        ]);
        return brand && hold && config && [hold, config].every(control =>
          Math.abs(control.y + control.height / 2 - brand.y - brand.height / 2) < 1 &&
          control.x > brand.x + brand.width && control.x + control.width <= width) && hold.x < config.x;
      };
      const evidenceWidth = name === 'reported' ? 1275 : 1280;
      for (const width of [1024, 1275, 1280, 1440, 1600, 1920, 2000]) {
        if (!await row(width)) failures.push(`${name} at ${width}px`);
        if (width === evidenceWidth) {
          const file = `header-${name}-${width}.png`;
          await header.screenshot({ path: `/shots/${file}`, animations: 'disabled' });
          console.log(file);
        }
      }
      await page.unroute(fixture);
    }
    assert.deepEqual(failures, [], 'both controls must stay on the brand row');
    console.log('header: 14 desktop layout checks passed');
  } finally { await page.close(); }
};
