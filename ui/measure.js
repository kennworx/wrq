// PROTOTYPE, throwaway: injected into a page of either spike app; drives the log viewer through the shared element ids.
(() => {
  if (window.__bench) return;
  const $ = (s) => document.querySelector(s);
  const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
  const API = window.location.origin;
  const lt = [];
  try { new PerformanceObserver((l) => lt.push(...l.getEntries().map((e) => e.duration))).observe({ entryTypes: ["longtask"] }); } catch (e) {}
  const rows = () => document.querySelectorAll(".log-row");
  const mem = () => (performance.memory ? Math.round((performance.memory.usedJSHeapSize / 1048576) * 10) / 10 : null);
  const visible = () => {
    const s = $("#log-scroller"); if (!s) return [];
    const r = s.getBoundingClientRect();
    return [...rows()].filter((el) => { const b = el.getBoundingClientRect(); return b.bottom > r.top && b.top < r.bottom; });
  };
  async function until(fn, timeout = 20000) {
    const t0 = performance.now();
    while (performance.now() - t0 < timeout) { try { if (fn()) return Math.round(performance.now() - t0); } catch (e) {} await sleep(8); }
    return null;
  }
  function frames(ms, onFrame) {
    return new Promise((res) => {
      const d = []; let last = performance.now(); const t0 = last;
      const f = (t) => { d.push(t - last); last = t; onFrame && onFrame(t - t0); if (t - t0 < ms) requestAnimationFrame(f); else res(d); };
      requestAnimationFrame(f);
    });
  }
  const stats = (d) => {
    const s = [...d].sort((a, b) => a - b); const q = (p) => s[Math.min(s.length - 1, Math.floor(p * s.length))];
    return { frames: d.length, p50: +q(0.5).toFixed(1), p95: +q(0.95).toFixed(1), max: +s[s.length - 1].toFixed(1), over50: d.filter((x) => x > 50).length };
  };
  function setInput(el, v) {
    const set = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(el), "value").set;
    set.call(el, String(v)); el.dispatchEvent(new Event("input", { bubbles: true })); el.dispatchEvent(new Event("change", { bubbles: true }));
  }
  const needles = () => new Set(visible().map((el) => (el.textContent.match(/needle-\d+/) || [])[0]).filter(Boolean));
  const following = () => { const f = $("#log-follow"); return !!f && (f.getAttribute("aria-pressed") === "true" || f.checked === true); };
  const atBottom = () => { const s = $("#log-scroller"); return s.scrollHeight - s.clientHeight - s.scrollTop < 40; };
  const info = () => { const s = $("#log-scroller"); return { rows: rows().length, visibleRows: visible().length, nodes: document.querySelectorAll("*").length, heapMiB: mem(), scrollHeight: s && s.scrollHeight, clientHeight: s && s.clientHeight, count: $("#log-count") && $("#log-count").textContent.trim() }; };

  window.__bench = {
    info,
    ready: () => until(() => rows().length > 0 && visible().length > 0, 30000),
    async scroll(ms) {
      const s = $("#log-scroller"); const total = s.scrollHeight - s.clientHeight; const lt0 = lt.length; let blank = 0; s.scrollTop = 0; await sleep(200);
      const d = await frames(ms, (t) => { s.scrollTop = Math.min(1, t / ms) * total; if (visible().length < Math.floor(s.clientHeight / 40)) blank++; });
      const l = lt.slice(lt0);
      const settleMs = await until(() => visible().length >= Math.floor(s.clientHeight / 40), 10000);
      return { ...stats(d), blankFrames: blank, settleMsAfterStop: settleMs, longtasks: l.length, longtaskMs: Math.round(l.reduce((a, b) => a + b, 0)), after: info() };
    },
    // A realistic wheel or drag: a fixed number of pixels per frame from a point inside the log.
    async scrollRate(pxPerFrame, ms, startFrac) {
      const s = $("#log-scroller"); const total = s.scrollHeight - s.clientHeight; s.scrollTop = Math.floor(total * startFrac); await sleep(600);
      const lt0 = lt.length; let blank = 0; let blankRun = 0; let maxBlankRun = 0;
      const d = await frames(ms, () => { s.scrollTop = s.scrollTop + pxPerFrame; if (visible().length < Math.floor(s.clientHeight / 40)) { blank++; blankRun++; maxBlankRun = Math.max(maxBlankRun, blankRun); } else blankRun = 0; });
      const l = lt.slice(lt0);
      return { pxPerFrame, ...stats(d), blankFrames: blank, maxBlankRun, longtasks: l.length, longtaskMs: Math.round(l.reduce((a, b) => a + b, 0)), after: info() };
    },
    // Content correctness: the first visible row's line number against where the scrollbar says we are (20 px rows).
    lineOf(el) { const d = el.getAttribute("data-line"); if (d) return Number(d); const n = el.querySelector(".n"); return n ? Number(n.textContent) : NaN; },
    wrongNow() { const s = $("#log-scroller"); const v = visible(); if (!v.length) return true; const first = this.lineOf(v[0]); const want = Math.floor(s.scrollTop / 20) + 1; return !(Math.abs(first - want) <= 60); },
    async scrollV(ms) {
      const s = $("#log-scroller"); const total = s.scrollHeight - s.clientHeight; s.scrollTop = 0; await sleep(300); const lt0 = lt.length; let wrong = 0;
      const d = await frames(ms, (t) => { s.scrollTop = Math.min(1, t / ms) * total; if (this.wrongNow()) wrong++; });
      const settle = await until(() => !this.wrongNow(), 10000);
      const l = lt.slice(lt0);
      return { speedPxPerFrame: Math.round(total / (ms / 16.7)), ...stats(d), wrongContentFrames: wrong, settleMsAfterStop: settle, longtasks: l.length, after: info() };
    },
    async scrollRateV(pxPerFrame, ms, startFrac) {
      const s = $("#log-scroller"); const total = s.scrollHeight - s.clientHeight; s.scrollTop = Math.floor(total * startFrac); await sleep(800); const lt0 = lt.length; let wrong = 0, run = 0, maxRun = 0;
      const d = await frames(ms, () => { s.scrollTop = s.scrollTop + pxPerFrame; if (this.wrongNow()) { wrong++; run++; maxRun = Math.max(maxRun, run); } else run = 0; });
      const settle = await until(() => !this.wrongNow(), 10000);
      const l = lt.slice(lt0);
      return { pxPerFrame, ...stats(d), wrongContentFrames: wrong, maxWrongRun: maxRun, settleMsAfterStop: settle, longtasks: l.length };
    },
    async jump(line, expects) {
      const t0 = performance.now(); setInput($("#log-jump-input"), line); $("#log-jump-go").click();
      const ms = await until(() => visible().some((el) => expects.some((e) => el.textContent.includes(e))), 20000);
      return { jumpToLine: line, ms, after: info() };
    },
    async search(q) {
      setInput($("#log-search-input"), q); const t0 = performance.now(); $("#log-search-go").click();
      const countMs = await until(() => /\d/.test(($("#log-search-count") || {}).textContent || ""), 30000);
      const countText = ($("#log-search-count") || {}).textContent;
      const firstMs = await until(() => needles().size > 0, 20000);
      const before = [...needles()].join(",");
      const t1 = performance.now(); $("#log-search-next").click();
      const nextMs = await until(() => { const n = [...needles()].join(","); return n && n !== before; }, 20000);
      return { q, countMs, countText, firstMatchVisibleMs: firstMs, nextMs, after: info() };
    },
    async follow(ms) {
      const lt0 = lt.length; const h0 = mem(); const r0 = info();
      const d = await frames(ms, () => {});
      const l = lt.slice(lt0);
      const id = decodeURIComponent(window.location.pathname.split("/")[2]);
      const total = (await (await fetch(API + `/api/v1/jobs/${encodeURIComponent(id)}/log?from=0&count=0`)).json()).total;
      const shown = Number(((($("#log-count") || {}).textContent || "").match(/[\d,]+/) || ["0"])[0].replace(/,/g, ""));
      const lastRow = visible().slice(-1)[0];
      return { ...stats(d), longtasks: l.length, longtaskMs: Math.round(l.reduce((a, b) => a + b, 0)), heapStart: h0, heapEnd: mem(), rowsStart: r0.rows, rowsEnd: rows().length, atBottom: atBottom(), following: following(), serverTotal: total, shownTotal: shown, lag: total - shown, lastRow: lastRow && lastRow.textContent.slice(0, 40) };
    },
    async followToggle() {
      const s = $("#log-scroller"); const before = following(); s.scrollTop = Math.max(0, s.scrollTop - 3000); await sleep(600);
      const afterScrollUp = following(); const stayed = !atBottom();
      $("#log-follow").click(); const msBack = await until(() => atBottom(), 10000);
      return { followedBefore: before, followAfterScrollUp: afterScrollUp, leftBottom: stayed, returnedToBottomMs: msBack, followingNow: following() };
    },
  };
  return "bench installed";
})();
