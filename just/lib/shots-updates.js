const base = 'http://127.0.0.1:8080';

module.exports = async function updatesShots(page, out = '/shots') {
  const now = Date.UTC(2026, 11, 2, 13, 0);
  const commit = char => char.repeat(40);
  const utcStamp = (ms) => new Date(ms).toISOString().replace(/[-:]/g, '').replace(/\.\d{3}Z$/, 'Z');
  const version = (char, offset) => `0.1.0-${commit(char).slice(0, 7)}-${utcStamp(now + offset * 1000)}`;
  const previous = version('a', -86400);
  const next = version('b', -360);
  const rebuild = version('a', -86000);
  const build = { version: next, job_id: 'runner-build-1', state: 'Running', detail: null, elapsed_ms: 123000, has_job: true };
  const record = { version: next, commit: commit('b'), trigger: 'api', job_id: build.job_id, build_started_ms: now - 360000, build_finished_ms: now - 120000, schema_changing: false, applied_ms: null, replaces: null, applied_outcome: 'never_applied', ended_ms: null, build_failure: null };
  const installed = { ...record, version: previous, commit: commit('a'), trigger: 'person', build_started_ms: now - 86600000, build_finished_ms: now - 86400000, applied_ms: now - 16000000, applied_outcome: 'applied' };
  const initial = { current: previous, running_ms: 16000000, configured: true, check: `newer: ${commit('b')}, gate green`, held: false, autoupdate: false, builds: [], history: [installed] };
  const states = [
    ['available', {}, 'Gate: green'],
    ['up-to-date', { check: 'up to date' }, 'Nothing newer.'],
    ['rebuilt', { history: [{ ...installed, version: rebuild, replaces: previous }, installed] }, 'History'],
    ['check-failed', { check: 'check failed: Forgejo metadata request failed' }, 'Check failed'],
    ['build-running', { builds: [build] }, 'Build log'],
    ['build-failed', { history: [{ ...record, build_failure: 'Version build Job failed (exit 101)' }, installed], latest_failed_build: { ...build, state: 'failed', detail: 'Version build Job failed (exit 101)' } }, 'Build failed'],
    ['confirm-schema', { history: [{ ...record, schema_changing: true }, installed] }, 'Confirm the ledger schema change'],
    ['applied', { current: next, check: 'up to date', running_ms: 65000, history: [{ ...record, applied_ms: now - 65000, replaces: previous, applied_outcome: 'applied' }, { ...installed, ended_ms: now - 65000 }] }, 'Nothing newer.'],
    ['rolled-back', { history: [{ ...record, applied_ms: now - 60000, ended_ms: now - 15000, replaces: previous, applied_outcome: { rolled_back: 'The runner missed its readiness deadline' } }, installed] }, 'Rolled back'],
    ['held', { held: true }, 'Held'],
    ['autoupdate-on', { autoupdate: true }, 'Autoupdate on'],
  ];
  for (const [name, override, ready] of states) {
    const status = url => url.pathname === '/api/v1/client/update';
    const progress = url => url.pathname === '/api/v1/client/update/progress';
    const header = url => url.pathname === '/api/v1/status';
    await page.route(header, route => route.fulfill({ json: { recovering: null, version: override.current ?? previous } }));
    await page.route(status, route => route.fulfill({ json: { ...initial, ...override } }));
    await page.route(progress, route => route.fulfill({ json: { ...build, state: 'staged', schema_changing: true } }));
    for (const width of [400, 1440]) {
      for (const theme of ['light', 'dark']) {
        await page.setViewportSize({ width, height: 900 });
        await page.emulateMedia({ colorScheme: theme });
        await page.goto(`${base}/updates`, { waitUntil: 'domcontentloaded' });
        await page.getByText(ready, { exact: true }).first().waitFor();
        const banner = page.getByRole('banner');
        if (width === 400) await banner.locator('summary').click();
        await banner.getByTitle(override.current ?? previous)
          .filter({ hasText: /0\.1\.0-g[a-f0-9]{7}$/ }).filter({ visible: true }).waitFor();
        if (width === 400) await banner.locator('summary').click();
        if (name === 'rebuilt' && width === 1440) {
          await page.getByTitle(rebuild).filter({ hasText: /0\.1\.0-aaaaaaa\+\d{4}$/ }).waitFor();
          const bar = `runner-version-header-${theme}.png`;
          await banner.screenshot({ path: `${out}/${bar}`, animations: 'disabled' });
          console.log(bar);
        }
        const fits = await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth);
        if (!fits) throw new Error(`Updates page overflows at ${width}px in ${name}`);
        const file = `updates-${name}-${width}-${theme}.png`;
        await page.screenshot({ path: `${out}/${file}`, fullPage: true, animations: 'disabled' });
        console.log(file);
      }
    }
    await page.unroute(header);
    await page.unroute(status);
    await page.unroute(progress);
  }
};
