"use strict";
/* The pictures: pixel-art machines joined by cables.

   Machines are painted in greys on a small canvas, then every pixel is turned
   fully on or off against a pattern (ordered dithering). Cables and text are
   drawn smoothly on top. The still parts are kept
   in a layer of their own, and only what moves is painted again. A picture only runs while it's on screen, and people
   who turn motion off get still frames. */
const Pixels = (() => {
  const calm = matchMedia("(prefers-reduced-motion: reduce)").matches;
  const INK = [255, 253, 243], RUN = [191, 255, 212], BAD = [255, 163, 141];
  const css = { ink: "#ededed", soft: "#a3a3a3", dim: "#6a6a6a", run: "#8fbf9a", bad: "#e3907f" };
  const clamp = (x) => Math.min(1, Math.max(0, x));
  const ease = (x) => ((x = clamp(x)), x < 0.5 ? 4 * x * x * x : 1 - (-2 * x + 2) ** 3 / 2);

  // An 8 x 8 Bayer pattern as brightness limits, 18..255.
  const pattern = Uint8Array.from({ length: 64 }, (_, i) => {
    let x = i % 8, y = i >> 3, v = 0;
    for (let b = 2; b >= 0; b--) {
      v += (((x ^ y) & 1) * 2 + (y & 1)) << (2 * b);
      x >>= 1;
      y >>= 1;
    }
    return Math.max(18, ((v + 0.5) / 64) * 255);
  });
  // The three colors a lit pixel can have, as the bytes of an ImageData.
  const [LIT, LIT_RUN, LIT_BAD] = [[232, 230, 221], [147, 196, 163], [224, 143, 124]].map((c) => new Uint32Array(new Uint8Array([...c, 255]).buffer)[0]);
  function dither(image, x0, y0, w, h) {
    const d = image.data, lit = new Uint32Array(d.buffer);
    for (let y = 0, k = 0, i = 0; y < h; y++) {
      const row = ((y0 + y) & 7) * 8;
      for (let x = 0; x < w; x++, k++, i += 4) {
        const r = d[i], g = d[i + 1], m = r > g ? r : g;
        // Red is the brightest in INK and BAD, green in RUN. BAD has little blue.
        lit[k] = m <= pattern[row + ((x0 + x) & 7)] || d[i + 3] < 128 ? 0 : g > r + (g >> 3) ? LIT_RUN : r > d[i + 2] + (r >> 2) ? LIT_BAD : LIT;
      }
    }
  }

  /* scene: height(w), step(dt, w, h) -> is something moving,
     paint(k, w, h) in greys with the parts below; what moves goes in k.live,
     over(g, w, h) on top, look() (optional) -> when it changes, paint again */
  function stage(canvas, scene) {
    const g = canvas.getContext("2d"), layer = () => document.createElement("canvas").getContext("2d", { willReadFrequently: true }), p = layer(), still = layer(), art = p.canvas;
    const k = kit(p);
    let last = 0, artAt = -1e9, cost = 0, dirty = true, seen = false, asked = false, look;
    // The color behind the picture, so cables can cross without touching.
    let bg = "#0a0a0a";
    for (let e = canvas; e; e = e.parentElement) {
      const c = getComputedStyle(e).backgroundColor;
      if (!/, 0\)$|transparent/.test(c)) {
        bg = c;
        break;
      }
    }
    const inside = ([x, y, w, h], draw) => k.clip({ x, y, w, h }, draw);
    function frame(now) {
      asked = false;
      const w = canvas.clientWidth;
      if (!w) return;
      // 60 frames a second is enough on faster screens.
      if (!dirty && now - last < 10) return wake();
      const h = scene.height(w), ratio = Math.min(2, devicePixelRatio || 1), dt = Math.min(0.05, (now - last) / 1000 || 0);
      last = now;
      if (canvas.width !== Math.round(w * ratio) || canvas.height !== Math.round(h * ratio)) {
        canvas.width = Math.round(w * ratio);
        canvas.height = Math.round(h * ratio);
        canvas.style.height = h + "px";
        dirty = true;
      }
      const busy = scene.step(scene.paused || calm ? 0 : dt, w, h), was = look;
      if ((look = scene.look?.()) !== was) dirty = true;
      // On a slow machine the paint runs less often, so the cables stay smooth.
      const due = !scene.paused && now - artAt >= Math.min(80, cost * 4);
      if (dirty || due) {
        const from = performance.now();
        let boxes;
        if (dirty) {
          for (const c of [art, still.canvas]) {
            c.width = w; // also clears it
            c.height = h;
          }
          k.parts = [];
          scene.paint(k, w, h);
          still.drawImage(art, 0, 0);
          for (const { box, draw } of k.parts) inside(box, () => draw(now));
          boxes = [[0, 0, w, h]];
        } else {
          for (const { box, draw } of k.parts)
            inside(box, () => {
              p.clearRect(...box);
              p.drawImage(still.canvas, ...box, ...box);
              draw(now);
            });
          boxes = k.parts.map((part) => part.box);
        }
        const images = boxes.map((box) => p.getImageData(...box));
        images.forEach((image, i) => {
          dither(image, ...boxes[i]);
          p.putImageData(image, boxes[i][0], boxes[i][1]);
        });
        artAt = now;
        cost += (performance.now() - from - cost) * 0.1;
      }
      if (dirty || due || busy) {
        g.setTransform(ratio, 0, 0, ratio, 0, 0);
        g.clearRect(0, 0, w, h);
        g.imageSmoothingEnabled = false;
        g.drawImage(art, 0, 0);
        scene.over(g, w, h, bg);
      }
      dirty = false;
      if (!calm) wake();
    }
    const wake = () => {
      if (!asked && seen) {
        asked = true;
        requestAnimationFrame(frame);
      }
    };
    const again = () => {
      dirty = true;
      wake();
    };
    new IntersectionObserver(([e]) => {
      seen = e.isIntersecting;
      again();
    }).observe(canvas);
    new ResizeObserver(again).observe(canvas.parentElement);
    document.fonts.ready.then(again);
    frame(performance.now()); // so the page doesn't jump later
    return again;
  }

  /* ---- parts, painted in greys. c is the color, l how bright (0..1) ---- */
  const tone = (c, l) => `rgb(${c.map((v) => Math.round(v * Math.min(1, l)))})`;
  function kit(p) {
    const round = (x, y, w, h, r) => {
      p.beginPath();
      p.roundRect(x, y, w, h, r);
    };
    const shade = (c, x0, y0, x1, y1, ...stops) => {
      const f = p.createLinearGradient(x0, y0, x1, y1);
      stops.forEach((l, i) => f.addColorStop(i / (stops.length - 1), tone(c, l)));
      return f;
    };
    const fill = (f) => {
      p.fillStyle = f;
      p.fill();
    };
    const line = (c, l, width = 1) => {
      p.strokeStyle = tone(c, l);
      p.lineWidth = width;
      p.stroke();
    };
    const rect = (c, l, x, y, w, h) => {
      p.fillStyle = tone(c, l);
      p.fillRect(x, y, w, h);
    };
    const disc = (x, y, r, f) => {
      p.beginPath();
      p.arc(x, y, r, 0, 7);
      fill(f);
    };
    const k = { p, round, shade, fill, line, rect, disc, parts: [] };
    // Something that moves: draw(now) runs again for every frame, on top of the
    // still parts, and stays inside the box.
    k.live = (x, y, w, h, draw) => {
      const x0 = Math.max(0, Math.floor(x)), y0 = Math.max(0, Math.floor(y));
      k.parts.push({ box: [x0, y0, Math.ceil(x + w) - x0, Math.ceil(y + h) - y0], draw });
    };

    k.chassis = (b, c, bright = 1) => {
      round(b.x + 0.5, b.y + 0.5, b.w - 1, b.h - 1, 9);
      fill(shade(c, b.x, b.y, b.x + b.w * 0.25, b.y + b.h, 0.85 * bright, 0.4 * bright, 0.22 * bright, 0.5 * bright));
      line(c, 1, 1.5);
      round(b.x + 6.5, b.y + 6.5, b.w - 13, b.h - 13, 5);
      fill(shade(c, b.x, b.y, b.x + b.w, b.y + b.h, 0.1, 0.2 * bright, 0.08));
      line([0, 0, 0], 1, 2);
      round(b.x + 8.5, b.y + 8.5, b.w - 17, b.h - 17, 4);
      line(c, 0.55 * bright);
    };
    k.screw = (x, y, c, a) => {
      disc(x, y, 4, tone(c, 0.95));
      disc(x, y, 2.5, tone(c, 0.25));
      p.beginPath();
      p.moveTo(x - 3 * Math.cos(a), y - 3 * Math.sin(a));
      p.lineTo(x + 3 * Math.cos(a), y + 3 * Math.sin(a));
      line(c, 1);
    };
    // The angle of a fan or reel can be a function; then it turns.
    const turns = (draw) => (x, y, r, a, ...rest) =>
      typeof a === "function" ? k.live(x - r - 1, y - r - 1, r * 2 + 2, r * 2 + 2, () => draw(x, y, r, a(), ...rest)) : draw(x, y, r, a, ...rest);
    k.fan = turns((x, y, r, a, c, bright = 1) => {
      disc(x, y, r, tone(c, 0.05));
      p.beginPath();
      p.arc(x, y, r, 0, 7);
      line(c, 1, 1.5);
      for (let i = 0; i < 7; i++) {
        const s = a + (i * Math.PI * 2) / 7;
        p.beginPath();
        p.moveTo(x + 5 * Math.cos(s), y + 5 * Math.sin(s));
        p.quadraticCurveTo(x + r * 0.65 * Math.cos(s - 0.25), y + r * 0.65 * Math.sin(s - 0.25), x + (r - 3) * Math.cos(s + 0.1), y + (r - 3) * Math.sin(s + 0.1));
        p.arc(x, y, r - 3, s + 0.1, s + 0.72);
        p.closePath();
        fill(shade(c, x + r * Math.cos(s), y + r * Math.sin(s), x + r * Math.cos(s + 0.7), y + r * Math.sin(s + 0.7), 0.9 * bright, 0.18 * bright));
      }
      p.beginPath();
      p.arc(x, y, r * 0.72, 0, 7);
      line(c, 0.5 * bright);
      disc(x, y, 6, tone(c, 0.95));
      disc(x, y, 3, tone(c, 0.05));
    });
    k.reel = turns((x, y, r, a, c, full = 0.9, bright = 1) => {
      disc(x, y, r, tone(c, 0.06));
      p.beginPath();
      p.arc(x, y, r, 0, 7);
      line(c, 1, 1.5);
      const f = p.createConicGradient(0.6, x, y);
      [0.75, 0.2, 0.12, 0.6, 0.85, 0.25, 0.15, 0.75].forEach((l, i) => f.addColorStop(i / 7, tone(c, l * bright)));
      disc(x, y, r * full, f);
      for (let i = 0; i < 3; i++) {
        const s = a + (i * Math.PI * 2) / 3, hx = x + r * 0.5 * Math.cos(s), hy = y + r * 0.5 * Math.sin(s);
        disc(hx, hy, r * 0.2, tone(c, 0.02));
        p.beginPath();
        p.arc(hx, hy, r * 0.2, 0, 7);
        line(c, 0.8 * bright);
      }
      disc(x, y, r * 0.17, tone(c, 1));
      disc(x, y, r * 0.08, tone(c, 0));
    });
    // A sunken slot, 2 px larger than b.
    k.bay = (b, c, bright = 1) => {
      round(b.x - 2.5, b.y - 2.5, b.w + 5, b.h + 5, 3);
      fill(tone(c, 0.03));
      line(c, 0.8 * bright);
    };
    k.clip = (b, draw) => {
      p.save();
      p.beginPath();
      p.rect(b.x, b.y, b.w, b.h);
      p.clip();
      draw();
      p.restore();
    };
    // slide: 0 is above the slot, 1 is in place.
    k.cartridge = (b, x, w, c, { slide = 1, lit = false, l = 1 } = {}) => {
      const y = b.y - (1 - slide) * (b.h + 4);
      round(x + 0.5, y + 0.5, w - 1, b.h - 1, 2);
      fill(shade(c, x, y, x + w, y, 0.95 * l, 0.5 * l, 0.32 * l, 0.6 * l));
      line(c, 1);
      if (w > 11 && b.h > 24) for (let i = 0; i < 3; i++) rect(c, 0.04, x + 4, y + 5 + i * 3, w - 8, 1);
      if (w > 8) {
        rect(c, 0.04, x + w / 2 - 3, y + b.h - 11, 6, 6);
        if (lit) rect(c, 1, x + w / 2 - 2, y + b.h - 10, 4, 4);
      }
    };
    // Punched tape running through a slot.
    k.tape = (b, at, c, l = 1) => {
      rect(c, 0.62 * l, b.x, b.y + 3, b.w, b.h - 6);
      rect(c, l, b.x, b.y + 3, b.w, 1);
      rect(c, l, b.x, b.y + b.h - 4, b.w, 1);
      const first = Math.floor(at / 7);
      for (let i = first; i * 7 - at < b.w; i++)
        for (let r = 0; r < Math.floor((b.h - 10) / 6); r++)
          if (((i * 7 + r * 5) ^ (i >> 1)) % 5 < 3) rect(c, 0.02, Math.round(b.x + i * 7 - at), b.y + 6 + r * 6, 3, 3);
    };
    k.lamp = (x, y, r, c, on) => {
      disc(x, y, r + 2, tone(c, 0.7));
      disc(x, y, r + 0.5, tone(c, 0.02));
      if (on) disc(x, y, r - 0.5, tone(c, 1));
    };
    // A punch card; the holes only show on the top one.
    k.card = (x, y, w, h, c, holes) => {
      p.beginPath();
      p.moveTo(x + 7, y);
      p.lineTo(x + w, y);
      p.lineTo(x + w, y + h);
      p.lineTo(x, y + h);
      p.lineTo(x, y + 7);
      p.closePath();
      fill(shade(c, x, y, x + w, y + 30, 1, 0.62));
      line([0, 0, 0], 1);
      if (holes) for (let a = 0; a < w - 16; a += 5) for (let q = 0; q < 3; q++) if ((a * 7 + q * 5) % 4 < 2) rect(c, 0.03, x + 9 + a, y + 5 + q * 5, 2, 3);
    };
    return k;
  }

  /* ---- cables: the free points follow their targets on springs ---- */
  const spring = (o, to, k, damp, dt) => {
    o.vx += ((to.x - o.x) * k - o.vx * damp) * dt;
    o.vy += ((to.y - o.y) * k - o.vy * damp) * dt;
    o.x += o.vx * dt;
    o.y += o.vy * dt;
  };
  const resting = (o, to) => Math.hypot(o.vx, o.vy) < 1 && Math.hypot(to.x - o.x, to.y - o.y) < 0.3;
  // From socket a to socket z. A loose cable hangs `drop` below z.
  function route(a, z, h, { loose = false, drop = 32, reach = null } = {}) {
    const r = z.x - a.x, e = reach || (loose ? { x: z.x - Math.min(34, r * 0.3), y: Math.min(h - 6, z.y + drop) } : z);
    return { a, z, e, loose: loose || !!reach, q: loose && !reach ? { x: e.x - r * 0.12, y: e.y - drop * 1.6 } : { x: e.x - r * 0.5, y: e.y + 8 }, out: { x: a.x + r * 0.5, y: a.y + 14 } };
  }
  function Cable() {
    const c = { pulses: [] };
    let size = "", r;
    c.send = (seconds, both = false) => {
      if (!calm) c.pulses.push({ at: 0, seconds, both });
    };
    // Returns whether it's still moving.
    c.step = (to, dt, w, h) => {
      r = to;
      if (size !== w + "x" + h || calm) {
        size = w + "x" + h;
        c.e = { ...r.e, vx: 0, vy: 0 };
        c.q = { ...r.q, vx: 0, vy: 0 };
      }
      for (let left = dt; left > 0; left -= 0.008) {
        const s = Math.min(0.008, left);
        spring(c.e, r.e, 170, r.loose ? 9 : 20, s);
        spring(c.q, r.q, 90, 7, s);
      }
      if (r.loose) c.pulses = [];
      for (const k of c.pulses) k.at += dt / k.seconds;
      c.pulses = c.pulses.filter((k) => k.at < 1);
      return dt > 0 && (c.pulses.length > 0 || !resting(c.e, r.e) || !resting(c.q, r.q));
    };
    c.draw = (g, color, bg) => {
      const { a, z, out, loose } = r, { e, q } = c;
      const path = (d = 0) => {
        g.beginPath();
        g.moveTo(a.x, a.y);
        g.bezierCurveTo(out.x + d, out.y + d, q.x - d, q.y + d, e.x, e.y);
      };
      const stroke = (style, width) => {
        g.strokeStyle = style;
        g.lineWidth = width;
        g.stroke();
      };
      g.lineCap = "round";
      path();
      stroke(bg, 6);
      path(2.5);
      g.globalAlpha = 0.3;
      stroke(color, 1.5);
      g.globalAlpha = 1;
      path();
      stroke(color, 2);
      const point = (u) => {
        const v = 1 - u, mix = (k) => v * v * v * a[k] + 3 * v * v * u * out[k] + 3 * v * u * u * q[k] + u * u * u * e[k];
        return [mix("x"), mix("y")];
      };
      for (const { at, both } of c.pulses) {
        const f = both ? Math.abs(1 - at * 2) : at;
        g.beginPath();
        for (let i = 0; i <= 10; i++) g[i ? "lineTo" : "moveTo"](...point(clamp(f + (i / 10 - 0.5) * 0.16)));
        stroke("#fff", 2.5);
      }
      const socket = (at, inside) => {
        g.beginPath();
        g.arc(at.x, at.y, 5.5, 0, 7);
        g.fillStyle = bg;
        g.fill();
        stroke(css.ink, 1.5);
        if (inside) {
          g.beginPath();
          g.arc(at.x, at.y, 3, 0, 7);
          g.fillStyle = color;
          g.fill();
        }
      };
      socket(a, true);
      socket(z, !loose);
      if (loose || Math.hypot(e.x - z.x, e.y - z.y) > 2) {
        g.beginPath();
        g.arc(e.x, e.y, 3.5, 0, 7);
        g.fillStyle = color;
        g.fill();
      }
    };
    return c;
  }

  const type = (g, size = 13) => {
    g.font = `${size}px "JetBrains Mono", ui-monospace, monospace`;
    g.textBaseline = "alphabetic";
    g.textAlign = "left";
  };
  return { calm, INK, RUN, BAD, css, clamp, ease, tone, stage, route, Cable, type };
})();

