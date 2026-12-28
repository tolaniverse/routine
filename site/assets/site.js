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

// Braille pictures. A picture is a grid of braille cells, each 2 dots wide and
// 4 tall, drawn on a canvas so the dots line up in every browser. A scene says
// which dots should be lit at time t, and every dot eases toward that, so
// things fade and slide without blending whole frames. Pictures only run while
// they are on screen, and people who turn motion off get one still frame.
const still = matchMedia("(prefers-reduced-motion: reduce)").matches;
const TONES = [[236, 236, 236], [143, 191, 154], [227, 144, 127], [120, 120, 120]];
const [ON, OK, BAD, DIM] = [0, 1, 2, 3];
const OFF = [27, 27, 27];
const clamp = (x) => Math.min(1, Math.max(0, x));
const ease = (x) => ((x = clamp(x)), x < 0.5 ? 4 * x * x * x : 1 - (-2 * x + 2) ** 3 / 2);
const out = (x) => 1 - (1 - clamp(x)) ** 3;
const pictures = [];

function picture(canvas, scene, opts = {}) {
  const cols = +canvas.dataset.cols, rows = +canvas.dataset.rows;
  const W = cols * 2, H = rows * 4, CW = 10, CH = 19, GAP = 4.5, R = 1.4;
  const lit = new Float32Array(W * H), want = new Float32Array(W * H), tone = new Uint8Array(W * H);
  const ctx = canvas.getContext("2d");
  const dpr = Math.min(2, devicePixelRatio || 1);
  canvas.width = cols * CW * dpr;
  canvas.height = rows * CH * dpr;
  canvas.style.aspectRatio = `${cols * CW} / ${rows * CH}`;
  ctx.scale(dpr, dpr);
  const put = (x, y, a = 1, t = ON) => {
    x = Math.round(x);
    y = Math.round(y);
    if (x < 0 || y < 0 || x >= W || y >= H || a <= 0) return;
    const i = y * W + x;
    if (a >= want[i]) {
      want[i] = Math.min(1, a);
      tone[i] = t;
    }
  };
  const p = { canvas, t: opts.at ?? 0, seen: false, W, H, put };
  p.frame = (dt) => {
    want.fill(0);
    scene(p, p.t);
    const k = dt ? 1 - Math.exp(-dt / (opts.ease ?? 0.07)) : 1;
    // Draw in batches by tone and brightness: one path each.
    const paths = new Map();
    for (let y = 0; y < H; y++)
      for (let x = 0; x < W; x++) {
        const i = y * W + x;
        lit[i] += (want[i] - lit[i]) * k;
        const step = Math.round(lit[i] * 8);
        const key = step ? tone[i] * 9 + step : 0;
        let path = paths.get(key);
        if (!path) paths.set(key, (path = new Path2D()));
        const cx = (x >> 1) * CW + (x & 1) * GAP + 3, cy = (y >> 2) * CH + (y & 3) * GAP + 3;
        path.moveTo(cx + R, cy);
        path.arc(cx, cy, R, 0, 7);
      }
    ctx.clearRect(0, 0, cols * CW, rows * CH);
    for (const [key, path] of paths) {
      const c = TONES[(key / 9) | 0], a = (key % 9) / 8;
      ctx.fillStyle = `rgb(${c.map((v, j) => Math.round(OFF[j] + (v - OFF[j]) * a))})`;
      ctx.fill(path);
    }
  };
  pictures.push(p);
  return p;
}

let last = 0;
const loop = (now) => {
  const dt = last ? Math.min(0.05, (now - last) / 1000) : 0;
  last = now;
  for (const p of pictures) {
    if (!p.seen || p.paused) continue;
    p.t += dt;
    p.frame(dt);
  }
  requestAnimationFrame(loop);
};
const start = () => {
  if (still) {
    for (const p of pictures) p.frame(0);
    return;
  }
  const watch = new IntersectionObserver((seen) => {
    for (const e of seen) pictures.find((p) => p.canvas === e.target).seen = e.isIntersecting;
  });
  for (const p of pictures) {
    p.frame(0);
    watch.observe(p.canvas);
  }
  requestAnimationFrame(loop);
};

