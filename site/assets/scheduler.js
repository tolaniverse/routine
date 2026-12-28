"use strict";
/* The demos on the scheduler case study. */
{
  const $ = (id) => document.getElementById(id);
  const names = ["a", "b", "c"], calm = Pixels.calm;
  const press = (box, on) => {
    for (const b of box.querySelectorAll("[data-pick]")) b.setAttribute("aria-pressed", b.dataset.pick === on);
  };
  const choices = (box, list, pick) => {
    for (const name of list) {
      const b = document.createElement("button");
      b.type = "button";
      b.textContent = b.dataset.pick = name;
      b.onclick = () => pick(name);
      box.append(b);
    }
  };

  /* ---- Losing a server. Everything is worked out from the time t.
     Agents report every 5 s: a at 0, b at 1, c at 2. The cut is at 12, so a was
     last heard at 10 and is given up at b's report at 41. a is back at 60. ---- */
  const g = (s) => `<span class="yes">${s}</span>`, r = (s) => `<span class="no">${s}</span>`;
  const at = (t, list) => list.reduce((v, [from, x]) => (t >= from ? x : v), list[0][1]);
  const cutA = (n, t) => n === "a" && t >= 12 && t < 60;
  const modes = {
    "Web copy": {
      intro: "A web service runs on servers a and b. Server a loses its network at 12 seconds.",
      cut: cutA,
      say: [
        [0, "Every agent reports every 5 seconds. All is well."],
        [12, "Server a is cut off. Its container is still running, but the controller can't know that."],
        [41, "After 30 seconds of silence, the controller starts a replacement on c. For now there may be three copies, which is fine for a web server."],
        [60, "Server a is back. Attempt 1 is no longer on its list, so its agent removes it."],
        [65, "Its next report confirms that. Two copies again."],
      ],
      rows: (t) => [
        ["1", "a", at(t, [[0, g("running")], [41, r("superseded")], [65, "stopped"]]), t < 60 ? g("running") : "removed"],
        ["2", "b", g("running"), g("running")],
        ["3", "c", at(t, [[0, "–"], [41, "assigned"], [47, g("running")]]), t < 42 ? "–" : g("running")],
      ],
      has: (n, t) => (n === "a" ? t < 60 : n === "b" || t >= 42),
    },
    "One-off job": {
      intro: "An import job runs once, on server a. Server a loses its network at 12 seconds.",
      cut: cutA,
      say: [
        [0, "The import is running on server a."],
        [12, "Server a is cut off. The import carries on."],
        [41, "The controller marks it unknown: it may have finished, failed or still be running. It doesn't start another."],
        [50, "On server a, the import finishes. Nobody can hear it yet."],
        [60, "Server a is back and reports the exit code. The import ran once."],
      ],
      rows: (t) => [["1", "a", at(t, [[0, g("running")], [41, r("unknown")], [60, "succeeded"]]), at(t, [[0, g("running")], [50, "exited 0"], [60, "removed"]])]],
      has: (n, t) => n === "a" && t < 50,
    },
    "Job, retry allowed": {
      intro: "The same import, but you said that running it twice is safe.",
      cut: cutA,
      say: [
        [0, "The job was sent with retry_unknown set to true."],
        [12, "Server a is cut off. The import carries on."],
        [41, "A second attempt starts on b, while the first is still running on a."],
        [50, "The first one finishes on a, so the work was done twice. You allowed that."],
        [60, "Server a is back. Its result belongs to an old attempt, so it doesn't count."],
      ],
      rows: (t) => [
        ["1", "a", at(t, [[0, g("running")], [41, r("superseded")], [65, "stopped"]]), at(t, [[0, g("running")], [50, "exited 0"], [60, "removed"]])],
        ["2", "b", at(t, [[0, "–"], [41, "assigned"], [46, g("running")]]), t < 41 ? "–" : g("running")],
      ],
      has: (n, t) => (n === "a" ? t < 50 : n === "b" && t >= 41),
    },
    Controller: {
      intro: "This time the controller itself stops, at 12 seconds.",
      down: (t) => t >= 12 && t < 48,
      cut: (n, t) => t >= 12 && t < 48,
      say: [
        [0, "A web service runs on servers a and b."],
        [12, "The controller is down. Containers don't need it, so they keep running."],
        [48, "It's back, and reads its decisions from Postgres. Every server gets a fresh 30 seconds to report, so none is given up by mistake."],
        [52, "All three have reported. Nothing was restarted and nothing moved."],
      ],
      rows: (t) => ["a", "b"].map((n, i) => [String(i + 1), n, t >= 12 && t < 48 ? r("down") : g("running"), g("running")]),
      has: (n) => n !== "c",
    },
  };
  const lost = Machines($("lost")), END = 70;
  let mode, t = 0, before = 0, playing = false, prev = 0, said, listed;
  function show() {
    const m = modes[mode], down = !!m.down?.(t);
    lost.set({
      on: !down, waiting: 0,
      servers: names.map((n, i) => {
        const off = m.cut(n, t) && !down;
        return { name: "server " + n, note: off ? "cut off" : "", state: off ? "lost" : "ok", blocks: m.has(n, t) ? [{ id: i + 1, size: 0.5, kind: "run" }] : [] };
      }),
    });
    if (playing) names.forEach((n, i) => !m.cut(n, t) && t >= i && Math.floor((t - i) / 5) > Math.floor((before - i) / 5) && lost.pulse("server " + n));
    before = t;
    const say = at(t, m.say), rows = m.rows(t).map((x) => `<tr>${x.map((c) => `<td>${c}</td>`).join("")}</tr>`).join("");
    if (say !== said) $("lost-say").textContent = said = say;
    if (rows !== listed) $("lost-rows").innerHTML = listed = rows;
    $("clock").textContent = Math.round(t) + " s";
    $("time").value = t;
    $("time").style.setProperty("--at", (t / END) * 100 + "%");
    $("time").setAttribute("aria-valuetext", Math.round(t) + " seconds");
  }
  function play(on) {
    if (on && t >= END) t = 0;
    const start = on && !playing;
    playing = on;
    $("play").textContent = on ? "Pause" : t >= END ? "Replay" : "Play";
    if (start) {
      prev = performance.now();
      requestAnimationFrame(tick);
    }
  }
  function tick(now) {
    if (!playing) return;
    t = Math.min(END, t + (Math.min(100, now - prev) / 1000) * 4);
    prev = now;
    show();
    if (t >= END) play(false);
    else requestAnimationFrame(tick);
  }
  function pickMode(name, go = !calm) {
    mode = name;
    t = before = 0;
    $("lost-intro").textContent = modes[name].intro;
    press($("modes"), name);
    play(go);
    show();
  }
  choices($("modes"), Object.keys(modes), (n) => pickMode(n));
  $("play").onclick = () => play(!playing);
  $("time").oninput = (e) => {
    t = +e.target.value;
    play(false);
    show();
  };
  pickMode("Web copy", false);
  if (!calm)
    new IntersectionObserver(([e], o) => {
      if (!e.isIntersecting) return;
      o.disconnect();
      if (t === 0) play(true);
    }, { threshold: 0.6 }).observe($("lost"));

  /* ---- Picking a server: the rules from the scheduler's reconcile() ---- */
  const place = Machines($("place"));
  let drained, tasks, count, uid = 0;
  const free = (n) => 256 - tasks.filter((x) => x.on === n).reduce((s, x) => s + x.mem, 0);
  function settle(x) {
    const open = names.filter((n) => !drained[n] && free(n) >= x.mem);
    if (!open.length) return;
    const copies = (n) => (x.kind === "web" ? tasks.filter((o) => o.on === n && o.kind === "web").length : 0);
    const few = Math.min(...open.map(copies)), fewest = open.filter((n) => copies(n) === few);
    const room = Math.max(...fewest.map(free)), best = fewest.filter((n) => free(n) === room);
    x.on = best[0];
    return `${x.name} goes to ${x.on}: ` + (open.length === 1 ? "it's the only server that can take it."
      : fewest.length === 1 ? `it runs the fewest web copies (${few}).`
      : best.length === 1 ? `it has the most free memory (${room} MiB).`
      : "it's a tie, so the first by name wins.");
  }
  function reconcile(first = []) {
    const lines = [...first];
    for (const x of tasks.filter((x) => !x.on).sort((x, y) => x.kind.localeCompare(y.kind) || x.id - y.id)) lines.push(settle(x));
    const waiting = tasks.filter((x) => !x.on);
    if (waiting.length) lines.push(`Waiting for room: ${waiting.map((x) => x.name).join(", ")}.`);
    $("place-say").replaceChildren(...lines.filter(Boolean).map((l) => Object.assign(document.createElement("p"), { textContent: l })));
    names.forEach((n, i) => {
      const b = $("drain").children[i];
      b.setAttribute("aria-pressed", drained[n]);
      b.textContent = drained[n] ? `Server ${n} is draining` : `Drain server ${n}`;
    });
    place.set({
      on: true, waiting: waiting.length,
      servers: names.map((n, i) => ({
        name: "server " + n, note: drained[n] ? "draining" : `${free(n)} MiB free`, state: drained[n] ? "busy" : "ok",
        // A copy that moves is a new container.
        blocks: tasks.filter((x) => x.on === n).map((x) => ({ id: x.uid * 3 + i, size: x.mem / 256, kind: x.kind === "web" ? "run" : "job" })),
      })),
    });
  }
  const add = (kind) => tasks.push({ uid: ++uid, kind, id: ++count[kind], name: `${kind} ${count[kind]}`, mem: kind === "web" ? 32 : 96, on: null });
  const press1 = (kind) => () => {
    if (tasks.filter((x) => !x.on).length >= 3) return ($("place-say").textContent = "The servers are full. Reset to start again.");
    add(kind);
    reconcile();
  };
  const reset = () => {
    drained = { a: false, b: false, c: false };
    tasks = [];
    count = { web: 0, import: 0 };
    add("web");
    add("web");
    reconcile();
  };
  for (const n of names) {
    const b = document.createElement("button");
    b.type = "button";
    b.onclick = () => {
      drained[n] = !drained[n];
      if (drained[n]) for (const x of tasks) if (x.on === n && x.kind === "web") x.on = null;
      reconcile([drained[n] ? `Server ${n} is draining. Its web copies move, and its jobs finish where they are.` : `Server ${n} is back. Nothing moves to it until something needs a place.`]);
    };
    $("drain").append(b);
  }
  $("add-web").onclick = press1("web");
  $("add-job").onclick = press1("import");
  $("reset").onclick = reset;
  reset();
}