/* A controller and one rack unit per server, with a cable to each.
     scene.set({ on, waiting, servers: [{ name, note, state, blocks }] })
       state:  "ok", "busy" (its note stands out) or "lost" (unplugged, fan stopped)
       blocks: [{ id, size, kind }], size as a part of the server's memory,
               kind "run", "job", "new" or "bad"
     scene.pulse(name): a report travels to the controller and the reply back */
function Machines(canvas) {
  const { calm, INK, RUN, BAD, css, stage, route, Cable, type } = Pixels;
  const STEP = 108, born = new Map(), cables = new Map(), fans = new Map();
  let world = { on: true, waiting: 0, servers: [] }, turn = 0, first = true, L;

  const layout = (w, h) => {
    const n = world.servers.length, small = w < 560, cw = small ? 104 : Math.min(200, w * 0.25), ch = small ? 180 : 236;
    const sw = small ? Math.round(w * 0.5) : Math.min(420, Math.round(w * 0.47)), top = Math.max(0, (h - (n * STEP - 6)) / 2);
    return { w, h, c: { x: 2, y: Math.round((h - ch) / 2), w: Math.round(cw), h: ch }, s: (i) => ({ x: w - sw - 2, y: Math.round(top + i * STEP + 24), w: sw, h: 74 }) };
  };
  const cable = (s) => cables.get(s.name) || cables.set(s.name, Cable()).get(s.name);

  const slid = (o, now) => (calm ? 1 : Math.min(1, (now - (born.get(o.id) ?? -1e9)) / 420));
  const moving = (s) => s.blocks.some((o) => slid(o, performance.now()) < 1);
  function server(k, s, b) {
    const lost = s.state === "lost", c = lost ? BAD : INK, bright = lost ? 0.55 : 1, wide = b.w > 250;
    k.chassis(b, c, bright);
    k.screw(b.x + 14, b.y + 14, c, 0.6);
    k.screw(b.x + 14, b.y + b.h - 14, c, 2.1);
    for (let i = 0; i < 4; i++) k.rect(c, 0.7 * bright, b.x + 11, b.y + 25 + i * 7, 7, 2);
    if (wide) k.fan(b.x + b.w - 38, b.y + b.h / 2, 25, lost ? fans.get(s.name) || 0 : () => fans.get(s.name) || 0, c, bright);
    const bay = { x: b.x + 26, y: b.y + 14, w: b.w - 26 - (wide ? 72 : 14), h: b.h - 28 };
    k.bay(bay, c, bright);
    k.clip(bay, () => {
      for (let i = 1; i < 8; i++) for (const y of [bay.y, bay.y + bay.h - 3]) k.rect(c, 0.4, Math.round(bay.x + (bay.w * i) / 8), y, 1, 3);
    });
    // New cartridges slide in; after that only their lights blink.
    const blocks = (now) => {
      let at = 0;
      for (const o of s.blocks) {
        const from = Math.round(at * bay.w), to = Math.round((at += o.size) * bay.w), x = bay.x + from, w = Math.max(5, to - from - 1);
        const c = o.kind === "run" ? RUN : o.kind === "bad" ? BAD : INK, light = ["run", "job"].includes(o.kind) && w > 8, blinks = light && !lost && !calm;
        k.cartridge(bay, x, w, c, { slide: 1 - (1 - slid(o, now)) ** 3, l: o.kind === "bad" ? 0.55 : 1, lit: light && !blinks });
        if (blinks && !moving(s)) k.live(x + w / 2 - 2, bay.y + bay.h - 10, 4, 4, (now) => Math.sin(now / 260 + o.id * 2.4) > -0.55 && k.rect(c, 1, x + w / 2 - 2, bay.y + bay.h - 10, 4, 4));
      }
    };
    if (moving(s)) k.live(bay.x, bay.y, bay.w, bay.h, blocks);
    else k.clip(bay, () => blocks(performance.now()));
  }
  function controller(k, b) {
    const c = world.on ? INK : BAD, bright = world.on ? 1 : 0.55, r = Math.min(b.w * 0.2, 38), y = b.y + r + 20, x1 = b.x + b.w * 0.29, x2 = b.x + b.w * 0.71, mid = b.x + b.w / 2;
    k.chassis(b, c, bright);
    k.p.beginPath();
    k.p.moveTo(x1, y + r);
    k.p.lineTo(mid - 7, y + r + 9);
    k.p.lineTo(mid + 7, y + r + 9);
    k.p.lineTo(x2, y + r);
    k.line(c, 0.9 * bright);
    k.reel(x1, y, r, world.on ? () => turn : turn, c, 0.92, bright);
    k.reel(x2, y, r, world.on ? () => turn * 1.2 + 1 : turn * 1.2 + 1, c, 0.74, bright);
    k.round(mid - 9.5, y + r + 5.5, 19, 9, 2);
    k.fill(Pixels.tone(c, 0.8 * bright));
    k.line(c, 1);
    // The tray: a punch card for each thing waiting.
    const tray = { x: b.x + 16, y: b.y + b.h - 26, w: b.w - 32 }, n = Math.min(world.waiting, 8);
    for (let i = n - 1; i >= 0; i--) k.card(tray.x + 6 + i * 2, tray.y - 22 - i * 4, tray.w - 12 - n * 2, 28 + i * 4, BAD, !i);
    k.round(tray.x + 0.5, tray.y + 0.5, tray.w - 1, 11, 3);
    k.fill(k.shade(c, 0, tray.y, 0, tray.y + 11, 0.9 * bright, 0.3 * bright));
    k.line(c, 1);
    k.rect(c, 0.03, tray.x + 5, tray.y + 4, tray.w - 10, 3);
  }

  const again = stage(canvas, {
    look: () => world.servers.map(moving).join(),
    height: (w) => Math.max(w < 560 ? 190 : 250, (world.servers.length || 3) * STEP - 6),
    step(dt, w, h) {
      L = layout(w, h);
      if (world.on) turn += dt * 1.1;
      const n = world.servers.length, gap = Math.min(30, (L.c.h - 60) / Math.max(1, n));
      return world.servers.reduce((busy, s, i) => {
        const b = L.s(i), lost = s.state === "lost";
        if (!lost) fans.set(s.name, (fans.get(s.name) || 0) + dt * 3.2);
        const a = { x: L.c.x + L.c.w - 1, y: L.c.y + L.c.h / 2 + (i - (n - 1) / 2) * gap };
        return cable(s).step(route(a, { x: b.x, y: b.y + b.h / 2 }, h, { loose: lost }), dt, w, h) || busy;
      }, false);
    },
    paint(k) {
      controller(k, L.c);
      world.servers.forEach((s, i) => server(k, s, L.s(i)));
    },
    over(g, w, h, bg) {
      for (const s of world.servers) cable(s).draw(g, s.state === "lost" ? css.bad : world.on ? css.run : css.dim, bg);
      type(g);
      world.servers.forEach((s, i) => {
        const b = L.s(i);
        g.textAlign = "left";
        g.fillStyle = s.state === "lost" ? css.bad : css.ink;
        // Where both don't fit, "server a" is only "a".
        const tight = g.measureText(s.name + "  " + (s.note || "")).width > b.w - 4;
        g.fillText(tight ? s.name.split(" ").pop() : s.name, b.x + 2, b.y - 8);
        g.textAlign = "right";
        g.fillStyle = s.state === "ok" ? css.soft : css.bad;
        g.fillText(s.note || "", b.x + b.w - 2, b.y - 8);
      });
      const c = L.c, y = c.y + c.h - 26 - (world.waiting ? 34 + Math.min(world.waiting, 8) * 4 : 18), text = !world.on ? "down" : world.waiting ? `${world.waiting} waiting` : "controller";
      g.textAlign = "center";
      const wide = g.measureText(text).width;
      g.fillStyle = bg;
      g.beginPath();
      g.roundRect(c.x + c.w / 2 - wide / 2 - 7, y - 14, wide + 14, 20, 3);
      g.fill();
      g.fillStyle = world.on && !world.waiting ? css.ink : css.bad;
      g.fillText(text, c.x + c.w / 2, y);
    },
  });
  return {
    set(next) {
      const now = performance.now(), ids = new Set(next.servers.flatMap((s) => s.blocks.map((b) => b.id)));
      for (const id of ids) if (!born.has(id)) born.set(id, first ? -1e9 : now);
      for (const id of born.keys()) if (!ids.has(id)) born.delete(id);
      world = next;
      first = false;
      again();
    },
    pulse(name) {
      cables.get(name)?.send(1.3, true);
    },
  };
}

