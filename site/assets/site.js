"use strict";
const $ = (s, at = document) => at.querySelector(s);
const $$ = (s, at = document) => [...at.querySelectorAll(s)];

for (const b of $$("[data-copy]")) {
  b.addEventListener("click", async () => {
    const said = $("em", b);
    try {
      await navigator.clipboard.writeText(b.dataset.copy);
      said.textContent = "copied";
    } catch {
      said.textContent = "select it";
    }
    setTimeout(() => (said.textContent = "copy"), 1500);
  });
}

// The pictures (pixels.js).
const still = Pixels.calm;
for (const c of $$("canvas[data-scene]")) if (["all", "first", "restart"].includes(c.dataset.scene)) Spawn(c, c.dataset.scene);

// The cluster on the home page: a server goes quiet, its web copy is replaced,
// its job isn't. The 30 seconds of silence take 4 here.
const cluster = $("canvas[data-scene=cluster]");
if (cluster) {
  const view = Machines(cluster), web = (id) => ({ id, size: 0.22, kind: "run" }), job = (id) => ({ id, size: 0.4, kind: "job" });
  let t = 0;
  const show = () => {
    const lost = t >= 4 && t < 12;
    view.set({
      on: true, waiting: 0,
      servers: [
        { name: "server a", note: "", state: "ok", blocks: [web(1), web(2)] },
        { name: "server b", note: lost ? "silent" : "", state: lost ? "lost" : "ok", blocks: t < 12 ? [web(3), job(4)] : [job(4)] },
        { name: "server c", note: "", state: "ok", blocks: t >= 8 ? [web(5), web(6)] : [web(5)] },
      ],
    });
  };
  if (still) t = 9;
  show();
  if (!still) {
    let seen = false;
    new IntersectionObserver(([e]) => (seen = e.isIntersecting)).observe(cluster);
    setInterval(() => {
      if (!seen || document.hidden) return;
      t = (t + 0.5) % 17;
      if ([0, 4, 8, 12].includes(t)) show();
      ["a", "b", "c"].forEach((n, i) => t % 2 === i * 0.5 && view.pulse("server " + n));
    }, 500);
  }
}

// What examples/service.rn does, slowed down: 500 jobs, two workers, and a
// crash on every 50th job. The restarted worker carries on with the next job.
const tree = $("[data-tree]");
if (tree) {
  const row = (r) => $(`[data-r="${r}"]`, tree);
  let jobs = 148, restarts = [1, 1], crashed = -1, rest = 0, paused = still;
  const log = $("[data-log]", tree);
  const state = (r, cls, text) => {
    row(r).className = cls;
    $("span", row(r)).textContent = text;
  };
  const done = () => jobs >= 500 && crashed < 0;
  const draw = () => {
    view.set({ left: (500 - jobs) / 500, crashed, done: done() });
    $("[data-jobs]", tree).textContent = jobs;
    $("[data-restarts]", tree).textContent = restarts[0] + restarts[1];
    $("[data-running]", tree).textContent = done() ? 0 : crashed < 0 ? 5 : 4;
    for (const r of ["main", "pool", "ticker"]) state(r, done() ? "end" : "", done() ? "done" : "running");
    for (const w of [0, 1]) {
      const bad = crashed === w;
      state("w" + w, bad ? "crash" : done() ? "end" : "", bad ? "crashed" : done() ? "done" : "running");
      row("w" + w).lastElementChild.textContent = restarts[w];
    }
  };

  // The picture: jobs leave the queue for a worker, and a crashed worker is
  // unplugged until it's restarted.
  const view = Queue($("canvas[data-scene=pool]", tree));

  const tick = () => {
    if (paused || document.hidden) return;
    if (crashed >= 0) {
      if (--rest > 0) return;
      restarts[crashed]++;
      for (const l of log.children) l.className = "";
      const li = document.createElement("li");
      li.className = "new";
      li.textContent = `restart: crash: division by zero (line 21), restart ${restarts[crashed]} of 100`;
      log.append(li);
      while (log.children.length > 4) log.firstChild.remove();
      crashed = -1;
    } else if (jobs >= 500) {
      if (++rest > 30) {
        jobs = 0;
        rest = 0;
        restarts = [0, 0];
        log.replaceChildren();
      }
    } else {
      jobs++;
      view.send(jobs & 1);
      if (jobs % 50 === 0) {
        crashed = (jobs / 50) % 2;
        rest = 9;
      }
    }
    draw();
  };
  const pause = $("[data-pause]", tree);
  const label = () => {
    pause.textContent = paused ? "Play" : "Pause";
    pause.setAttribute("aria-pressed", paused);
    view.pause(paused);
  };
  pause.addEventListener("click", () => {
    paused = !paused;
    label();
  });
  label();
  draw();
  setInterval(tick, 90);
}

