// Exact before/after comparison: one fixed clock and fixture, independent of the live fixture server.
const { chromium } = require('playwright');
const fs = require('fs');

(async () => {
  const browser = await chromium.launch({ headless: true });
  try {
    fs.mkdirSync('/shots', { recursive: true });
    const page = await browser.newPage();
    const now = Date.UTC(2026, 10, 23, 12);
    await page.clock.setFixedTime(now);
    await page.addInitScript(() => { window.EventSource = class { addEventListener() {} close() {} }; });
    const branch = 'impl/687-job-cell-line-1-is-the-project-job-and-branch';
    const job = { id: 'fixed-job', name: 'gate', kind: 'container', state: 'ended', outcome: 'passed', priority: 5, source: { project: 'wrq', worktree: '/work/wrq', agent: null, branch }, forgejo: null, host: 'fixture', cpus: 2, cpu_ids: [0, 1], pool_size: null, mem_gib: 1, memory_note: null, queued_s_ago: 0, elapsed_s: 120, position: null, lines: 0, live: false, note: null, hold: null, pause_requested: false, stopping_s: null, pause: null, ended_at: new Date(now - 60000).toISOString(), peak_mem_gib: 1, container_count: 1 };
    const running = { ...job, id: 'running', name: 'test', state: 'running', outcome: null, ended_at: null, live: true, forgejo: { forge: 'github', project: 'team/demo', commit: '3a4b5c6d', run: 2739, ref: branch, run_url: 'https://git.example/runs/2739' } };
    const queued = { ...job, id: 'queued', name: 'lint', state: 'queued', outcome: null, ended_at: null, live: true, position: 1 };
    const jobs = [running, queued, job];
    const host = { host: 'fixture', tla_cpus: [], general_cpus: [0, 1], free_memory_mib: 1024, cpus: [{ id: 0, job: 'running', borrowed: false }, { id: 1, job: 'running', borrowed: false }], waiting: [{ id: 'queued', waiting_for: 'CPUs' }] };
    const detail = { ...job, attempt_number: 1, steps: [], series: [], last_output_s_ago: null, service: 'job', sidecars: [] };
    const buildDetail = { ...detail, name: 'test', attempt_number: 0, cpu_ids: [], elapsed_s: 0, peak_mem_gib: 0, container_count: null, has_build_log: true };
    const building = { ...buildDetail, id: 'image-building', state: 'queued', outcome: null, ended_at: null, live: true, position: 1, queued_s_ago: 760, build_waiting: 'building image (12 m 40 s, no output for 11 m)' };
    const failed = { ...buildDetail, id: 'image-failed', outcome: 'error', note: 'image build failed: command exited with code 1' };
    const totals = { runs: 1, reserved_gib_h: 1, used_gib_h: 0.5, unused_share: 0.5, reserved_cpu_h: 1, used_cpu_h: 0.5, idle_cpu_h: 1, cpus: 2, hours: 1, memory_bound: 0, cpu_bound: 0 };
    await page.route('**/api/**', async route => {
      const path = new URL(route.request().url()).pathname;
      const body = path === '/api/v1/jobs' ? jobs
        : path === '/api/v1/jobs/fixed-job' ? detail
        : path === '/api/v1/jobs/image-building' ? building
        : path === '/api/v1/jobs/image-failed' ? failed
        : /^\/api\/v1\/jobs\/image-(building|failed)\/build-log$/.test(path) ? { from: 0, total: 4, lines: [
          'Step 1/3 : FROM debian:bookworm-slim', 'Step 2/3 : COPY . /app', 'Step 3/3 : RUN make dependencies',
          path.includes('failed') ? 'make: *** [dependencies] Error 1' : 'Resolving dependencies…',
        ] }
        : /^\/api\/v1\/jobs\/(fixed-job|image-building|image-failed)\/log/.test(path) ? { from: 0, count: 0, total: 0, lines: [], streams: [], sequences: [], ended: true }
        : path === '/api/v1/status' ? { recovering: null, queue_hold: null, version: '0.1.0', usage: null }
        : path === '/api/v1/hosts' ? [host]
        : path === '/api/v1/history' ? { total: 1, jobs: [job] }
        : path === '/api/v1/stats' ? { window: 'all', runs: 0, names: [], sizes: [], totals, choices: { projects: ['wrq'], kinds: ['container'], truncated: false } }
        : {};
      await route.fulfill({ json: body });
    });
    const views = [
      ['running', '/', '[data-job="running"] td:first-child'],
      ['queue', '/', '[data-job="queued"] td:nth-child(2)'],
      ['hosts', '/hosts', 'tr.cpu-run td:nth-child(3)'],
      ['ended', '/ended', '[data-job="fixed-job"] td:first-child'],
      ['job', '/jobs/fixed-job', 'main section:first-of-type'],
    ];
    for (const [name, path, cell] of views) {
      for (const width of [400, 1440]) {
        for (const theme of ['light', 'dark']) {
          await page.setViewportSize({ width, height: 900 });
          await page.emulateMedia({ colorScheme: theme });
          await page.goto(`http://127.0.0.1:8080${path}`, { waitUntil: 'networkidle' });
          await page.addStyleTag({ content: '*, *::before, *::after { animation: none !important; transition: none !important; }' });
          const target = page.locator(cell).first();
          await target.waitFor({ timeout: 120000 });
          const full = `fixed-${name}-${width}-${theme}.png`;
          const crop = `fixed-cell-${name}-${width}-${theme}.png`;
          await page.screenshot({ path: `/shots/${full}`, fullPage: true, animations: 'disabled' });
          await target.screenshot({ path: `/shots/${crop}`, animations: 'disabled' });
          console.log(full);
          console.log(crop);
        }
      }
    }
    for (const id of ['image-building', 'image-failed']) {
      for (const width of [400, 1440]) {
        for (const theme of ['light', 'dark']) {
          await page.setViewportSize({ width, height: 900 });
          await page.emulateMedia({ colorScheme: theme });
          await page.goto(`http://127.0.0.1:8080/jobs/${id}`, { waitUntil: 'domcontentloaded' });
          await page.getByText('build: Step 3/3 : RUN make dependencies').waitFor();
          const file = `${id}-${width}-${theme}.png`;
          await page.screenshot({ path: `/shots/${file}`, fullPage: true, animations: 'disabled' });
          console.log(file);
        }
      }
    }
    // Keep the original fixed capture set used for the page-list comparison.
    for (const [name, path, ready] of [['jobs', '/', 'Running'], ['hosts', '/hosts', 'Hosts and ledger'], ['ended', '/ended', 'Ended jobs'], ['stats', '/stats', 'Host totals']]) {
      for (const width of [400, 1440]) {
        await page.setViewportSize({ width, height: 900 });
        await page.emulateMedia({ colorScheme: 'light' });
        await page.goto(`http://127.0.0.1:8080${path}`, { waitUntil: 'networkidle' });
        await page.addStyleTag({ content: '*, *::before, *::after { animation: none !important; transition: none !important; }' });
        await page.getByRole(name === 'hosts' ? 'heading' : 'region', { name: ready }).waitFor();
        const file = `fixed-${name}-${width}.png`;
        await page.screenshot({ path: `/shots/${file}`, fullPage: true, animations: 'disabled' });
        console.log(file);
      }
    }
  } finally { await browser.close(); }
})().catch(error => { console.error(error); process.exit(1); });