/* The queue and two workers from examples/service.rn.
     scene.set({ left: 0..1 of the queue, crashed: worker or -1, done })
     scene.send(worker): a job leaves the queue */
function Queue(canvas) {
  const { INK, BAD, css, stage, route, Cable } = Pixels;
  const cables = [Cable(), Cable()], roll = [0, 40], turn = [0, 1];
  let now = { left: 1, crashed: -1, done: false }, q, box;
  const pile = () => Math.ceil(now.left * Math.floor((q.h - 66) / 7));
  const scene = {
    height: (w) => (w < 420 ? 196 : 224),
    look: () => `${pile()} ${now.crashed} ${now.done}`,
    step(dt, w, h) {
      const pad = 18, ww = Math.round(w * 0.42), wh = (h - pad * 2 - 16) / 2;
      q = { x: pad, y: pad, w: Math.round(Math.min(150, w * 0.28)), h: h - pad * 2 };
      box = [0, 1].map((i) => ({ x: w - pad - ww, y: pad + i * (wh + 16), w: ww, h: wh }));
      return cables.reduce((busy, c, i) => {
        if (now.crashed !== i && !now.done) {
          roll[i] += dt * 46;
          turn[i] += dt * 4;
        }
        const a = { x: q.x + q.w - 1, y: q.y + q.h / 2 + (i - 0.5) * 34 };
        return c.step(route(a, { x: box[i].x, y: box[i].y + box[i].h / 2 }, h, { loose: now.crashed === i, drop: 26 }), dt, w, h) || busy;
      }, false);
    },
    paint(k) {
      k.chassis(q, INK);
      const slot = { x: q.x + 15, y: q.y + 16, w: q.w - 30, h: q.h - 46 };
      k.bay(slot, INK);
      // The pile gets lower as the jobs go out.
      const n = pile();
      k.clip(slot, () => {
        for (let i = n - 1; i >= 0; i--) k.card(slot.x + 3, slot.y + slot.h - 22 - (n - 1 - (n - 1 - i)) * 7, slot.w - 6, slot.h, INK, i === n - 1);
      });
      for (let i = 0; i < 3; i++) k.rect(INK, 0.7, slot.x, q.y + q.h - 22 + i * 4, slot.w, 2);
      box.forEach((b, i) => {
        const bad = now.crashed === i, c = bad ? BAD : INK, l = bad ? 0.55 : 1, r = Math.min(27, b.h / 2 - 14);
        k.chassis(b, c, l);
        k.fan(b.x + b.w - r - 13, b.y + b.h / 2, r, bad || now.done ? turn[i] : () => turn[i], c, l);
        const bay = { x: b.x + 18, y: b.y + 17, w: b.w - r * 2 - 40, h: b.h - 34 };
        k.bay(bay, c, l);
        k.live(bay.x, bay.y, bay.w, bay.h, (t) => {
          if (!bad) return k.tape(bay, roll[i], INK, now.done ? 0.5 : 1);
          for (let y = 0; y < bay.h; y += 4) for (let x = 0; x < bay.w; x += 4) k.rect(BAD, Math.abs(Math.sin(x * 12.9 + y * 78.2 + Math.floor(t / 90) * 3.1) * 43758.5) % 1, bay.x + x, bay.y + y, 4, 4);
        });
      });
    },
    over(g, w, h, bg) {
      cables.forEach((c, i) => c.draw(g, now.crashed === i ? css.bad : now.done ? css.dim : css.run, bg));
    },
  };
  const again = stage(canvas, scene);
  return {
    set(next) {
      now = next;
      if (scene.paused || Pixels.calm) again();
    },
    send: (w) => cables[w].send(0.7),
    pause: (on) => (scene.paused = on),
  };
}

