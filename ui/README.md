# wrq web page

The queue and job page use the coordinator HTTP API. For development, run `pnpm install --frozen-lockfile` and `pnpm dev`; set `WRQ_API` to the coordinator URL for the Vite proxy. The runner image builds the page and serves it from the coordinator.

The tooling is Vite+ (`vp`, with Vite and Vitest from the catalog in `pnpm-workspace.yaml`, which the web build copies beside `package.json`). The Queue, format and log-cache tests that generate their inputs (fast-check) are `tests/*.property.test.ts`.

`just shots` checks the header in Chromium ([#1774](https://git.pve.local/sergey/wrq/issues/1774), 2026-12-10): on desktop, status text may wrap within its block, but the queue hold and Host config controls stay at the right end of the brand row. For example, a long disk report should move status text down, not leave the gear on a row by itself. At phone widths, the brand, compact status and controls share one row above the tabs ([#1781](https://git.pve.local/sergey/wrq/issues/1781), 2026-12-10). Tap status for memory and disk details. Running keeps CPU and time visible and puts slot, memory and writes under the job identity. A wrapped Updates tab or clipped table is a regression: run `WRQ_SHOTS_PHONE=1 just shots` for the 360/390 px checks and desktop header regression.

The log viewer uses 20-pixel rows, 200-record windows and a bounded cache. Chrome caps element height at roughly 33 million pixels, so the native scrollbar reaches its limit at about 1.6 million records. A scaled scrollbar is needed beyond that.

With a stream selected, line numbers refer to the filtered view. Searching or selecting a step restores both streams so that the server's unfiltered match and step indexes remain meaningful.
