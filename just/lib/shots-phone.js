async function checkPhone(browser, width) {
  const page = await browser.newPage({ isMobile: true, hasTouch: true, colorScheme: 'light' });
  const failures = [];
  try {
    await page.clock.setFixedTime(Date.UTC(2026, 11, 10));
    await page.route('**/api/v1/jobs?*', async route => {
      const response = await route.fetch();
      const jobs = (await response.json()).map(job => ({
        ...job, queued_s_ago: 45,
        ...(job.id === 'job-1' && { elapsed_s: 125, cpu_ids: [], pool_size: 16, cpus: 8, written_bytes: 1610612736,
          cpu_series: [{ t: 125, cpu: 1.5 }], cpu_reading_reason: null,
          name: 'build-and-test-linux-x86_64', forgejo: { forge: 'forgejo', project: 'platform/integration-test-suite',
            ref: 'impl/1781-phone-layout-the-running-table', run_url: 'https://forge.example/runs/1' } }),
      }));
      await route.fulfill({ response, json: jobs, headers: { ...response.headers(), 'x-wrq-snapshot-age-ms': '13000' } });
    });
    await page.route('**/api/v1/hosts', async route => {
      const response = await route.fetch();
      const disk = [{ filesystem: '/work', free_bytes: 38 * 2 ** 30, total_bytes: 590 * 2 ** 30, floor_bytes: 59 * 2 ** 30, short: true }];
      await route.fulfill({ response, json: (await response.json()).map(host => ({ ...host, disk })) });
    });
    await page.route('**/api/v1/history?*', async route => {
      const response = await route.fetch();
      const history = await response.json();
      history.jobs = history.jobs.map(job => ({ ...job, kind: 'tla', outcome: 'unexpected', exit_code: null }));
      await route.fulfill({ response, json: history });
    });
    await page.setViewportSize({ width, height: 844 });
    for (const [name, path, ready] of [
      ['queue', '/', '#queue-table .job-row'], ['job', '/jobs/job-1', '.log-row'],
      ['hosts', '/hosts', 'tr.cpu-run'], ['ended', '/ended', '[data-job="job-3"]'],
    ]) {
      await page.goto(`http://127.0.0.1:8080${path}`, { waitUntil: 'domcontentloaded' });
      await page.locator(ready).first().waitFor();
      await page.locator('header summary').filter({ hasText: 'stale · 13s' }).waitFor();
      const problems = await page.evaluate(width => {
        const problems = [];
        const header = document.querySelector('header');
        const box = el => el.getBoundingClientRect();
        const center = el => box(el).top + box(el).height / 2;
        const [brand, hold, config] = ['a[href="/"]', 'button[aria-label$="the queue"]', 'a[href="/config"]']
          .map(selector => header.querySelector(selector));
        const tabs = [...header.querySelectorAll('nav a')];
        const status = header.querySelector('summary');
        if (!hold || [hold, config].some(el => Math.abs(center(el) - center(brand)) > 1) ||
            new Set(tabs.map(el => box(el).top)).size !== 1 || box(status).bottom > box(tabs[0]).top ||
            [...tabs, config].some(el => box(el).right > width)) {
          problems.push('header must fit in two rows');
        }
        if (document.documentElement.scrollWidth > width) problems.push('page scrolls sideways');
        for (const table of document.querySelectorAll('table')) {
          const rect = box(table);
          const wrapper = table.parentElement;
          if (rect.left < 0 || rect.right > width || wrapper.scrollWidth > wrapper.clientWidth) {
            problems.push(`${table.closest('section')?.ariaLabel || table.tHead?.textContent || 'table'} overflows`);
          }
        }
        if (location.pathname === '/') {
          const name = document.querySelector('.running-phone [data-job="job-1"] [title="job-1"]');
          const text = document.createRange();
          text.selectNodeContents(name);
          const line = box(name.parentElement);
          if (Math.min(line.right, box(name).right, box(text).right) - box(text).left < 24) {
            problems.push('long Forgejo project clips the running job name');
          }
        } else if (location.pathname === '/ended') {
          const [, outcome, duration] = document.querySelector('.ended-phone [data-job="job-3"]').cells;
          const badge = outcome.querySelector('span');
          if (box(badge).right > box(outcome).right || box(badge).right > box(duration.firstElementChild).left) {
            problems.push('unexpected outcome badge overlaps Duration');
          }
        }
        return problems;
      }, width);
      failures.push(...problems.map(problem => `${name} at ${width}px: ${problem}`));
      const file = `phone-${name}-${width}.png`;
      await page.screenshot({ path: `/shots/${file}`, fullPage: true, animations: 'disabled' });
      console.log(file);
      if (!problems.length && name === 'queue') {
        const status = page.locator('header summary');
        await status.tap();
        await page.getByText('Last snapshot: 13s ago').waitFor();
        await page.getByText(/38\.0 GiB free.*floor 59 GiB/).filter({ visible: true }).first().waitFor();
        await status.tap();
        const job = page.locator('.running-phone [data-job="job-1"]');
        await job.getByTitle(/:general 8 CPUs/).waitFor();
        await job.getByText(/mem .* GiB · disk 1\.5 GiB/).waitFor();
        await job.getByRole('img', { name: /CPU use over time; dashed line at 8 CPUs/ }).waitFor();
      }
    }
    return failures;
  } finally { await page.close(); }
}

module.exports = async function shotsPhone(browser) {
  const started = performance.now();
  let timer;
  let outcome = 'failed';
  try {
    const failures = await Promise.race([
      Promise.all([360, 390].map(width => checkPhone(browser, width))).then(results => results.flat()),
      new Promise((_, reject) => {
        timer = setTimeout(() => reject(new Error('phone layout exceeded its 10 s deadline')), 10_000);
      }),
    ]);
    if (failures.length) throw new Error(failures.join('\n'));
    outcome = '8 checks passed';
  } finally {
    clearTimeout(timer);
    console.log(`phone layout: ${outcome} in ${((performance.now() - started) / 1000).toFixed(2)} s`);
  }
};