/* spawn { }, spawn first { } and restart(on-error): the routine that waits on
   the left, its lines on the right. Everything follows from the time t. */
function Spawn(canvas, kind) {
  const { calm, INK, RUN, BAD, css, clamp, ease, stage, route, Cable } = Pixels;
  const FAST = { all: [1.5, 2.6, 2], first: [2.3, 1.5, 2.8] }[kind], restart = kind === "restart", loop = restart ? 7.4 : 5.6;
  const cables = (FAST || [0]).map(Cable), H = 158;
  let t = calm ? (restart ? 5.2 : 3.6) : 0, turn = 0, main, units;

  // What line i looks like: how full, and "run", "done", "crash" or "stopped".
  function look(i) {
    const back = 1 - ease((t - loop + 0.7) / 0.5);
    if (restart) {
      for (const [from, upto, end] of [[0.3, 0.45, 1], [2, 0.7, 3.1], [4, 1, 5.6]]) {
        if (t < from) return [0, "run"];
        if (t < end) return [upto * ease((t - from) / (end - from)), "run"];
        if (upto === 1) return [back, "done"];
        if (t < end + 0.8) return [upto * (1 - clamp((t - end) / 0.35)), "crash"];
      }
    }
    const won = 0.3 + FAST[1], f = (at) => ease((at - 0.3) / FAST[i]);
    if (kind === "first" && i !== 1 && t > won) return [f(won) * (1 - clamp((t - won) / 0.5)), t < loop - 0.7 ? "stopped" : "run"];
    return f(t) < 1 ? [f(t), "run"] : [back, "done"];
  }
  const ended = () => t < loop - 0.7 && t > (restart ? 5.6 : kind === "all" ? 0.3 + FAST[1] : 0.3 + FAST[1]) + 0.15;

  stage(canvas, {
    height: () => H,
    look: () => cables.map((_, i) => look(i)[1]).join() + ended() + (t > 1.8) + (t > 3.9) + (t < loop - 0.7),
    step(dt, w, h) {
      t = (t + dt) % loop;
      if (!ended()) turn += dt * 2;
      const uw = Math.round(w * 0.54), mw = Math.min(84, Math.round(w * 0.24)), uh = restart ? 88 : 44, n = cables.length;
      main = { x: 1, y: 2, w: mw, h: H - 4 };
      units = cables.map((_, i) => ({ x: w - uw - 1, y: Math.round(restart ? (H - uh) / 2 : 2 + i * ((H - 4 - uh) / 2)), w: uw, h: uh }));
      return cables.reduce((busy, c, i) => {
        const b = units[i], a = { x: main.x + main.w - 1, y: H / 2 + (i - (n - 1) / 2) * 26 }, off = ["crash", "stopped"].includes(look(i)[1]);
        return c.step(route(a, { x: b.x, y: b.y + b.h / 2 }, h, { loose: off, drop: restart ? 34 : 13 }), dt, w, h) || busy;
      }, false);
    },
    paint(k) {
      const r = Math.min(24, main.w / 2 - 14), mid = main.x + main.w / 2;
      k.chassis(main, INK);
      k.reel(mid, main.y + r + 17, r, () => turn, INK);
      k.lamp(mid, main.y + main.h - 30, 8, ended() ? RUN : INK, ended());
      // One mark for each restart so far.
      if (restart) [1.8, 3.9].forEach((from, i) => k.rect(BAD, t > from && t < loop - 0.7 ? 1 : 0.2, mid - 9 + i * 11, main.y + main.h / 2 + 8, 7, 7));
      units.forEach((b, i) => {
        const state = look(i)[1], bad = state === "crash", l = bad || state === "stopped" ? 0.5 : 1, c = bad ? BAD : INK, big = b.h > 60, fan = big && b.w > 170;
        k.chassis(b, c, l);
        const bay = { x: b.x + 14, y: b.y + (big ? 20 : 13), w: b.w - (fan ? 82 : 42), h: b.h - (big ? 40 : 26) };
        if (fan) k.fan(b.x + b.w - 37, b.y + b.h / 2, 25, state === "run" ? () => t * 3.3 : 0, c, l);
        else k.lamp(b.x + b.w - 18, b.y + b.h / 2, 4, state === "done" ? RUN : c, state === "done" || bad);
        k.bay(bay, c, l);
        k.live(bay.x, bay.y, bay.w, bay.h, (_, f = look(i)[0]) => f > 0.02 && k.cartridge(bay, bay.x, Math.max(5, bay.w * f), state === "done" ? RUN : c, { l }));
      });
    },
    over(g, w, h, bg) {
      cables.forEach((c, i) => c.draw(g, { run: css.soft, done: css.run, crash: css.bad, stopped: css.dim }[look(i)[1]], bg));
    },
  });
}

