const { chromium } = require('playwright');
const fs = require('fs');

(async () => {
  const browser = await chromium.launch({ headless: true });
  try {
    fs.mkdirSync('/shots', { recursive: true });
    const page = await browser.newPage();
    let ready = false;
    for (let attempt = 0; attempt < 120; attempt++) {
      try { await page.goto('http://127.0.0.1:8080/', { timeout: 2000 }); ready = true; break; }
      catch { await new Promise(resolve => setTimeout(resolve, 1000)); }
    }
    if (!ready) throw new Error('fixture server did not start');
    await require('./shots-phone')(browser);
    if (process.env.WRQ_SHOTS_PHONE === '1') return await require('./shots-header')(browser);
    await require('./shots-updates')(page);
    await page.emulateMedia({ colorScheme: 'light' });
    await page.goto('http://127.0.0.1:8080/');
    await page.locator('#queue-table .job-row').first().waitFor({ timeout: 120000 });
    // Exercise the shared job cell with a branch long enough to narrow in a table.
    const branch = 'impl/687-job-cell-line-1-is-the-project-job-and-branch';
    const named = job => ({ ...job, source: { ...job.source, project: 'wrq', branch }, ...(job.name === 'clippy' ? { forgejo: { forge: 'github', project: 'team/demo', commit: null, run: null, ref: branch, run_url: null } } : {}) });
    const jobList = async route => { const response = await route.fetch(); await route.fulfill({ response, json: (await response.json()).map(named) }); };
    const jobDetail = async route => {
      const response = await route.fetch();
      const run = { cpu_mean: 1, cpu_median: 0.8, cpu_p90: 1.5, cpu_peak: 2, memory_peak: 1073741824, throttled_usec: 2500000, frozen_usec: 0 };
      const resource_figures = { attempts: [{ attempt: 0, figures: run }, { attempt: 1, figures: null }], aggregate: { cpu_mean: 1, cpu_median: 0.8, cpu_p90: 1.5, cpu_peak: 2, memory_mean: 536870912, memory_median: 536870912, memory_p90: 805306368, memory_peak: 1073741824 }, coverage: 'partial', missing_attempts: [1], partial_attempts: [0], last_n: { cpu_p90_median: 1.5, memory_peak_max: 1073741824 }, last_n_limit: 10 };
      const usage_profile = { steps: Array.from({ length: 60 }, (_, i) => ({ elapsed_s: i * 10, cpu: i < 8 ? 2.8 : 1.2, attempts: 4 })), attempts_used: 4, coverage: 'complete', missing_attempts: [], partial_attempts: [], reason: null, position: { elapsed_s: 125, cpu_now: 1.2, expected_mean: 1.2, expected_max: 1.2 }, own_steps: Array.from({ length: 13 }, (_, i) => ({ elapsed_s: i * 10, cpu: i < 3 ? 2.8 : i < 8 ? 2.4 : 1.5, attempts: 1 })) };
      await route.fulfill({ response, json: { ...named(await response.json()), declared_cpus: 3, admitted_cpus: 4, lent_move: { at_ms: Date.now() - 120000, cpu_ids: [16, 17, 18, 19] }, elapsed_s: 125, series: [{ t: 125, cpu: 1.5, mem_gib: 0.1 }], resource_figures, usage_profile } });
    };
    const jobListPath = url => url.pathname === '/api/v1/jobs';
    const jobDetailPath = url => url.pathname === '/api/v1/jobs/job-1';
    await page.route(jobListPath, jobList);
    await page.route(jobDetailPath, jobDetail);
    const routes = [['queue', '/'], ['job', '/jobs/job-1']];
    const jobs = await (await fetch('http://127.0.0.1:8080/api/v1/jobs')).json();
    for (const kind of ['tla', 'quint']) {
      const model = jobs.find(job => job.kind === kind);
      if (model) routes.push([kind, `/jobs/${model.id}`]);
    }
    for (const name of ['hosts']) {
      if (await page.locator(`a[href="/${name}"]`).count()) routes.push([name, `/${name}`]);
    }
    for (const [name, route] of routes) {
      for (const width of [400, 1440]) {
        for (const theme of ['light', 'dark']) {
          await page.setViewportSize({ width, height: 900 });
          await page.emulateMedia({ colorScheme: theme });
          await page.goto(`http://127.0.0.1:8080${route}`, { waitUntil: 'domcontentloaded' });
          await page.locator(name === 'job' || name === 'tla' || name === 'quint' ? '#log-scroller' : 'main').waitFor({ timeout: 120000 });
          // The preview TLA job is live but has no log file, so its tail never connects.
          if (name !== 'tla' && name !== 'quint') await page.waitForFunction(() => !document.body.textContent.includes('connecting…'), null, { timeout: 120000 });
          if (name === 'queue') {
            await page.locator('#queue-table .job-row').first().waitFor({ timeout: 120000 });
            // The preview has a TLA and a Quint job; wait for both rows' progress to arrive.
            await page.getByText('distinct', { exact: true }).nth(1).waitFor({ timeout: 120000 });
          }
          if (name === 'job') {
            await page.locator('.log-row').first().waitFor({ timeout: 120000 });
            await page.getByText(/live CPU 1\.5 CPUs/).waitFor({ timeout: 5000 });
          }
          if (name === 'tla' || name === 'quint') await page.getByLabel('counters').waitFor({ timeout: 120000 });
          if (name === 'hosts') {
            await page.getByRole('heading', { name: 'Hosts and ledger' }).waitFor({ timeout: 120000 });
            if (width === 1440 && theme === 'light') {
              const row = page.locator('tr.cpu-run').filter({ has: page.locator('button[aria-label="container"]') }).first();
              await row.waitFor({ timeout: 120000 });
              console.log(`hosts container row height: ${(await row.boundingBox()).height}px`);
            }
          }
          const file = `${name}-${width}-${theme}.png`;
          await page.screenshot({ path: `/shots/${file}`, fullPage: true });
          console.log(file);
        }
      }
    }
    await page.unroute(jobListPath, jobList);
    await page.unroute(jobDetailPath, jobDetail);
    // The Hosts page must not scroll sideways at 1440 and 900 px, in the page or in any of its tables.
    if (await page.locator('a[href="/hosts"]').count()) {
      for (const width of [1440, 900]) {
        await page.setViewportSize({ width, height: 900 });
        await page.goto('http://127.0.0.1:8080/hosts', { waitUntil: 'domcontentloaded' });
        await page.getByRole('heading', { name: 'Hosts and ledger' }).waitFor({ timeout: 120000 });
        const wide = await page.evaluate(() => [document.documentElement, ...document.querySelectorAll('.overflow-x-auto')].filter(el => el.scrollWidth > el.clientWidth).length);
        if (wide) throw new Error(`the Hosts page scrolls sideways at ${width}px (${wide} elements)`);
      }
    }
    // The comparison with earlier runs on the TLA job page at 1440 and 900 px, in each metric: its estimate and table arrive, and nothing scrolls sideways.
    const compared = jobs.find(job => job.kind === 'tla');
    for (const width of [1440, 900]) {
      await page.setViewportSize({ width, height: 900 });
      await page.emulateMedia({ colorScheme: 'light' });
      await page.goto(`http://127.0.0.1:8080/jobs/${compared.id}`, { waitUntil: 'domcontentloaded' });
      await page.getByLabel('history estimate').waitFor({ timeout: 120000 });
      await page.locator('[data-row="this run"]').waitFor({ timeout: 120000 });
      for (const metric of ['Time to level', 'Level size', 'Memory', 'Disk']) {
        await page.getByRole('button', { name: metric, exact: true }).click();
        const wide = await page.evaluate(() => [document.documentElement, ...document.querySelectorAll('.overflow-x-auto')].filter(el => el.scrollWidth > el.clientWidth).length);
        if (wide) throw new Error(`the comparison scrolls sideways at ${width}px (${wide} elements)`);
        const file = `comparison-${metric.toLowerCase().replace(/ /g, '-')}-${width}.png`;
        await page.locator('section[aria-label="comparison"]').screenshot({ path: `/shots/${file}` });
        console.log(file);
      }
    }
    // Empty, container-only and mixed Running cards, with deterministic CPU samples.
    const all = await (await fetch('http://127.0.0.1:8080/api/v1/jobs')).json();
    const waiting = all.filter(job => job.state !== 'running' && job.state !== 'stopping');
    const model = { ...all.find(job => job.kind === 'tla' && job.state === 'running'), cpu_ids: [0, 1, 2, 3] };
    const gate = all.find(job => job.kind === 'container' && job.state === 'running');
    // A queue of three (a container job, a TLA job at a non-default priority and a held one) a frozen job and a paused one, with the waiting reasons the hosts report.
    const line = job => ({ ...job, state: 'queued', cpu_ids: [], elapsed_s: 0 });
    const queued = [
      { ...line(gate), id: 'queue-1-clippy', name: 'clippy', position: 1, queued_s_ago: 185 },
      { ...line(model), id: 'queue-2-model', name: 'model', position: 2, priority: 80, queued_s_ago: 95 },
      { ...line(model), id: 'queue-3-parked', name: 'parked', spec: 'Big', size: 'big', state: 'held', hold: 'wait for the fix', position: 3, queued_s_ago: 40 },
    ];
    const frozen = { ...model, id: 'frozen-model', name: 'slow model', state: 'frozen', cpu_ids: [], elapsed_s: 900 };
    const hostsRoute = url => url.pathname === '/api/v1/hosts';
    const hosts = (await (await fetch('http://127.0.0.1:8080/api/v1/hosts')).json()).map(host => ({ ...host, waiting: [
      { id: 'queue-1-clippy', waiting_for: 'CPUs', short: 'needs 8 CPUs; 0 free of 16 general; expected start in about 6m20s', why: '#1 of 3; needs 8 CPUs; 0 free of 16 general; 16 general CPUs held by 4 jobs; expected start in about 6m20s (estimate from the last 20 runs of gate: median 9m40s)' },
      { id: 'queue-2-model', waiting_for: 'memory', short: 'needs 8.0 GiB; 6.2 GiB free of 120.0 GiB; — no cap', why: '#2 of 3; needs 8.0 GiB; 6.2 GiB free of 120.0 GiB; memory held by 4 jobs; — no cap' },
    ] }));
    const container = (fields, usage) => ({ ...gate, ...fields,
      cpu_series: usage.map((cpu, i) => ({ t: Math.round(i * fields.elapsed_s / (usage.length - 1)), cpu })),
    });
    const containers = [
      container({
        id: 'unit-tests', name: 'build-and-test-linux-x86_64', cpu_ids: [4], cpus: 1, elapsed_s: 125,
        forgejo: { forge: 'forgejo', project: 'platform/integration-test-suite', ref: branch, run_url: 'https://forge.example/platform/integration-test-suite/actions/runs/1' },
      }, [0.2, 0.9, 0.4, 0.8, 0.5, 0.9]),
      container({ id: 'pool-tests', name: 'pool tests', cpu_ids: [], pool_size: 16, cpus: 8, elapsed_s: 300 }, [0.3, 6, 4, 7, 5, 2.7]),
      container({ id: 'pool-small', name: 'small tests', cpu_ids: [], pool_size: 16, cpus: 1, elapsed_s: 200 }, [0.1, 0.8, 1, 0.7, 0.2, 0.4]),
      container({ host: 'worker', id: 'pool-remote', name: 'shared tests', cpu_ids: [], pool_size: 16, cpus: 4, elapsed_s: 120 }, [0.5, 3, 5, 6, 4.5, 2]),
    ];
    const front = [
      ['front-queue', [...queued, frozen, { ...frozen, id: 'paused-model', name: 'checked model', state: 'paused', elapsed_s: 3600 }]],
      ['front-empty', waiting],
      ['front-cpu', [...waiting, ...containers]],
      ['front-running', [...waiting, model, ...containers]],
    ];
    for (const [name, jobs] of front) {
      const only = url => url.pathname === '/api/v1/jobs';
      const list = route => route.fulfill({ json: jobs.map(named) });
      const hostList = route => route.fulfill({ json: hosts });
      await page.route(only, list);
      if (name === 'front-queue') await page.route(hostsRoute, hostList);
      const hasCpu = name === 'front-running' || name === 'front-cpu';
      for (const width of hasCpu ? [400, 640, 768, 1440] : [400, 1440]) {
        for (const theme of ['light', 'dark']) {
          await page.setViewportSize({ width, height: 900 });
          await page.emulateMedia({ colorScheme: theme });
          await page.goto('http://127.0.0.1:8080/', { waitUntil: 'domcontentloaded' });
          await page.getByRole('region', { name: 'Running' }).waitFor({ timeout: 120000 });
          if (name === 'front-running') {
            await page.getByText('distinct', { exact: true }).first().waitFor({ timeout: 120000 });
            const running = page.getByRole('region', { name: 'Running' });
            if (width >= 640 && width < 1440) {
              await running.getByText('pool, limit 8 CPUs').evaluate(badge => {
                const slot = badge.closest('td');
                const scroller = slot.closest('table').parentElement;
                scroller.scrollLeft += slot.getBoundingClientRect().left - scroller.getBoundingClientRect().left;
              });
            }
            for (const text of ['pool, limit 8 CPUs', 'pool, limit 1 CPU', 'pool, weight 4 of 16']) {
              const badge = running.getByText(text).filter({ visible: true });
              const fits = await badge.evaluate(el => {
                const badge = el.getBoundingClientRect();
                const scroller = el.closest('table').parentElement.getBoundingClientRect();
                return badge.width > 0 && badge.left >= Math.max(0, scroller.left)
                  && badge.right <= Math.min(window.innerWidth, scroller.right);
              });
              if (!fits) throw new Error(`clipped Running slot at ${width}px: ${text}`);
            }
            await running.locator('table').evaluate(table => { table.parentElement.scrollLeft = 0; });
          }
          if (name === 'front-queue') {
            const queue = page.locator('#queue-table');
            const reason = queue.getByText('6.2 GiB free, need 8.0', { exact: true });
            await reason.waitFor({ timeout: 120000 });
            if (!(await reason.getAttribute('title'))?.includes('memory held by 4 jobs; — no cap')) {
              throw new Error('the Queue wait reason must retain the full tooltip');
            }
            const fits = await queue.evaluate(table => {
              const wrapper = table.parentElement;
              const { width } = table.getBoundingClientRect();
              return Math.abs(width - wrapper.clientWidth) < 1 && wrapper.scrollWidth === wrapper.clientWidth
                && [...table.querySelectorAll('tbody td:last-child > div, tbody td:last-child summary')].every(line => {
                  const style = getComputedStyle(line);
                  return line.getBoundingClientRect().height <= parseFloat(style.lineHeight) + 1;
                });
            });
            if (!fits) throw new Error(`the Queue must fill its card without scrolling or wrapping Expected at ${width}px`);
            const expanded = queue.locator('details[open]').getByText(/memory held by 4 jobs/);
            const url = page.url();
            await reason.press('Enter');
            await expanded.waitFor({ state: 'visible', timeout: 5000 });
            await reason.click();
            if (await expanded.isVisible() || page.url() !== url) throw new Error('Expected must toggle the reason without opening the job');
            await reason.blur();
            await page.mouse.move(0, 0);
            await page.evaluate(() => window.scrollTo(0, 0));
            const ref = queue.getByTitle(branch).first();
            const sized = await ref.evaluate(el => {
              const line = el.parentElement.getBoundingClientRect();
              const cell = el.closest('td').getBoundingClientRect();
              const prefix = el.firstElementChild;
              return line.right <= cell.right && (prefix.scrollWidth <= prefix.clientWidth || getComputedStyle(prefix).textOverflow === 'ellipsis');
            });
            if (!sized) throw new Error('the job identity must fit its Queue cell');
          }
          if (hasCpu) {
            const longRow = page.locator('[data-job="unit-tests"]');
            const graph = longRow.getByRole('img', { name: /CPU use over time/ });
            const fits = await graph.evaluate(el => {
              const graph = el.getBoundingClientRect();
              const scroller = el.closest('table').parentElement.getBoundingClientRect();
              return graph.width > 0 && graph.left >= scroller.left && graph.right <= scroller.right;
            });
            if (!fits) throw new Error(`Clipped Running CPU graph at ${width}px`);
            const nonOverlapping = await longRow.evaluate(row => {
              const name = row.querySelector('[title="unit-tests"]');
              const reading = row.querySelector('svg[aria-label^="CPU use"]').parentElement;
              return [...name.parentElement.children].every(part => part.getBoundingClientRect().right <= reading.getBoundingClientRect().left);
            });
            if (!nonOverlapping) throw new Error(`Running job name overlaps the CPU reading at ${width}px`);
            const shortName = page.locator('[data-job="pool-shares"] [title="pool-shares"]');
            if (!(await shortName.evaluate(el => el.scrollWidth <= el.clientWidth))) {
              throw new Error(`Short Running job name was truncated before its branch at ${width}px`);
            }
          }
          const file = `${name}-${width}-${theme}.png`;
          await page.screenshot({ path: `/shots/${file}`, fullPage: true });
          console.log(file);
          if (name === 'front-queue' && width === 1440) {
            await page.getByRole('button', { name: 'priority 80' }).focus();
            await page.getByRole('tooltip').waitFor();
            const focused = `front-queue-focus-${theme}.png`;
            await page.screenshot({ path: `/shots/${focused}`, fullPage: true });
            console.log(focused);
            await page.locator('.job-row[data-job="queue-2-model"]').getByRole('button', { name: 'copy job id' }).focus();
            const copy = `front-queue-copy-focus-${theme}.png`;
            await page.screenshot({ path: `/shots/${copy}`, fullPage: true });
            console.log(copy);
          }
        }
      }
      if (name === 'front-running') {
        // Each row's confirmation box must lie inside the viewport, with the whole job id in it, and the page must not scroll sideways.
        for (const width of [1440, 900]) {
          await page.setViewportSize({ width, height: 900 });
          await page.emulateMedia({ colorScheme: 'light' });
          await page.goto('http://127.0.0.1:8080/', { waitUntil: 'domcontentloaded' });
          await page.getByRole('region', { name: 'Running' }).waitFor({ timeout: 120000 });
          for (const [job, button] of [[model, 'Cancel'], [model, 'Pause'], [model, 'Freeze'], [{ ...gate, id: 'unit-tests' }, 'Cancel']]) {
            await page.locator(`.job-row[data-job="${job.id}"]`).getByRole('button', { name: button, exact: true }).click();
            const box = page.getByRole('alertdialog');
            const at = await box.boundingBox();
            const sideways = await page.evaluate(() => document.documentElement.scrollWidth > document.documentElement.clientWidth);
            if (!at || at.x < 0 || at.x + at.width > width || sideways || !(await box.innerText()).includes(job.id)) {
              throw new Error(`${button} confirmation of ${job.id} at ${width}px: box ${JSON.stringify(at)}, sideways scroll ${sideways}`);
            }
            const file = `confirm-${button.toLowerCase()}-${job.id.slice(0, 9)}-${width}.png`;
            await page.screenshot({ path: `/shots/${file}`, fullPage: true });
            console.log(file);
            await page.getByRole('button', { name: 'Keep it as it is' }).click();
          }
        }
      }
      await page.unroute(only, list);
      if (name === 'front-queue') await page.unroute(hostsRoute, hostList);
    }
    // The Hosts page of a host with a tests pool: TLA ids 4-15 keep their rows, the pool 16-31 is one block with the
    // tests in it ("tests pool 16–31: 12 of 16 CPUs declared · 0 overbooked · limit"), and nothing scrolls sideways.
    if (await page.locator('a[href="/hosts"]').count()) {
      const ids = (a, b) => Array.from({ length: b - a + 1 }, (_, i) => a + i);
      const base = (await (await fetch('http://127.0.0.1:8080/api/v1/hosts')).json())[0];
      const poolJobs = [{ ...gate, id: 'pool-tests', name: 'pool tests', cpu_ids: [], pool_size: 16, cpus: 4 }, { ...gate, id: 'pool-wide', name: 'wide tests', cpu_ids: [], pool_size: 16, cpus: 8 }];
      const lentAllocation = { name: 'verify', cpu_ids: [], pool_size: 12, pool_lent: true, cpus: 2,
        forgejo: { forge: 'forgejo', project: 'sergey/wrq', commit: null, run: 42, ref: 'main', run_url: null, workflow_id: 'ci.yml' } };
      const lentJob = { ...gate, ...lentAllocation };
      const lentDetailRoute = url => url.pathname === `/api/v1/jobs/${lentJob.id}`;
      const lentDetail = async route => {
        const response = await route.fetch();
        await route.fulfill({ response, json: { ...await response.json(), ...lentAllocation,
          lent_placement: 'lent', lent_move: { at_ms: Date.now() - 60000, cpu_ids: ids(4, 15) } } });
      };
      const poolHost = { ...base, lent_pool: { cpus: ids(4, 15), size: 12, used: 2, mode: 'limit', jobs: [{ id: lentJob.id, cpus: lentJob.cpus }] }, disk_writes: { device: 'nvme0n1', written_today_bytes: 6100000000000, written_24h_bytes: 3400000000000, window_secs: 86400, approximate: true, warn_bytes: 6000000000000, level: 'warn', text: 'disk nvme0n1: written today 6.1 TB (approx., from the sampled hours) (warn at 6 TB), last ~24 h 3.4 TB, level warn' }, tla_cpus: ids(4, 15), general_cpus: ids(16, 31), waiting: [{ id: 'queue-1-clippy', waiting_for: 'the tests pool (12 of 16 CPUs admitted)' }],
        cpus: [...ids(4, 15), ...ids(16, 31)].map(id => ({ id, job: null, borrowed: false })),
        tests_pool: { cpus: ids(16, 31), size: 16, used: 12, mode: 'limit', jobs: poolJobs.map(job => ({ id: job.id, cpus: job.cpus })) } };
      const poolRoute = url => url.pathname === '/api/v1/hosts';
      const jobsRoute = url => url.pathname === '/api/v1/jobs';
      const poolHosts = route => route.fulfill({ json: [poolHost] });
      const poolList = route => route.fulfill({ json: [...poolJobs, lentJob, { ...line(gate), id: 'queue-1-clippy', name: 'clippy', position: 1, queued_s_ago: 95 }] });
      await page.route(poolRoute, poolHosts);
      await page.route(jobsRoute, poolList);
      await page.route(lentDetailRoute, lentDetail);
      for (const width of [400, 900, 1440]) {
        for (const theme of ['light', 'dark']) {
          await page.setViewportSize({ width, height: 900 });
          await page.emulateMedia({ colorScheme: theme });
          await page.goto('http://127.0.0.1:8080/hosts', { waitUntil: 'domcontentloaded' });
          await page.getByRole('heading', { name: 'Hosts and ledger' }).waitFor({ timeout: 120000 });
          await page.getByText('tests pool 16–31: 12 of 16 CPUs declared · 0 overbooked · limit', { exact: true }).waitFor({ timeout: 120000 });
          await page.getByText('lent pool 4–15: 2 of 12 CPUs declared · limit', { exact: true }).waitFor({ timeout: 120000 });
          if (width >= 900) {
            const wide = await page.evaluate(() => [document.documentElement, ...document.querySelectorAll('.overflow-x-auto')].filter(el => el.scrollWidth > el.clientWidth).length);
            if (wide) throw new Error(`the Hosts page with a tests pool scrolls sideways at ${width}px (${wide} elements)`);
          }
          await page.getByText('Workflow: ci.yml', { exact: true }).waitFor();
          const file = `hosts-pool-${width}-${theme}.png`;
          await page.screenshot({ path: `/shots/${file}`, fullPage: true });
          console.log(file);
          if (width !== 900) {
            await page.goto(`http://127.0.0.1:8080/jobs/${lentJob.id}`, { waitUntil: 'domcontentloaded' });
            await page.getByText('CPU reservation: lent pool', { exact: true }).waitFor();
            await page.getByText('CPU placement: confirmed on lent TLA CPUs', { exact: true }).waitFor();
            await page.getByText(/Lent pool moved at .* to CPUs 4, 5, 6/).waitFor();
            const jobFile = `job-lent-ci-${width}-${theme}.png`;
            await page.screenshot({ path: `/shots/${jobFile}`, fullPage: true });
            console.log(jobFile);
          }
        }
      }
      await page.unroute(poolRoute, poolHosts);
      await page.unroute(jobsRoute, poolList);
      await page.unroute(lentDetailRoute, lentDetail);
    }
    // The Ended jobs page with a few outcomes: passed, failed with an explanation, as expected, error. The history list is replaced, and one TLA job's detail.
    const now = Date.now();
    const ago = ms => new Date(now - ms).toISOString();
    const done = (id, name, outcome, over = {}) => ({ ...gate, id, name, state: 'ended', outcome, live: false, note: null, cpu_ids: [], elapsed_s: 95, ended_at: ago(600000), peak_mem_gib: 1.2, ...over });
    const checked = done('3fa9c0de51b24c68aa10bd2e7f4c9a13', 'model', 'passed', { kind: 'tla', spec: 'Demo', size: 'small', expected: 'TypeOK is violated', elapsed_s: 4310, cpu_ids: [0, 1, 2, 3], ended_at: ago(120000) });
    const ended = [
      checked,
      done('lint-ok', 'lint', 'passed', { written_bytes: 1610612736, ended_at: ago(300000) }),
      done('tests-red', 'unit tests', 'failed', { written_bytes: 0, exit_code: 12, note: 'step "integration" failed', elapsed_s: 612, ended_at: ago(2 * 3600000) }),
      done('build-err', 'build', 'error', { note: 'host lost; resubmit the job', elapsed_s: 40, ended_at: ago(5 * 3600000) }),
      done('slow-time', 'slow check', 'timeout', { elapsed_s: 3600, ended_at: ago(26 * 3600000) }),
      ...Array.from({ length: 9 }, (_, i) => done(`old-${i}`, `nightly ${i}`, 'passed', { ended_at: ago((3 + i) * 86400000) })),
    ];
    const tlaDetail = { ...checked, attempt_number: 1, steps: [], series: [], last_output_s_ago: null, peak_mem_gib: 1.2, tla: { running_s: 4310, cap_s: 7200, levels: [], progress: { depth: 14, generated: 30000000, distinct: 12400000, queue: 0, estimate: { state: 'withheld', reason: 'finished' } }, estimate_note: null, coarse: false, probe: null } };
    const history = route => { const q = new URL(route.request().url()).searchParams; const at = Number(q.get('offset') ?? 0); return route.fulfill({ json: { total: ended.length, jobs: ended.slice(at, at + Number(q.get('limit') ?? ended.length)).map(named) } }); };
    const detail = route => route.fulfill({ json: tlaDetail });
    await page.route(url => url.pathname === '/api/v1/history', history);
    await page.route(url => url.pathname === `/api/v1/jobs/${checked.id}`, detail);
    for (const width of [400, 1440]) {
      for (const theme of ['light', 'dark']) {
        await page.setViewportSize({ width, height: 900 });
        await page.emulateMedia({ colorScheme: theme });
        await page.goto('http://127.0.0.1:8080/ended', { waitUntil: 'domcontentloaded' });
        await page.getByRole('region', { name: 'Ended jobs' }).waitFor({ timeout: 120000 });
        await page.getByText('distinct', { exact: true }).first().waitFor({ timeout: 120000 });
        const file = `ended-${width}-${theme}.png`;
        await page.screenshot({ path: `/shots/${file}`, fullPage: true });
        console.log(file);
      }
    }
    // Stats overview and details share the same fixture, filtered by kind and project.
    const stat = (kind, name, over) => ({ kind, name, latest_job: 'job-1', runs: 5, outcomes: { passed: 5 }, declared_gib: 8, peak_max_gib: 1.3, peak_median_gib: 1, peak_p95_gib: 1.25, ratio: 8 / 1.3, cpus: 2, peak_cpus_max: 1.5, running_s: { median: 600, p95: 900, max: 1000 }, cap_s: null, wait_s: { median: 30, p95: 125, max: 200 }, waste_gib_h: 1.1, ...over });
    const totals = { runs: 20, reserved_gib_h: 412.3, used_gib_h: 81.5, unused_share: 0.802, reserved_cpu_h: 63.4, used_cpu_h: 21.2, idle_cpu_h: 190.2, cpus: 16, hours: 24, memory_bound: 0.31, cpu_bound: 0.05 };
    const gauge = (mean, max) => ({ mean, max });
    const allocation = { host: 'host', scope: 'host', since: ago(86400000), used_cpu_millis: gauge(3200, 8000), used_memory: gauge(8589934592, 17179869184), declared_cpus: gauge(12, 20), declared_memory_mib: gauge(32768, 49152), ratio: gauge(1.2, 1.5), cpu_waiting: gauge(1, 3), memory_waiting: gauge(0, 1), reclaims: 2, freezes: 0, frozen_usec: 0 };
    const metrics = { sampled_memory_gib_h: 83.2, host_totals: [{ host: 'host', cpu_hours: 21.2, memory_gib_hours: 83.2, throttled_seconds: 130 }], samples_since: allocation.since, sample_hosts: [{ host: 'host', since: allocation.since }], allocations_since: allocation.since, throttled_seconds: 130, allocations: [allocation, { ...allocation, scope: 'tests', cpu_waiting: null, memory_waiting: null }] };
    metrics.pool_totals = [
      { host: 'host', pool: 'tests', since: ago(36000000), cpu_hours: 14.7, memory_gib_hours: 53.1, throttled_seconds: 95 },
      { host: 'host', pool: 'lent', since: ago(18000000), cpu_hours: 2.3, memory_gib_hours: 8.6, throttled_seconds: null },
    ];
    const answer = { window: 'all', runs: 25, totals, metrics, sizes: [stat('tla', 'small', { runs: 8, outcomes: { passed: 4, oom: 4 }, declared_gib: 2, peak_max_gib: 2, ratio: 1, cap_s: 300 }), stat('tla', 'big', { runs: 2 }), stat('container', 'container', { runs: 15, outcomes: { passed: 15 } })].map(({ kind, latest_job, name, ...rest }) => ({ size: name, ...rest })), names: [
      stat('container', 'gate', {}),
      stat('container', 'lint', { runs: 12, outcomes: { passed: 11, failed: 1 }, declared_gib: 1, peak_max_gib: 0.6, peak_median_gib: 0.5, peak_p95_gib: 0.6, ratio: 1 / 0.6, waste_gib_h: 0.1 }),
      stat('tla', 'model', { runs: 3, outcomes: { paused: 3 }, declared_gib: 4, peak_max_gib: 3.5, peak_median_gib: 3.4, peak_p95_gib: 3.5, ratio: 4 / 3.5, running_s: { median: 300, p95: 300, max: 301 }, cap_s: 300, wait_s: null, waste_gib_h: 0.04 }),
      stat('quint', 'lease', { outcomes: { passed: 1, oom: 4 }, declared_gib: 2, peak_max_gib: 2, peak_median_gib: 2, peak_p95_gib: 2, ratio: 1, cpus: 1, waste_gib_h: 0, wait_s: { median: 400, p95: 900, max: 900 } }),
    ] };
    const byProject = [
      ...answer.names.map(row => ({ ...row, project: 'wrq' })),
      { ...answer.names[0], project: 'demo ci', waste_gib_h: 0.2 },
      { ...answer.names[2], project: 'demo', name: 'demo model', runs: 2, outcomes: { passed: 2 } },
    ];
    answer.overview = byProject.map(row => row.kind === 'container' ? row : {
      ...row, name: null, declared_gib: null, peak_max_gib: null, peak_median_gib: null, peak_p95_gib: null, ratio: null,
    });
    answer.choices = { projects: ['demo', 'demo ci', 'wrq'], kinds: ['container', 'quint', 'tla'], truncated: false };
    await page.route(url => url.pathname === '/api/v1/stats', route => {
      const query = new URL(route.request().url()).searchParams;
      const kind = query.get('kind');
      const project = query.get('project');
      const matches = row => (kind === null || row.kind === kind) && (project === null || row.project === project);
      const overview = answer.overview.filter(matches);
      const names = byProject.filter(matches).map(({ project, ...row }) => row);
      return route.fulfill({ json: { ...answer, overview, names } });
    });
    for (const width of [1440, 400]) {
      for (const theme of ['light', 'dark']) {
        await page.setViewportSize({ width, height: 900 });
        await page.emulateMedia({ colorScheme: theme });
        await page.goto('http://127.0.0.1:8080/stats', { waitUntil: 'domcontentloaded' });
        const overview = page.getByRole('region', { name: 'Job overview' });
        await overview.getByText('wrq', { exact: true }).first().waitFor({ timeout: 120000 });
        if (width === 1440 && await overview.locator('table').evaluate((table) => table.scrollWidth > table.parentElement.clientWidth)) {
          throw new Error('the job overview scrolls sideways at 1440px');
        }
        const file = `stats-${width}-${theme}.png`;
        await page.screenshot({ path: `/shots/${file}`, fullPage: true });
        console.log(file);
        await page.goto('http://127.0.0.1:8080/stats/tla/wrq', { waitUntil: 'domcontentloaded' });
        const models = page.getByRole('region', { name: 'TLA job names' });
        await models.getByRole('link', { name: 'model', exact: true }).waitFor({ timeout: 120000 });
        if (await models.getByRole('link', { name: 'demo model', exact: true }).count()) {
          throw new Error('the wrq TLA details show a model from another project');
        }
        const modelFile = `stats-tla-wrq-${width}-${theme}.png`;
        await page.screenshot({ path: `/shots/${modelFile}`, fullPage: true });
        console.log(modelFile);
        await page.goto('http://127.0.0.1:8080/stats/job/wrq/gate', { waitUntil: 'domcontentloaded' });
        await page.getByRole('region', { name: 'gate', exact: true }).getByText(/could declare 3 GiB/).waitFor({ timeout: 120000 });
        const detailFile = `stats-job-${width}-${theme}.png`;
        await page.screenshot({ path: `/shots/${detailFile}`, fullPage: true });
        console.log(detailFile);
      }
    }
    // The top bar: the Host config icon button sits at the right end, inside the viewport, and from 900 px on in the row of the tabs.
    for (const width of [1440, 900, 400]) {
      await page.setViewportSize({ width, height: 900 });
      await page.emulateMedia({ colorScheme: 'light' });
      await page.goto('http://127.0.0.1:8080/config', { waitUntil: 'domcontentloaded' });
      const button = page.getByRole('link', { name: 'Host config' });
      await button.waitFor({ timeout: 120000 });
      const at = await button.boundingBox();
      const tab = await page.getByRole('link', { name: 'Hosts', exact: true }).boundingBox();
      if (!at || !tab || at.x < 0 || at.x + at.width > width || (width >= 900 && Math.abs(at.y - tab.y) > 20)) {
        throw new Error(`the Host config button at ${width}px: ${JSON.stringify(at)}, the Hosts tab ${JSON.stringify(tab)}`);
      }
      const file = `bar-${width}.png`;
      await page.locator('header').screenshot({ path: `/shots/${file}` });
      console.log(file);
    }
    await require('./shots-header')(browser);
  } finally { await browser.close(); }
})().catch(error => { console.error(error); process.exitCode = 1; });