// Sections below the first screen fade in once as they come into view.
if (!still) {
  const show = new IntersectionObserver((seen) => {
    for (const e of seen)
      if (e.isIntersecting) {
        e.target.classList.add("shown");
        show.unobserve(e.target);
      }
  }, { rootMargin: "0px 0px -8% 0px" });
  for (const s of $$("main > section, .figs"))
    if (s.getBoundingClientRect().top > innerHeight) {
      s.classList.add("later");
      show.observe(s);
    }
}

const reach = $("canvas[data-scene=access]"), access = reach && Access(reach);
const caps = $("[data-caps]");
if (caps) {
  const box = $("[data-result]", caps);
  const fine = $("p", box).textContent;
  for (const b of $$("[data-v]", caps)) {
    b.addEventListener("click", () => {
      const ok = b.dataset.v === "good";
      for (const o of $$("[data-v]", caps)) o.setAttribute("aria-pressed", o === b);
      $("[data-path]", caps).textContent = ok ? caps.dataset.good : caps.dataset.bad;
      access.set(ok);
      box.className = "result " + (ok ? "ok" : "bad");
      $("p", box).textContent = ok ? fine : caps.dataset.denied;
    });
  }
}

const policy = $("[data-policy]");
if (policy) {
  const does = { never: ["Fails the block", "Fails the block", "Done"], "on-error": ["Restarts", "Restarts", "Done"], always: ["Restarts", "Restarts", "Restarts"] };
  const show = (p) => {
    for (const b of $$("[data-p]", policy)) b.setAttribute("aria-pressed", b.dataset.p === p);
    does[p].forEach((t, i) => {
      const dd = $(`[data-o="${i}"]`, policy);
      dd.textContent = t;
      dd.className = t === "Restarts" ? "yes" : t === "Done" ? "" : "no";
    });
  };
  for (const b of $$("[data-p]", policy)) b.addEventListener("click", () => show(b.dataset.p));
  show("on-error");
}

// On small screens the list of pages starts closed.
const side = $(".side");
if (side && matchMedia("(max-width: 860px)").matches) side.open = false;

const input = $(".search input");
if (input) {
  const list = $("#found");
  let loading;
  const load = () =>
    (loading ??= new Promise((done, fail) => {
      const s = document.createElement("script");
      s.src = "../assets/search.js";
      s.onload = done;
      s.onerror = fail;
      document.head.append(s);
    }));
  const esc = (s) => s.replace(/[&<>"]/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" })[c]);
  const find = async () => {
    const words = input.value.toLowerCase().split(/\s+/).filter(Boolean);
    list.hidden = !words.length;
    if (!words.length) return;
    await load();
    const hits = [];
    for (const e of window.SEARCH) {
      const [t, x] = [e.t.toLowerCase(), e.x.toLowerCase()];
      if (!words.every((w) => t.includes(w) || x.includes(w) || e.g.toLowerCase().includes(w))) continue;
      const score = words.reduce((n, w) => n + (t === w ? 9 : t.startsWith(w) ? 6 : t.includes(w) ? 4 : 1), 0);
      hits.push([score, e]);
    }
    hits.sort((a, b) => b[0] - a[0]);
    const mark = (s) => esc(s).replace(new RegExp("(" + words.map((w) => esc(w).replace(/[.*+?^${}()|[\]\\]/g, "\\$&")).join("|") + ")", "gi"), "<mark>$1</mark>");
    list.innerHTML = hits.length
      ? hits.slice(0, 12).map(([, e]) => {
          const at = Math.max(0, e.x.toLowerCase().indexOf(words[0]) - 30);
          return `<li><a href="${esc(e.u)}"><b>${mark(e.t)}</b> <small>${esc(e.g)} · ${at ? "..." : ""}${mark(e.x.slice(at, at + 110))}</small></a></li>`;
        }).join("")
      : "<li><p>Nothing found. Try fewer letters.</p></li>";
  };
  input.addEventListener("input", find);
  input.addEventListener("focus", () => {
    load();
    if (input.value) find();
  });
  document.addEventListener("click", (e) => {
    if (!e.target.closest(".search")) list.hidden = true;
  });
  list.addEventListener("click", () => (list.hidden = true));
  document.addEventListener("keydown", (e) => {
    if (e.key === "/" && !/INPUT|TEXTAREA/.test(document.activeElement.tagName)) {
      e.preventDefault();
      input.focus();
    } else if (e.key === "Escape" && !list.hidden) {
      list.hidden = true;
      input.focus();
    } else if ((e.key === "ArrowDown" || e.key === "ArrowUp") && !list.hidden && e.target.closest(".search")) {
      const all = [input, ...$$("a", list)];
      e.preventDefault();
      all[(all.indexOf(document.activeElement) + (e.key === "ArrowDown" ? 1 : all.length - 1)) % all.length].focus();
    } else if (e.key === "Enter" && e.target === input) {
      $("a", list)?.click();
    }
  });
}
