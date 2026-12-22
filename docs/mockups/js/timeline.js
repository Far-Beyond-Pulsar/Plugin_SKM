// The time surface the Sequence, Montage and Pose Search editors share: ruler, zoom, pan, snapping, playhead, rows.
class Timeline extends Surface {
  constructor(host, ed, rows, o = {}) {
    super(host, (s, x) => this.paint(x), { drag: (a, b) => b === 1 ? this.pan(a.dx) : this.marquee(a), up: () => { this.mq = null; }, click: () => o.empty?.(), menu: (a) => o.menu?.(a, this), dbl: (a) => o.dbl?.(a, this), wheel: (e, x) => { if (e.ctrlKey || e.metaKey) this.zoom(Math.exp(-e.deltaY * .002), x); else if (e.shiftKey) this.pan(-(e.deltaY || e.deltaX)); else this.sy = clamp((this.sy || 0) + e.deltaY * .5, 0, Math.max(0, this.full - this.h + 26)); } });
    this.ed = ed; this.rows = rows; this.to = o; this.gut = o.gutter ?? 200; this.snap = true; this.sy = 0; this.fit();
  }
  fit() { this.pps = null; }
  X(t) { return this.gut + 14 + (t - this.t0) * this.pps; } T(x) { return this.t0 + (x - this.gut - 14) / this.pps; }
  sn(t, extra = []) { if (!this.snap) return t; for (const e of extra) if (Math.abs(e - t) * this.pps < 7) return e; return Math.round(t * this.ed.fps) / this.ed.fps; }
  zoom(k, x) { this.auto = false; const t = this.T(x); this.pps = clamp(this.pps * k, 40, 4000); this.t0 = t - (x - this.gut - 14) / this.pps; this.lim(); }
  pan(dx) { this.t0 -= dx / this.pps; this.lim(); } lim() { const s = (this.w - this.gut - 28) / this.pps; this.t0 = clamp(this.t0, -.1, Math.max(0, this.ed.length - s + .15)); }
  marquee(a) { if (a.sx < this.gut || !this.to.marquee) return; this.mq = [Math.min(a.sx, a.x), Math.min(a.sy, a.y), Math.abs(a.x - a.sx), Math.abs(a.y - a.sy)]; this.mqNew = new Set(); }
  paint(x) {
    const g = this.gut, W = this.w, H = this.h, R = 24, L = this.ed.length; if (!this.pps || (this.auto && this.fw !== W)) { this.auto = true; this.fw = W; this.t0 = 0; this.pps = (W - g - 34) / Math.max(L, .1); }
    x.fillStyle = "#0a0a0a"; x.fillRect(0, 0, W, H); x.fillStyle = "#101010"; x.fillRect(this.X(0), R, L * this.pps, H - R);
    const f = this.ed.fps, st = [1, 2, 5, 10, 15, 30, 60, 150, 300].find((s) => s / f * this.pps >= 52) || 300, mi = [1, 2, 5, 10, 15, 30].find((s) => s / f * this.pps >= 8) || 30, last = Math.min(Math.round(L * f), Math.ceil(this.T(W) * f));
    for (let i = Math.max(0, Math.floor(this.T(g) * f / mi) * mi); i <= last; i += mi) this.line(this.X(i / f), R, this.X(i / f), H, i % st ? "#161616" : "#202020");
    // rows
    const rows = this.rows(this); this.full = rows.reduce((a, r) => a + r.h, 0) + R; let y = R - this.sy; x.save(); x.beginPath(); x.rect(0, R, W, H - R); x.clip(); const saved = this.hits;
    for (const r of rows) {
      if (r.pin) r.h = Math.max(r.h, H - y); if (y + r.h > R && y < H) {
        if (r.sel) { x.fillStyle = "#1e40af40"; x.fillRect(0, y, W, r.h); } else if (r.bg) { x.fillStyle = r.bg; x.fillRect(0, y, W, r.h); } this.line(0, y + r.h - .5, W, y + r.h - .5, "#1c1c1c");
        const yy = y; this.hits.push({ id: "bg" + r.id, x: g, y, w: W - g, h: r.h, click: () => { this.to.empty?.(); r.empty?.(); }, drag: (a) => this.marquee(a), up: () => { this.mq = null; }, menu: r.menu, dbl: r.dbl && ((a) => r.dbl(a, this.sn(this.T(a.x)))) });
        x.save(); x.beginPath(); x.rect(g, Math.max(R, y), W - g, r.h); x.clip(); r.draw?.(x, yy, r.h); x.restore();
        x.fillStyle = r.sel ? "#14204a" : r.bg || "#0a0a0a"; x.fillRect(0, y, g, r.h); const mid = r.pin || r.h > 60 ? y + 14 : y + r.h / 2; let lx = 10 + (r.ind || 0) * 13;
        if (r.pick) this.hits.push({ id: "row" + r.id, x: 0, y, w: g, h: r.h, click: r.pick, menu: r.menu }); if (r.open != null) { const a = r.open; x.beginPath(); if (a) { x.moveTo(lx, mid - 2.5); x.lineTo(lx + 4, mid + 2); x.lineTo(lx + 8, mid - 2.5); } else { x.moveTo(lx + 2, mid - 4); x.lineTo(lx + 6, mid); x.lineTo(lx + 2, mid + 4); } x.strokeStyle = "#a3a3a3"; x.lineWidth = 1.3; x.stroke(); this.hits.push({ x: lx - 6, y, w: 22, h: r.h, id: "tw" + r.id, click: r.toggle }); } lx += r.open != null || r.ind ? 15 : 0;
        if (r.color) { this.box(lx, mid - 4, 8, 8, 2, r.color); lx += 14; } x.font = (r.bold ? "bold " : "") + "12px Arial"; this.text(r.label, lx, mid, r.dim ? "#8a8a8a" : "#fafafa", g - lx - (r.right ? 58 : 34)); x.font = "12px Arial"; if (r.right) { x.textAlign = "right"; this.text(r.right, g - (r.add ? 30 : 10), mid, "#8a8a8a"); x.textAlign = "left"; }
        if (r.add) { const h = this.hit({ id: "add" + r.id, x: g - 26, y: mid - 10, w: 20, h: 20, click: r.add, tip: r.addTip }); this.box(g - 26, mid - 9, 18, 18, 4, h ? "#333" : null); this.line(g - 21, mid, g - 13, mid, "#d4d4d4", 1.4); this.line(g - 17, mid - 4, g - 17, mid + 4, "#d4d4d4", 1.4); }
      } y += r.h; if (y > H) break;
    }
    x.restore(); this.hits = saved.filter((k) => k.test || k.y + k.h > R);
    // outside the clip, ruler, gutter edge, playhead
    x.fillStyle = "#0a0a0a99"; const e = this.X(L); x.fillRect(e, R, W - e, H - R); if (this.X(0) > g) x.fillRect(g, R, this.X(0) - g, H - R); x.fillStyle = "#171717"; x.fillRect(0, 0, W, R);
    x.save(); x.beginPath(); x.rect(g, 0, W - g, H); x.clip();
    for (let i = 0; i <= last; i += mi) { const X = this.X(i / f), M = i % st === 0; this.line(X, M ? 14 : 19, X, R, M ? "#737373" : "#404040"); if (M) this.text(this.secs ? fmt(i / f) + "s" : String(i), X + 4, 10, "#a3a3a3"); }
    this.to.over?.(x, this); this.hits.push({ id: "ruler", x: g, y: 0, w: W - g, h: R, cursor: "ew-resize", down: (a) => { this.ed.play.on = false; this.ed.seek(this.sn(this.T(a.x))); App.refresh(); }, drag: (a) => this.ed.seek(this.sn(this.T(a.x))) });
    const p = this.X(this.ed.t); this.line(p, 0, p, H, "#fafafa", 1.2); this.box(p - 15, 3, 30, 17, 4, "#fafafa"); x.textAlign = "center"; x.font = "bold 11px Arial"; this.text(String(Math.round(this.ed.t * f)), p, 12, "#0a0a0a"); x.textAlign = "left"; x.font = "12px Arial"; x.restore();
    this.line(g + .5, 0, g + .5, H, "#262626"); this.text(this.to.title || "", 10, 12, "#8a8a8a");
    if (this.full > H) { const k = H - R, hh = Math.max(24, k * k / (this.full - R)); this.box(W - 7, R + (k - hh) * (this.sy / Math.max(1, this.full - H)), 5, hh, 3, "#525252"); }
    if (this.mq) this.box(...this.mq, 2, "#3b82f622", "#3b82f6");
  }
  inMq(x, y) { const m = this.mq; return m && x > m[0] && x < m[0] + m[2] && y > m[1] && y < m[1] + m[3]; }
  /** Notifies and notify states, drawn the same in every editor that has them. */
  events(doc, ed, y0) {
    const pick = (k, i) => { ed.sel = { k, i }; ed.rtab = "p"; App.refresh(); }, x = this.x;
    return [{ id: "ntf", label: "Notifies", h: 28, color: "#eab308", add: () => ed.addNotify(ed.t), addTip: "Add notify at playhead", dbl: (a, t) => ed.addNotify(t), draw: (c, y) => doc.notifies.forEach((n, i) => { const X = this.X(n.t), on = ed.sel?.k === "n" && ed.sel.i === i, w = Math.min(130, c.measureText(n.name).width + 14), h = this.hit({ id: "n" + i, x: X - 5, y: y + 4, w: w + 8, h: 20, cursor: "ew-resize", tip: `${n.name} at ${fmt(n.t)} s`, click: () => pick("n", i), drag: (a) => { ed.sel = { k: "n", i }; ed.edit("Move notify", () => n.t = clamp(this.sn(this.T(a.x)), 0, ed.length), a.first); }, menu: ({ e }) => { pick("n", i); menu({ x: e.clientX, y: e.clientY }, [{ label: "Go to notify", icon: "position", on: () => ed.seek(n.t) }, { label: "Delete", icon: "trash", kb: "Del", on: () => ed.del() }]); } }); this.line(X, y, X, y + 28, on ? "#fff" : "#eab308", 1.5); c.beginPath(); c.moveTo(X, y + 5); c.lineTo(X + w, y + 5); c.lineTo(X + w + 6, y + 14); c.lineTo(X + w, y + 23); c.lineTo(X, y + 23); c.closePath(); c.fillStyle = on ? "#854d0e" : h ? "#5c3a10" : "#422a0c"; c.fill(); c.strokeStyle = on ? "#fde68a" : "#a16207"; c.lineWidth = 1; c.stroke(); this.text(n.name, X + 6, y + 14.5, "#fef3c7", w); }) },
    { id: "sta", label: "Notify states", h: 28, color: "#22c55e", add: () => ed.addState(ed.t), addTip: "Add state from playhead", dbl: (a, t) => ed.addState(t), draw: (c, y) => doc.states.forEach((n, i) => { const a0 = this.X(n.start), b0 = this.X(n.end), on = ed.sel?.k === "s" && ed.sel.i === i, live = ed.t >= n.start && ed.t < n.end; const h = this.hit({ id: "s" + i, x: a0, y: y + 4, w: b0 - a0, h: 20, cursor: "grab", tip: `${n.name}: ${fmt(n.start)} to ${fmt(n.end)} s`, click: () => pick("s", i), drag: (a) => { if (a.first) this.g0 = n.start; ed.sel = { k: "s", i }; const l = n.end - n.start; ed.edit("Move state", () => { n.start = clamp(this.sn(this.g0 + a.tx / this.pps), 0, ed.length - l); n.end = n.start + l; }, a.first); } });
      this.box(a0, y + 4, b0 - a0, 20, 4, on ? "#166534" : live || h ? "#14532d" : "#0f3a20", on ? "#bbf7d0" : "#22c55e88"); this.text(n.name, a0 + 9, y + 14.5, "#dcfce7", b0 - a0 - 16); for (const [k, X] of [["start", a0], ["end", b0]]) this.hit({ id: "s" + i + k, x: X - 4, y: y + 4, w: 8, h: 20, cursor: "ew-resize", drag: (a) => ed.edit("Resize state", () => n[k] = k === "start" ? clamp(this.sn(this.T(a.x)), 0, n.end - 1 / ed.fps) : clamp(this.sn(this.T(a.x)), n.start + 1 / ed.fps, ed.length), a.first) }); }) }];
  }
}
// What the Sequence and Montage editors do with events.
const EventEdits = {
  addNotify(t) { this.edit("Add notify", (d) => d.notifies.push({ id: "n" + Date.now(), name: "NewNotify", t, fields: [] })); this.sel = { k: "n", i: this.doc.notifies.length - 1 }; this.rtab = "p"; App.refresh(); },
  addState(t) { this.edit("Add notify state", (d) => d.states.push({ id: "s" + Date.now(), name: "NewState", start: Math.min(t, this.length - .1), end: Math.min(t + .25, this.length) })); this.sel = { k: "s", i: this.doc.states.length - 1 }; this.rtab = "p"; App.refresh(); },
  delEvent() { const { k, i } = this.sel || {}; if (k !== "n" && k !== "s") return false; this.edit("Delete " + (k === "n" ? "notify" : "state"), (d) => (k === "n" ? d.notifies : d.states).splice(i, 1)); this.sel = null; App.refresh(); return true; },
  eventProps() {
    const { k, i } = this.sel, n = (k === "n" ? this.doc.notifies : this.doc.states)[i]; if (!n) return []; const e = (l, f) => (v, fresh) => this.edit(l, () => f(v), fresh);
    return [head(n.name, k === "n" ? "Notify" : "Notify state", k === "n" ? "bookmark" : "component", btn("trash", "", () => this.delEvent(), { tip: "Delete (Del)", cls: "sm" })), sec("Event", [pr("Name", text(n.name, e("Rename event", (v) => n.name = v))), k === "n" ? pr("Time", num(() => n.t, e("Move notify", (v) => n.t = v), { min: 0, max: this.length, unit: "s" })) : [pr("Start", num(() => n.start, e("Resize state", (v) => n.start = Math.min(v, n.end - .02)), { min: 0, max: this.length, unit: "s" })), pr("End", num(() => n.end, e("Resize state", (v) => n.end = Math.max(v, n.start + .02)), { min: 0, max: this.length, unit: "s" }))]]),
      sec("Payload", [...(n.fields || []).map((f) => pr(f.name, f.type === "float" ? num(() => f.value, e("Edit payload", (v) => f.value = v), { step: .05 }) : text(String(f.value), e("Edit payload", (v) => f.value = v)))), btn("plus", "Add field", () => this.edit("Add payload field", () => (n.fields ||= []).push({ name: "value", type: "float", value: 1 })), { cls: "sm out" })]), h("p.note", { style: "padding:6px 12px" }, "Fires as a Blueprint event on every character that plays this asset.")];
  },
};