/* A routine wired to the files it may use. scene.set(false) makes it reach for
   the key, which has no socket for it. */
function Access(canvas) {
  const { INK, BAD, css, stage, route, Cable, type } = Pixels;
  const cables = [Cable(), Cable()];
  let ok = true, turn = 0, roll = 0, me, items;

  function photo(k, x, y) {
    const { p } = k;
    p.save();
    p.translate(x + 32, y + 26);
    p.rotate(-0.07);
    k.round(-32, -25, 64, 50, 2);
    k.fill(Pixels.tone(INK, 1));
    p.beginPath();
    p.rect(-28, -21, 56, 36);
    p.clip();
    p.fillStyle = k.shade(INK, 0, -21, 0, 15, 0.08, 0.5);
    p.fillRect(-28, -21, 56, 36);
    k.disc(12, -6, 8, Pixels.tone(INK, 1));
    for (const [hx, r, l] of [[-16, 34, 0.6], [16, 36, 0.4]]) {
      p.beginPath();
      p.arc(hx, 16 + r * 0.55, r, 0, 7);
      k.fill(k.shade(INK, hx - r, 0, hx + r, 0, l * 1.6, l * 0.4));
    }
    p.restore();
  }
  function disk(k, x, y) {
    k.round(x + 5.5, y + 0.5, 52, 52, 4);
    k.fill(k.shade(INK, x, y, x + 52, y + 52, 0.6, 0.3, 0.14));
    k.line(INK, 1, 1.5);
    k.round(x + 17.5, y + 1.5, 28, 17, 1);
    k.fill(k.shade(INK, x + 17, y, x + 45, y, 1, 0.55, 0.9));
    k.rect(INK, 0.03, x + 35, y + 4, 6, 11);
    k.round(x + 12.5, y + 26.5, 38, 26, 1);
    k.fill(Pixels.tone(INK, 0.98));
    for (let i = 0; i < 3; i++) k.rect(INK, 0.1, x + 17, y + 32 + i * 6, i === 2 ? 16 : 28, 1);
  }
  function key(k, x, y, c) {
    const { p } = k, cy = y + 24;
    k.round(x + 24, cy - 4, 40, 8, 2);
    k.fill(k.shade(c, 0, cy - 4, 0, cy + 4, 1, 0.3));
    for (const [dx, h] of [[46, 10], [55, 13]]) {
      p.beginPath();
      p.rect(x + dx, cy + 2, 6, h);
      k.fill(k.shade(c, x + dx, 0, x + dx + 6, 0, 0.95, 0.35));
    }
    p.beginPath();
    p.arc(x + 15, cy, 12, 0, 7);
    p.strokeStyle = k.shade(c, x + 3, cy - 12, x + 27, cy + 12, 1, 0.55, 0.2);
    p.lineWidth = 7;
    p.stroke();
  }
  const again = stage(canvas, {
    height: (w) => (w < 430 ? 254 : 236),
    step(dt, w, h) {
      if (ok) {
        turn += dt * 3;
        roll += dt * 26;
      }
      const small = w < 430;
      me = { x: 1, y: 48, w: small ? 104 : 148, h: 140 };
      const x = small ? w - 108 : w - 230;
      items = [0, 1, 2].map((i) => ({ x, y: 12 + i * 80, small }));
      const a = (i) => ({ x: me.x + me.w - 1, y: me.y + me.h / 2 + (i - 0.5) * 36 }), z = (i) => ({ x: x - 16, y: items[i].y + 26 });
      const first = cables[0].step(route(a(0), z(0), h, ok ? {} : { reach: { x: x - 20, y: items[2].y + 24 } }), dt, w, h);
      return cables[1].step(route(a(1), z(1), h), dt, w, h) || first;
    },
    paint(k) {
      const l = ok ? 1 : 0.6, c = ok ? INK : BAD;
      k.chassis(me, c, l);
      k.reel(me.x + me.w * 0.29, me.y + 40, me.w * 0.17, ok ? () => turn : turn, c, 0.9, l);
      k.reel(me.x + me.w * 0.71, me.y + 40, me.w * 0.17, ok ? () => turn * 1.3 + 1 : turn * 1.3 + 1, c, 0.7, l);
      const bay = { x: me.x + 18, y: me.y + 76, w: me.w - 36, h: 24 };
      k.bay(bay, c, l);
      if (ok) k.live(bay.x, bay.y, bay.w, bay.h, () => k.tape(bay, roll, c, l));
      else k.clip(bay, () => k.tape(bay, roll, c, l));
      photo(k, items[0].x, items[0].y);
      disk(k, items[1].x, items[1].y);
      key(k, items[2].x, items[2].y, ok ? INK : BAD);
    },
    over(g, w, h, bg) {
      cables[1].draw(g, ok ? css.run : css.dim, bg);
      cables[0].draw(g, ok ? css.run : css.bad, bg);
      type(g, 13);
      g.textAlign = "center";
      g.fillStyle = bg;
      g.beginPath();
      g.roundRect(me.x + me.w / 2 - 32, me.y + me.h - 32, 64, 21, 3);
      g.fill();
      g.fillStyle = ok ? css.ink : css.bad;
      g.fillText("backup", me.x + me.w / 2, me.y + me.h - 17);
      g.textAlign = "left";
      [["./photos", "read"], ["./backup", "write"], ["../.ssh", ok ? "not listed" : "refused"]].forEach(([name, what], i) => {
        const o = items[i], bad = i === 2 && !ok;
        if (o.small) {
          g.fillStyle = bad ? css.bad : css.soft;
          g.fillText(i === 2 ? what : name, o.x, o.y + 71);
          return;
        }
        g.fillStyle = bad ? css.bad : css.ink;
        g.fillText(name, o.x + 84, o.y + 22);
        g.fillStyle = bad ? css.bad : css.soft;
        g.fillText(what, o.x + 84, o.y + 42);
      });
    },
  });
  return {
    set(next) {
      ok = next;
      again();
    },
  };
}