// A row of dots from x0, `len` long, `frac` of it lit.
const bar = (p, x0, y, len, frac, a = 1, t = ON, thick = 2) => {
  for (let x = 0; x < len * frac; x++) for (let d = 0; d < thick; d++) p.put(x0 + x, y + d, a, t);
};
const track = (p, x0, y, len, thick = 2) => bar(p, x0, y, len, 1, 0.14, DIM, thick);
const LANES = [1, 7, 13];

const SCENES = {
  // spawn { }: every line runs, the block waits for the slowest.
  all(p, t) {
    t %= 5.2;
    const fade = 1 - ease((t - 4.3) / 0.8), lens = [1.5, 2.5, 1.9];
    LANES.forEach((y, i) => {
      track(p, 0, y, 50);
      const f = ease((t - 0.3) / lens[i]);
      bar(p, 0, y, 50, f, fade, f >= 1 ? OK : ON);
    });
    const done = clamp((t - 2.8) / 0.4);
    for (let y = 1; y < 15; y++) p.put(54, y, done * fade, OK);
    for (const y of LANES) for (let x = 50; x < 54; x++) p.put(x, y, done * fade * 0.6, OK);
    bar(p, 55, 7, 5, out((t - 3) / 0.5), fade, OK);
  },
  // spawn first { }: the first line to succeed wins, the others stop.
  first(p, t) {
    t %= 5.2;
    const fade = 1 - ease((t - 4.3) / 0.8), lens = [2.3, 1.5, 2.7], won = 0.3 + lens[1];
    LANES.forEach((y, i) => {
      track(p, 0, y, 50);
      if (i === 1) return bar(p, 0, y, 50, ease((t - 0.3) / lens[i]), fade, t >= won ? OK : ON);
      const at = ease((Math.min(t, won) - 0.3) / lens[i]);
      bar(p, 0, y, 50, at * (1 - out((t - won) / 0.7)), fade, t >= won ? DIM : ON);
    });
    const done = clamp((t - won) / 0.3) * fade;
    for (let x = 50; x < 54; x++) p.put(x, 7, done * 0.6, OK);
    for (let y = 6; y < 10; y++) p.put(54, y, done, OK);
    bar(p, 55, 7, 5, out((t - won - 0.2) / 0.5), fade, OK);
  },
  // restart(on-error): a crash drops the work, the line starts again.
  restart(p, t) {
    t %= 6.6;
    const fade = 1 - ease((t - 5.7) / 0.8), y = 7, len = 50, speed = 1.5;
    const runs = [[0.3, 0.45], [1.65, 0.7], [3.35, 1]];
    track(p, 0, y, len, 3);
    let restarts = 0;
    for (const [from, upto] of runs) {
      const end = from + upto * speed;
      if (t < from) break;
      if (upto === 1) {
        const f = ease((t - from) / speed);
        bar(p, 0, y, len, f, fade, f >= 1 ? OK : ON, 3);
        const done = clamp((t - end) / 0.3) * fade;
        for (let d = 5; d < 12; d++) p.put(54, d, done, OK);
        bar(p, 55, y + 1, 5, out((t - end - 0.2) / 0.5), fade, OK, 1);
      } else if (t < end) {
        bar(p, 0, y, len, upto * ease((t - from) / (upto * speed)), 1, ON, 3);
      } else {
        // The crash: the work falls away, then a restart mark appears.
        const c = out((t - end) / 0.8);
        for (let x = 0; x < len * upto; x++)
          for (let d = 0; d < 3; d++) p.put(x, y + d + c * (4 + ((x * 7) % 5)), (1 - c) * 1.2, BAD);
        restarts++;
      }
    }
    for (let i = 0; i < restarts; i++) bar(p, 56 + i * 2, 1, 1, 1, fade, BAD, 2);
  },
};

