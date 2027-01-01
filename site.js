// The pages work without this file. It adds copy buttons, the demos, the search and the filter,
// and it remembers the language that was chosen in the menu.
(() => {
  const root = document.documentElement;
  const words = JSON.parse(document.getElementById("words").textContent);
  const all = (what, from = document) => [...from.querySelectorAll(what)];
  const make = (tag, cls, text) => {
    const e = document.createElement(tag);
    if (cls) e.className = cls;
    if (text) e.textContent = text;
    return e;
  };

  // Language menu
  for (const link of all(".langs a")) {
    const keep = () => {
      try { localStorage.setItem("zex-lang", link.dataset.code); } catch { /* no storage */ }
    };
    link.addEventListener("click", keep);
    link.addEventListener("auxclick", keep);
  }
  const menu = document.querySelector(".langs details");
  document.addEventListener("click", (e) => { if (!menu.contains(e.target)) menu.open = false; });
  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape" && menu.open) { menu.open = false; menu.firstElementChild.focus(); }
  });

  // Copy buttons
  if (navigator.clipboard) {
    for (const box of all(".code:not(.printed)")) {
      const typed = all(".cmd", box); // without what the commands printed
      const bar = box.querySelector(".bar");
      if (!bar) continue;
      const button = make("button", "copy", words.copy);
      button.type = "button";
      bar.append(button);
      button.addEventListener("click", async () => {
        const text = typed.length ? typed.map((c) => c.textContent).join("\n") : box.querySelector("pre").textContent;
        await navigator.clipboard.writeText(text.trimEnd() + "\n");
        button.textContent = words.copied;
        setTimeout(() => { button.textContent = words.copy; }, 1500);
      });
    }
  }

  // Demos start when they are seen
  const seen = (what, share, then) => {
    const watch = new IntersectionObserver((list) => {
      for (const one of list) if (one.isIntersecting) { watch.unobserve(one.target); then(one.target); }
    }, { threshold: share });
    for (const e of what) watch.observe(e);
  };

  // Every letter becomes a span, so that typing only changes opacity
  const letters = (step) => {
    const found = [];
    const texts = [];
    const walk = document.createTreeWalker(step, NodeFilter.SHOW_TEXT);
    while (walk.nextNode()) texts.push(walk.currentNode);
    for (const text of texts) {
      const parts = [...text.data].map((c) => make("span", "ch", c));
      text.replaceWith(...parts);
      found.push(...parts);
    }
    return found;
  };

  const play = (demo) => {
    const run = (demo.run = (demo.run || 0) + 1);
    const wait = (ms) => new Promise((go, stop) => setTimeout(() => (demo.run === run ? go() : stop()), ms));
    const steps = all(".step", demo).sort((a, b) => a.dataset.n - b.dataset.n);
    demo.classList.remove("done");
    for (const e of all(".on, .cur", demo)) e.classList.remove("on", "cur");
    (async () => {
      await wait(600);
      for (const step of steps) {
        const typed = step.classList.contains("type");
        if (typed) step.chars ||= letters(step);
        step.classList.add("on");
        if (typed) {
          let last;
          for (const ch of step.chars) {
            last?.classList.remove("cur");
            ch.classList.add("on", "cur");
            last = ch;
            if (ch.textContent !== " ") await wait(34);
          }
          await wait(380);
          last?.classList.remove("cur");
        } else {
          await wait(step.dataset.wait || 0);
        }
      }
      demo.classList.add("done");
    })().catch(() => { /* played again before the end */ });
  };

  if (root.classList.contains("anim")) {
    const demos = all(".demo");
    seen(demos, 0.25, play);
    for (const demo of demos) {
      const controls = make("div", "controls");
      const again = make("button", "control", words.replay);
      again.type = "button";
      again.addEventListener("click", () => play(demo));
      controls.append(again);
      demo.querySelector("figcaption").append(controls);
    }
  }

  // Install page: one system at a time. Without this file all three are there, one below the other.
  const systems = all(".os");
  if (systems.length) {
    const row = make("div", "switch");
    const hints = (navigator.userAgentData?.platform || navigator.platform || "").toLowerCase();
    const buttons = systems.map((s) => {
      const b = make("button", "", { mac: "macOS", linux: "Linux", windows: "Windows" }[s.dataset.os]);
      b.type = "button";
      b.addEventListener("click", () => show(s));
      row.append(b);
      return b;
    });
    const show = (one) => systems.forEach((s, i) => {
      s.hidden = s !== one;
      buttons[i].setAttribute("aria-pressed", s === one);
    });
    const linked = () => {
      const to = location.hash && document.getElementById(location.hash.slice(1));
      const s = to && to.closest(".os");
      if (s) { show(s); to.scrollIntoView(); }
      return Boolean(s);
    };
    row.setAttribute("role", "group");
    row.setAttribute("aria-label", words.system);
    document.querySelector(".systems").append(row);
    show(systems[hints.startsWith("win") ? 2 : /linux|x11/.test(hints) ? 1 : 0]);
    linked();
    addEventListener("hashchange", linked);
  }

  // Docs: the page that is open is in sight in a long list of chapters
  for (const a of all('aside.side a[aria-current="page"]')) {
    const list = a.closest("aside");
    const at = a.getBoundingClientRect(), box = list.getBoundingClientRect();
    if (at.bottom > box.bottom || at.top < box.top) list.scrollTop += at.top - box.top - box.height / 3;
  }

  // Docs: which section is being read
  const toc = new Map(all(".toc a").map((a) => [decodeURIComponent(a.hash.slice(1)), a]));
  if (toc.size) {
    const heads = [...toc.keys()].map((id) => document.getElementById(id));
    let asked = false;
    const mark = () => {
      asked = false;
      let now = heads[0];
      for (const h of heads) if (h.offsetParent && h.getBoundingClientRect().top < 140) now = h;
      for (const [id, a] of toc) a.classList.toggle("here", id === now.id);
    };
    addEventListener("scroll", () => { if (!asked) { asked = true; requestAnimationFrame(mark); } }, { passive: true });
    mark();
  }

  // Docs: search. The index is a file of this site and is loaded on the first use.
  let index;
  const get = (list) => Promise.all(list.map((u) => fetch(u).then((r) => r.json()))).then((l) => l.flat());
  const load = () => (index ||= (async () => {
    const own = await get(words.index);
    if (!words.also) return own;
    // Chapters that are in English on the pages of this language
    const [english, folder] = words.also;
    const page = (url) => url.split("#")[0];
    const have = new Set(own.map(([, , url]) => page(url)));
    const more = (await get([english])).map(([title, of, url, text]) => [title, of, folder + url, text]);
    return own.concat(more.filter(([, , url]) => !have.has(page(url))));
  })());
  all(".search").forEach((box, i) => {
    const label = make("label", "", words.search);
    const input = make("input");
    const found = make("div", "found");
    input.type = "search";
    input.id = label.htmlFor = "search" + i;
    input.autocomplete = "off";
    found.setAttribute("aria-live", "polite");
    box.append(label, input, found);
    input.addEventListener("focus", load, { once: true });
    input.addEventListener("input", async () => {
      const asked = input.value;
      const parts = asked.toLowerCase().split(/\s+/).filter(Boolean);
      if (!parts.length) return found.replaceChildren();
      const hits = [];
      for (const [title, page, url, text] of await load()) {
        const both = (title + " " + page + " " + text).toLowerCase();
        if (!parts.every((p) => both.includes(p))) continue;
        hits.push([parts.filter((p) => title.toLowerCase().includes(p)).length, title, page, url, text]);
      }
      if (input.value !== asked) return;
      hits.sort((a, b) => b[0] - a[0]);
      const list = make("ul");
      for (const [, title, page, url, text] of hits.slice(0, 10)) {
        const item = make("li");
        const link = make("a");
        const at = Math.max(0, text.toLowerCase().indexOf(parts[0]) - 30);
        link.href = url;
        link.append(make("b", "", title), make("span", "", page));
        if (text) link.append(make("span", "", (at ? "… " : "") + text.slice(at, at + 90) + (text.length > at + 90 ? " …" : "")));
        item.append(link);
        list.append(item);
      }
      found.replaceChildren(make("p", "", hits.length ? `${words.found} ${hits.length}` : words.nothing), list);
    });
  });
  document.addEventListener("keydown", (e) => {
    if (e.key !== "/" || e.ctrlKey || e.metaKey || e.altKey || e.target.closest("input, textarea")) return;
    const input = all(".search input").find((x) => x.offsetParent);
    if (input) { e.preventDefault(); input.focus(); }
  });
  for (const a of all(".drawer a")) a.addEventListener("click", () => { a.closest("details").open = false; });

  // Error codes: filter
  const filter = document.querySelector(".filter");
  if (filter) {
    const label = make("label", "", words.filter);
    const input = make("input");
    const count = make("p");
    input.type = "search";
    input.id = label.htmlFor = "filter";
    count.setAttribute("aria-live", "polite");
    filter.append(label, input, count);
    const entries = all(".entry").map((e) => [e, document.getElementById("i-" + e.id), e.textContent.toLowerCase()]);
    const groups = all(".group");
    const apply = () => {
      const parts = input.value.toLowerCase().split(/\s+/).filter(Boolean);
      let shown = 0;
      for (const [entry, item, text] of entries) {
        const yes = parts.every((p) => text.includes(p));
        entry.hidden = item.hidden = !yes;
        shown += yes;
      }
      for (const g of groups) g.hidden = !g.querySelector("li:not([hidden])");
      count.textContent = `${shown} / ${entries.length}`;
    };
    input.addEventListener("input", apply);
    apply();
  }
})();
