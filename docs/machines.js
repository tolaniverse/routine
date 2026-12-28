/* The cluster as pixel-art machines: the controller on the left, a rack unit per
   server on the right, a cable to each. Used by the dashboard and how-it-works.

   const scene = Machines(canvas)
   scene.set({ on, waiting, servers: [{ name, note, state, blocks }] })
     state:  "ok", "busy" (its note stands out) or "lost" (unplugged, fan stopped)
     blocks: [{ id, size, kind }], size as a part of the server's memory,
             kind "run", "job", "new" or "bad"
   scene.pulse(name)   a report travels to the controller and the reply back

   Machines are painted in greys, then every pixel is turned fully on or off
   against a pattern (ordered dithering). Cables and text are drawn on top. */
function Machines(canvas) {
  const INK = [255, 253, 243], RUN = [191, 255, 212], BAD = [255, 163, 141];
  const css = { ink: "#ededed", soft: "#a3a3a3", run: "#8fbf9f", bad: "#e08f7c", bg: "#0c0c0c" };
  const calm = matchMedia("(prefers-reduced-motion: reduce)").matches;
  const UNIT = 74, STEP = 108, TOP = 24;
  const g = canvas.getContext("2d"), art = document.createElement("canvas"), p = art.getContext("2d", { willReadFrequently: true });
  const born = new Map(), cables = new Map();
  let world = null, turn = 0, fans = new Map(), last = 0, artAt = -1e9, dirty = true, seen = true, first = true, running = false;

  /* 8 x 8 Bayer pattern, 0..1 */
  const pattern = Array.from({ length: 64 }, (_, i) => {
    let x = i % 8, y = i >> 3, v = 0;
    for (let b = 2; b >= 0; b--) { v += (((x ^ y) & 1) * 2 + (y & 1)) << (2 * b); x >>= 1; y >>= 1 }
    return (v + .5) / 64;
  });
  const tone = (c, l) => `rgb(${c.map(v => Math.round(v * Math.min(1, l)))})`;

  function layout() {
    const w = canvas.clientWidth, n = world.servers.length, small = w < 560;
    const h = Math.max(small ? 190 : 250, n * STEP - 6), cw = small ? 104 : Math.min(200, w * .25), ch = small ? 180 : 236;
    const sw = small ? Math.round(w * .5) : Math.min(420, Math.round(w * .47));
    const top = Math.max(0, (h - (n * STEP - 6)) / 2);
    return { w, h, small, c: { x: 2, y: Math.round((h - ch) / 2), w: Math.round(cw), h: ch }, s: i => ({ x: w - sw - 2, y: Math.round(top + i * STEP + TOP), w: sw, h: UNIT }) };
  }

  /* ---- painting in greys ---- */
  function round(x, y, w, h, r) { p.beginPath(); p.roundRect(x, y, w, h, r) }
  function shade(c, x0, y0, x1, y1, ...stops) { const f = p.createLinearGradient(x0, y0, x1, y1); stops.forEach((l, i) => f.addColorStop(i / (stops.length - 1), tone(c, l))); return f }
  function line(c, l, width = 1) { p.strokeStyle = tone(c, l); p.lineWidth = width; p.stroke() }
  function disc(x, y, r, fill) { p.beginPath(); p.arc(x, y, r, 0, 7); p.fillStyle = fill; p.fill() }

  function chassis(b, c, bright) {
    round(b.x + .5, b.y + .5, b.w - 1, b.h - 1, 9); p.fillStyle = shade(c, b.x, b.y, b.x + b.w * .25, b.y + b.h, .85 * bright, .4 * bright, .22 * bright, .5 * bright); p.fill(); line(c, 1, 1.5);
    round(b.x + 6.5, b.y + 6.5, b.w - 13, b.h - 13, 5); p.fillStyle = shade(c, b.x, b.y, b.x + b.w, b.y + b.h, .1, .2 * bright, .08); p.fill(); line([0, 0, 0], 1, 2);
    round(b.x + 8.5, b.y + 8.5, b.w - 17, b.h - 17, 4); line(c, .55 * bright);
  }
  function screw(x, y, c, a) {
    disc(x, y, 4, tone(c, .95)); disc(x, y, 2.5, tone(c, .25));
    p.beginPath(); p.moveTo(x - 3 * Math.cos(a), y - 3 * Math.sin(a)); p.lineTo(x + 3 * Math.cos(a), y + 3 * Math.sin(a)); line(c, 1);
  }
  function fan(x, y, r, a, c, bright) {
    disc(x, y, r, tone(c, .05)); p.beginPath(); p.arc(x, y, r, 0, 7); line(c, 1, 1.5);
    for (let i = 0; i < 7; i++) {
      const s = a + i * Math.PI * 2 / 7;
      p.beginPath(); p.moveTo(x + 5 * Math.cos(s), y + 5 * Math.sin(s));
      p.quadraticCurveTo(x + r * .65 * Math.cos(s - .25), y + r * .65 * Math.sin(s - .25), x + (r - 3) * Math.cos(s + .1), y + (r - 3) * Math.sin(s + .1));
      p.arc(x, y, r - 3, s + .1, s + .72); p.closePath();
      p.fillStyle = shade(c, x + r * Math.cos(s), y + r * Math.sin(s), x + r * Math.cos(s + .7), y + r * Math.sin(s + .7), .9 * bright, .18 * bright); p.fill();
    }
    p.beginPath(); p.arc(x, y, r * .72, 0, 7); line(c, .5 * bright); disc(x, y, 6, tone(c, .95)); disc(x, y, 3, tone(c, .05));
  }
  function cartridge(b, x, w, kind, id, age, time, alive) {
    const c = kind === "run" ? RUN : kind === "bad" ? BAD : INK, y = b.y - (1 - age) * (b.h + 4), k = kind === "bad" ? .55 : 1;
    round(x + .5, y + .5, w - 1, b.h - 1, 2); p.fillStyle = shade(c, x, y, x + w, y, .95 * k, .5 * k, .32 * k, .6 * k); p.fill(); line(c, 1);
    if (w > 11) for (let i = 0; i < 3; i++) { p.fillStyle = tone(c, .04); p.fillRect(x + 4, y + 5 + i * 3, w - 8, 1) }
    const lit = kind === "run" || kind === "job" ? !alive || calm || Math.sin(time / 260 + id * 2.4) > -.55 : false;
    p.fillStyle = tone(c, .04); p.fillRect(x + w / 2 - 3, y + b.h - 11, 6, 6);
    if (lit) { p.fillStyle = tone(c, 1); p.fillRect(x + w / 2 - 2, y + b.h - 10, 4, 4) }
  }
  function server(s, b, time) {
    const lost = s.state === "lost", c = lost ? BAD : INK, bright = lost ? .55 : 1, wide = b.w > 250;
    chassis(b, c, bright);
    for (const [x, y, a] of [[14, 14, .6], [14, b.h - 14, 2.1]]) screw(b.x + x, b.y + y, c, a);
    /* a vent between the screws */
    for (let i = 0; i < 4; i++) { p.fillStyle = tone(c, .7 * bright); p.fillRect(b.x + 11, b.y + 25 + i * 7, 7, 2) }
    const r = 25, right = wide ? r * 2 + 22 : 14;
    if (wide) fan(b.x + b.w - r - 13, b.y + b.h / 2, r, fans.get(s.name) || 0, c, bright);
    const bay = { x: b.x + 26, y: b.y + 14, w: b.w - 26 - right, h: b.h - 28 };
    round(bay.x - 2.5, bay.y - 2.5, bay.w + 5, bay.h + 5, 3); p.fillStyle = tone(c, .03); p.fill(); line(c, .8 * bright);
    p.save(); p.beginPath(); p.rect(bay.x, bay.y, bay.w, bay.h); p.clip();
    for (let i = 1; i < 8; i++) { p.fillStyle = tone(c, .4); p.fillRect(Math.round(bay.x + bay.w * i / 8), bay.y, 1, 3); p.fillRect(Math.round(bay.x + bay.w * i / 8), bay.y + bay.h - 3, 1, 3) }
    let at = 0;
    for (const k of s.blocks) {
      const from = Math.round(at * bay.w), to = Math.round((at += k.size) * bay.w), t = calm ? 1 : Math.min(1, (time - (born.get(k.id) ?? -1e9)) / 420);
      cartridge(bay, bay.x + from, Math.max(5, to - from - 1), k.kind, k.id, 1 - (1 - t) ** 3, time, !lost);
    }
    p.restore();
  }
  function reel(x, y, r, a, c, full, bright) {
    disc(x, y, r, tone(c, .06)); p.beginPath(); p.arc(x, y, r, 0, 7); line(c, 1, 1.5);
    const f = p.createConicGradient(.6, x, y); [.75, .2, .12, .6, .85, .25, .15, .75].forEach((l, i) => f.addColorStop(i / 7, tone(c, l * bright)));
    disc(x, y, r * full, f);
    for (let i = 0; i < 3; i++) { const s = a + i * Math.PI * 2 / 3; disc(x + r * .5 * Math.cos(s), y + r * .5 * Math.sin(s), r * .2, tone(c, .02)); p.beginPath(); p.arc(x + r * .5 * Math.cos(s), y + r * .5 * Math.sin(s), r * .2, 0, 7); line(c, .8 * bright) }
    disc(x, y, r * .17, tone(c, 1)); disc(x, y, r * .08, tone(c, 0));
  }
  function controller(b) {
    const c = world.on ? INK : BAD, bright = world.on ? 1 : .55, r = Math.min(b.w * .2, 38), ry = b.y + r + 20;
    chassis(b, c, bright);
    const x1 = b.x + b.w * .29, x2 = b.x + b.w * .71;
    p.beginPath(); p.moveTo(x1, ry + r); p.lineTo(b.x + b.w / 2 - 7, ry + r + 9); p.lineTo(b.x + b.w / 2 + 7, ry + r + 9); p.lineTo(x2, ry + r); line(c, .9 * bright);
    reel(x1, ry, r, turn, c, .92, bright); reel(x2, ry, r, turn * 1.2 + 1, c, .74, bright);
    round(b.x + b.w / 2 - 9.5, ry + r + 5.5, 19, 9, 2); p.fillStyle = tone(c, .8 * bright); p.fill(); line(c, 1);
    /* the tray: a punch card for each thing waiting */
    const tray = { x: b.x + 16, y: b.y + b.h - 26, w: b.w - 32 }, n = Math.min(world.waiting, 8);
    for (let i = n - 1; i >= 0; i--) {
      const x = tray.x + 6 + i * 2, y = tray.y - 22 - i * 4, w = tray.w - 12 - n * 2;
      p.beginPath(); p.moveTo(x + 7, y); p.lineTo(x + w, y); p.lineTo(x + w, tray.y + 6); p.lineTo(x, tray.y + 6); p.lineTo(x, y + 7); p.closePath();
      p.fillStyle = shade(BAD, x, y, x + w, y + 30, 1, .62); p.fill(); line([0, 0, 0], 1);
      if (!i) for (let k = 0; k < w - 16; k += 5) for (let q = 0; q < 3; q++) if ((k * 7 + q * 5) % 4 < 2) { p.fillStyle = tone(BAD, .03); p.fillRect(x + 9 + k, y + 5 + q * 5, 2, 3) }
    }
    round(tray.x + .5, tray.y + .5, tray.w - 1, 11, 3); p.fillStyle = shade(c, 0, tray.y, 0, tray.y + 11, .9 * bright, .3 * bright); p.fill(); line(c, 1);
    p.fillStyle = tone(c, .03); p.fillRect(tray.x + 5, tray.y + 4, tray.w - 10, 3);
  }

  function paint(L, time) {
    if (art.width !== L.w || art.height !== L.h) { art.width = L.w; art.height = L.h }
    p.clearRect(0, 0, L.w, L.h);
    controller(L.c); world.servers.forEach((s, i) => server(s, L.s(i), time));
    const image = p.getImageData(0, 0, L.w, L.h), d = image.data;
    for (let i = 0, k = 0; i < d.length; i += 4, k++) {
      const m = Math.max(d[i], d[i + 1], d[i + 2]);
      if (d[i + 3] < 128 || m < 18 || m / 255 <= pattern[(Math.floor(k / L.w) & 7) * 8 + (k % L.w & 7)]) { d[i + 3] = 0; continue }
      const f = 255 / m * (d[i] - d[i + 2] < 25 && d[i + 1] - d[i] < 25 ? .91 : d[i] > d[i + 1] ? .88 : .77);
      d[i] *= f; d[i + 1] *= f; d[i + 2] *= f; d[i + 3] = 255;
    }
    p.putImageData(image, 0, 0);
  }

  /* ---- cables: each free point follows its target on a spring ---- */
  const spring = (o, tx, ty, k, damp, dt) => { o.vx += ((tx - o.x) * k - o.vx * damp) * dt; o.vy += ((ty - o.y) * k - o.vy * damp) * dt; o.x += o.vx * dt; o.y += o.vy * dt };
  const still = (o, tx, ty) => Math.hypot(o.vx, o.vy) < 1 && Math.hypot(tx - o.x, ty - o.y) < .3;
  function ends(L, i) {
    const b = L.s(i), n = world.servers.length, gap = Math.min(30, (L.c.h - 60) / Math.max(1, n));
    const a = { x: L.c.x + L.c.w - 1, y: L.c.y + L.c.h / 2 + (i - (n - 1) / 2) * gap }, z = { x: b.x, y: b.y + b.h / 2 }, reach = z.x - a.x;
    const loose = world.servers[i].state === "lost";
    const e = loose ? { x: z.x - Math.min(34, reach * .3), y: Math.min(L.h - 6, z.y + 32) } : z;
    return { a, z, e, loose, q: loose ? { x: e.x - reach * .12, y: e.y - 52 } : { x: e.x - reach * .5, y: e.y + 8 }, out: { x: a.x + reach * .5, y: a.y + 14 } };
  }
  function move(L, dt) {
    let busy = false;
    world.servers.forEach((s, i) => {
      const t = ends(L, i); let c = cables.get(s.name);
      if (!c || c.w !== L.w || c.h !== L.h || calm) cables.set(s.name, c = { w: L.w, h: L.h, e: { ...t.e, vx: 0, vy: 0 }, q: { ...t.q, vx: 0, vy: 0 }, pulse: c ? c.pulse : -1 });
      for (let left = dt; left > 0; left -= .008) { const h = Math.min(.008, left); spring(c.e, t.e.x, t.e.y, 170, t.loose ? 9 : 20, h); spring(c.q, t.q.x, t.q.y, 90, 7, h) }
      if (c.pulse >= 0) { c.pulse += dt / 1.3; if (c.pulse > 1 || t.loose) c.pulse = -1; busy = true }
      if (!still(c.e, t.e.x, t.e.y) || !still(c.q, t.q.x, t.q.y)) busy = true;
    });
    return busy;
  }
  function socket(x, y, colour) {
    g.beginPath(); g.arc(x, y, 5.5, 0, 7); g.fillStyle = css.bg; g.fill(); g.lineWidth = 1.5; g.strokeStyle = css.ink; g.stroke();
    if (colour) { g.beginPath(); g.arc(x, y, 3, 0, 7); g.fillStyle = colour; g.fill() }
  }
  function wires(L) {
    world.servers.forEach((s, i) => {
      const { a, z, out, loose } = ends(L, i), c = cables.get(s.name), colour = loose ? css.bad : world.on ? css.run : "#6a6a6a";
      const path = (dx = 0) => { g.beginPath(); g.moveTo(a.x, a.y); g.bezierCurveTo(out.x + dx, out.y + dx, c.q.x - dx, c.q.y + dx, c.e.x, c.e.y) };
      g.lineCap = "round"; path(); g.strokeStyle = css.bg; g.lineWidth = 6; g.stroke();
      path(2.5); g.globalAlpha = .3; g.strokeStyle = colour; g.lineWidth = 1.5; g.stroke(); g.globalAlpha = 1;
      path(); g.lineWidth = 2; g.stroke();
      if (c.pulse >= 0) {
        const there = c.pulse < .5, f = there ? 1 - c.pulse * 2 : c.pulse * 2 - 1, at = u => { const v = 1 - u; return [v * v * v * a.x + 3 * v * v * u * out.x + 3 * v * u * u * c.q.x + u * u * u * c.e.x, v * v * v * a.y + 3 * v * v * u * out.y + 3 * v * u * u * c.q.y + u * u * u * c.e.y] };
        g.beginPath(); for (let k = 0; k <= 10; k++) { const u = Math.max(0, Math.min(1, f + (k / 10 - .5) * .16)); g[k ? "lineTo" : "moveTo"](...at(u)) }
        g.strokeStyle = "#fff"; g.lineWidth = 2.5; g.stroke();
      }
      socket(a.x, a.y, colour); socket(z.x, z.y, loose ? null : colour);
      if (loose || Math.hypot(c.e.x - z.x, c.e.y - z.y) > 2) { g.beginPath(); g.arc(c.e.x, c.e.y, 3.5, 0, 7); g.fillStyle = colour; g.fill() }
    });
  }
  function words(L) {
    g.font = '13px "JetBrains Mono", ui-monospace, monospace'; g.textBaseline = "alphabetic";
    const fit = (t, w) => { while (t.length > 2 && g.measureText(t).width > w) t = t.slice(0, -2) + "…"; return t };
    world.servers.forEach((s, i) => {
      const b = L.s(i), note = s.note || "", nw = note ? g.measureText(note).width : 0;
      g.textAlign = "left"; g.fillStyle = s.state === "lost" ? css.bad : css.ink; g.fillText(fit(s.name, b.w - nw - 14), b.x + 2, b.y - 8);
      g.textAlign = "right"; g.fillStyle = s.state === "ok" ? css.soft : css.bad; g.fillText(note, b.x + b.w - 2, b.y - 8);
    });
    const c = L.c, y = c.y + c.h - 26 - (world.waiting ? 34 + Math.min(world.waiting, 8) * 4 : 18), text = !world.on ? "down" : world.waiting ? `${world.waiting} waiting` : "controller";
    g.textAlign = "center"; const w = g.measureText(text).width;
    g.fillStyle = css.bg; g.beginPath(); g.roundRect(c.x + c.w / 2 - w / 2 - 7, y - 14, w + 14, 20, 3); g.fill();
    g.fillStyle = world.on && !world.waiting ? css.ink : css.bad; g.fillText(text, c.x + c.w / 2, y); g.textAlign = "left";
  }

  function frame(now) {
    running = false;
    if (!world || !canvas.clientWidth) return;
    const dt = Math.min(.05, (now - last) / 1000 || 0), L = layout(), ratio = devicePixelRatio || 1; last = now;
    if (canvas.width !== Math.round(L.w * ratio) || canvas.height !== Math.round(L.h * ratio)) { canvas.width = Math.round(L.w * ratio); canvas.height = Math.round(L.h * ratio); canvas.style.height = L.h + "px"; dirty = true }
    const busy = move(L, dt), due = now - artAt > 80;
    if (!calm) { if (world.on) turn += dt * 1.1; for (const s of world.servers) if (s.state !== "lost") fans.set(s.name, (fans.get(s.name) || 0) + dt * 3.2) }
    if (dirty || due) { paint(L, now); artAt = now }
    if (dirty || due || busy) {
      g.setTransform(ratio, 0, 0, ratio, 0, 0); g.clearRect(0, 0, L.w, L.h);
      g.imageSmoothingEnabled = false; g.drawImage(art, 0, 0); wires(L); words(L);
    }
    dirty = false;
    if (!calm) wake();
  }
  function wake() { if (!running && seen) { running = true; requestAnimationFrame(frame) } }
  new IntersectionObserver(([e]) => { seen = e.isIntersecting; dirty = true; wake() }).observe(canvas);
  new ResizeObserver(() => { dirty = true; wake() }).observe(canvas.parentElement);
  document.fonts.ready.then(() => { dirty = true; wake() });

  return {
    set(next) {
      const now = performance.now();
      for (const s of next.servers) for (const b of s.blocks) if (!born.has(b.id)) born.set(b.id, first ? -1e9 : now);
      const ids = new Set(next.servers.flatMap(s => s.blocks.map(b => b.id)));
      for (const id of born.keys()) if (!ids.has(id)) born.delete(id);
      world = next; first = false; dirty = true; wake();
    },
    pulse(name) { const c = cables.get(name); if (c && !calm) { c.pulse = 0; wake() } }
  };
}