for (const c of $$("canvas[data-scene]")) {
  const scene = SCENES[c.dataset.scene];
  if (scene) picture(c, scene, { at: { all: 3.6, first: 3.6, restart: 5 }[c.dataset.scene] * still });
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

  // The picture: jobs leave the queue on the left, travel down a lane to a
  // worker on the right, and a crashed worker drops what was on its lane.
  const packets = [], fallen = [];
  const LANE = [5, 14], X0 = 11, X1 = 70, SPEED = 64;
  const send = (w) => packets.push({ w, x: X0 });
  const pool = $("canvas[data-scene=pool]", tree);
  const view = pool && picture(pool, (p, t) => {
    const left = Math.round(((500 - jobs) / 500) * 128);
    for (let i = 0; i < 128; i++) p.put(i & 7, 17 - (i >> 3), i < left ? 0.9 : 0, DIM);
    for (let y = LANE[0]; y <= LANE[1]; y++) p.put(9, y, 0.5, DIM);
    for (const w of [0, 1]) {
      const y = LANE[w], bad = crashed === w;
      track(p, X0, y, X1 - X0, 1);
      // The worker: a box with a dot going round inside it while it runs.
      for (let x = 72; x < 88; x++) [y - 3, y + 3].forEach((yy) => p.put(x, yy, 1, bad ? BAD : ON));
      for (let yy = y - 3; yy <= y + 3; yy++) [72, 87].forEach((x) => p.put(x, yy, 1, bad ? BAD : ON));
      if (bad) for (let x = 74; x < 86; x++) for (let yy = y - 1; yy <= y + 1; yy++) p.put(x, yy, 0.55 + 0.45 * Math.sin(t * 14), BAD);
      else if (!done()) {
        const a = t * 5 + w * 2, cx = 79.5 + Math.cos(a) * 5, cy = y + Math.sin(a) * 1.5;
        p.put(cx, cy, 1, OK);
        p.put(79.5 + Math.cos(a - 0.35) * 5, y + Math.sin(a - 0.35) * 1.5, 0.4, OK);
      }
    }
    for (const k of packets) for (let d = 0; d < 3; d++) p.put(k.x - d, LANE[k.w], 1 - d * 0.3, ON);
    for (const k of fallen) p.put(k.x, k.y, k.a, BAD);
    bar(p, 0, 19, 88, jobs / 500, 0.6, DIM, 1);
  }, { ease: 0.025 });
  if (view) {
    const frame = view.frame;
    view.frame = (dt) => {
      for (const k of packets) k.x += SPEED * dt;
      while (packets.length && packets[0].x > X1) packets.shift();
      for (const k of fallen) {
        k.y += k.v * dt;
        k.v += 30 * dt;
        k.a -= dt * 1.2;
      }
      while (fallen.length && fallen[0].a <= 0) fallen.shift();
      frame(dt);
    };
    // Fill the lanes so the first frame already looks busy.
    for (let i = 0; i < 12; i++) packets.push({ w: i & 1, x: X1 - i * 5.5 });
  }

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
      send(jobs & 1);
      if (jobs % 50 === 0) {
        crashed = (jobs / 50) % 2;
        rest = 9;
        // What was on the crashed worker's lane falls away.
        for (let i = packets.length - 1; i >= 0; i--)
          if (packets[i].w === crashed) {
            const k = packets.splice(i, 1)[0];
            for (let d = 0; d < 3; d++) fallen.push({ x: k.x - d, y: LANE[crashed], v: 4 + d * 3, a: 1 });
          }
      }
    }
    draw();
  };
  const pause = $("[data-pause]", tree);
  const label = () => {
    pause.textContent = paused ? "Play" : "Pause";
    pause.setAttribute("aria-pressed", paused);
    if (view) view.paused = paused;
  };
  pause.addEventListener("click", () => {
    paused = !paused;
    label();
  });
  label();
  setInterval(tick, 90);
}
start();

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

const caps = $("[data-caps]");
if (caps) {
  const box = $("[data-result]", caps);
  const fine = $("p", box).textContent;
  for (const b of $$("[data-v]", caps)) {
    b.addEventListener("click", () => {
      const ok = b.dataset.v === "good";
      for (const o of $$("[data-v]", caps)) o.setAttribute("aria-pressed", o === b);
      $("[data-path]", caps).textContent = ok ? caps.dataset.good : caps.dataset.bad;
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
