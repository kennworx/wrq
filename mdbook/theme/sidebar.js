// mdBook adds the active page's heading tree on DOMContentLoaded, before this listener.
document.addEventListener('DOMContentLoaded', () => {
  const sidebar = document.querySelector('#mdbook-sidebar');
  const active = sidebar.querySelector('a.active');
  // The print view has no active page. Its chapter titles and the sidebar's
  // chapter links follow the same SUMMARY order, including unnumbered pages.
  const chapters = active ? [active] : sidebar.querySelectorAll(
    '.chapter-item > .chapter-link-wrapper > a[href]:first-child'
  );
  if (chapters.length !== document.querySelectorAll('main h1 > a.header').length) return;

  const outline = sidebar.querySelectorAll('.header-in-summary');
  let chapter = 0;
  let section = 0;
  const stack = [];
  for (const title of document.querySelectorAll('main :is(h1,h2,h3,h4,h5,h6) > a.header')) {
    const level = Number(title.parentElement.tagName[1]);
    if (level === 1) {
      const prefix = chapters[chapter++].querySelector('strong[aria-hidden]');
      stack.length = 0;
      if (prefix) stack.push({level, number: prefix.textContent, count: 0});
      continue;
    }
    if (!stack.length) continue;

    // Skipped heading levels do not introduce empty sections.
    while (stack.at(-1).level >= level) stack.pop();
    const parent = stack.at(-1);
    const number = `${parent.number}${++parent.count}.`;
    stack.push({level, number, count: 0});

    for (const link of [title, outline[section++]]) {
      if (!link) continue;
      const first = link.firstChild;
      if (first?.nodeType === Node.TEXT_NODE) first.data = first.data.replace(/^\d+\.\s+/, '');
      const label = document.createElement('strong');
      label.setAttribute('aria-hidden', 'true');
      label.textContent = number;
      link.prepend(label, ' ');
    }
  }
});
