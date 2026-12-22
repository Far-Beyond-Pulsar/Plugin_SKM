// The widget kit: what `ui` offers in the engine (buttons, fields, docks, menus), as small DOM helpers.
const $ = (s) => document.querySelector(s);
function h(tag, p, ...kids) {
  const [t, ...cls] = tag.split("."), e = document.createElement(t || "div"); if (cls.length) e.className = cls.join(" ");
  if (p && (p.nodeType || typeof p !== "object" || Array.isArray(p))) { kids.unshift(p); p = null; }
  for (const k in p || {}) { const v = p[k]; if (v == null || v === false) continue; if (k.startsWith("on")) e[k] = v; else if (k === "tip") { e.dataset.tip = v; e.setAttribute("aria-label", v); } else if (k === "style") e.style.cssText = v; else if (k === "cls") v && e.classList.add(...v.split(" ").filter(Boolean)); else e.setAttribute(k, v === true ? "" : v); }
  for (const c of kids.flat(9)) if (c != null && c !== false) e.append(c.nodeType ? c : String(c)); return e;
}
function ic(n, style) { const d = ICONS[n], s = document.createElementNS("http://www.w3.org/2000/svg", "svg"); s.setAttribute("class", "i"); if (!d) { console.warn("icon", n); return s; } s.setAttribute("viewBox", d[0]); s.setAttribute("stroke-width", d[1]); if (d[2]) s.setAttribute("fill", "none"); if (d[3]) { s.setAttribute("stroke", "currentColor"); s.setAttribute("stroke-linecap", "round"); s.setAttribute("stroke-linejoin", "round"); } if (style) s.style.cssText = style; s.innerHTML = d[4]; return s; }
const btn = (icon, label, on, o = {}) => h("button.b", { cls: `${label ? "" : "ic"} ${o.cls || ""} ${o.on ? "on" : ""}`, tip: o.tip, onclick: on, disabled: o.disabled }, icon && ic(icon), label);
const seg = (opts, val, on, cls) => h("div.seg", { cls }, opts.map(([v, l, i, tip]) => h("button.b", { cls: v === val ? "on" : "", tip, onclick: () => on(v) }, i && ic(i), l)));

// menus
let menuEl = null;
const closeMenu = () => { menuEl?.remove(); menuEl = null; };
addEventListener("pointerdown", (e) => { if (menuEl && !menuEl.contains(e.target)) closeMenu(); }, true);
function menu(at, items, o = {}) {
  closeMenu(); const r = at.getBoundingClientRect ? at.getBoundingClientRect() : { left: at.x, right: at.x, bottom: at.y, top: at.y, width: 0 };
  const list = h("div"), fill = (q = "") => list.replaceChildren(...items.filter((i) => !q || (i.label && i.label.toLowerCase().includes(q))).map((i) => i.group ? (q ? "" : h("div.gt", i.group)) : i.sep ? h("hr") : h("button", { onclick: () => { closeMenu(); i.on?.(); } }, i.check != null ? (i.check ? ic("check") : h("span", { style: "width:14px" })) : i.icon ? ic(i.icon) : i.dot ? h("span", { style: `width:9px;height:9px;border-radius:9px;background:${i.dot}` }) : null, i.label, i.kb && h("span.kb", i.kb))).filter(Boolean));
  fill(); menuEl = h("div.menu", { style: `min-width:${Math.max(170, r.width)}px` });
  if (o.search) { const inp = h("input", { placeholder: o.search, "aria-label": o.search, oninput: () => fill(inp.value.toLowerCase()), onkeydown: (e) => { if (e.key === "Enter") list.querySelector("button")?.click(); if (e.key === "Escape") closeMenu(); e.stopPropagation(); } }); menuEl.append(h("div.search", { style: "margin:2px 2px 6px" }, ic("search"), inp)); setTimeout(() => inp.focus(), 0); }
  menuEl.append(list); document.body.append(menuEl); const m = menuEl.getBoundingClientRect(); menuEl.style.left = clamp(r.left, 6, innerWidth - m.width - 6) + "px"; menuEl.style.top = (r.bottom + 4 + m.height > innerHeight ? Math.max(6, r.top - m.height - 4) : r.bottom + 4) + "px";
}

// tooltips
addEventListener("pointermove", (e) => { const t = e.target.closest?.("[data-tip]"), el = $("#tip"); if (!t || e.buttons) { if (!el.dataset.cv) el.style.display = "none"; return; } showTip(t.dataset.tip, e.clientX, e.clientY); delete el.dataset.cv; });
function showTip(t, x, y) { const el = $("#tip"); if (!t) { el.style.display = "none"; return; } el.textContent = t; el.style.display = "block"; el.style.left = clamp(x + 12, 4, innerWidth - el.offsetWidth - 6) + "px"; el.style.top = (y + 22 + el.offsetHeight > innerHeight ? y - el.offsetHeight - 10 : y + 18) + "px"; }

// property rows. A scrub changes the model live and rebuilds panels only when it ends.
let scrubbing = false;
const fmt = (v, d = 2) => { const s = (+v).toFixed(d), r = s.includes(".") ? s.replace(/\.?0+$/, "") : s; return r === "-0" ? "0" : r; };
function num(get, set, o = {}) {
  const step = o.step ?? .01, lim = (v) => clamp(v, o.min ?? -1e9, o.max ?? 1e9), show = () => { i.value = fmt(get(), o.d ?? 2); }, i = h("input", { inputmode: "decimal", "aria-label": o.label || "value" }); show(); let d = null, fresh = true;
  const put = (v) => { set(lim(v), fresh); fresh = false; show(); };
  i.onpointerdown = (e) => { if (document.activeElement === i) return; e.preventDefault(); d = { x: e.clientX, v: +get(), m: false }; i.setPointerCapture(e.pointerId); fresh = true; };
  i.onpointermove = (e) => { if (!d) return; const dx = e.clientX - d.x; if (!d.m && Math.abs(dx) < 3) return; d.m = scrubbing = true; put(Math.round((d.v + dx * step * (e.shiftKey ? 10 : e.altKey ? .1 : 1)) / (step * .1)) * step * .1); };
  i.onpointerup = () => { const m = d?.m; d = null; scrubbing = false; if (m) App.refresh(); else { i.focus(); i.select(); } };
  i.onkeydown = (e) => { e.stopPropagation(); if (e.key === "Enter") i.blur(); if (e.key === "Escape") { show(); i.dataset.no = 1; i.blur(); } };
  i.onblur = () => { const v = parseFloat(i.value); if (!i.dataset.no && isFinite(v) && Math.abs(v - get()) > 1e-6) { fresh = true; put(v); App.refresh(); } delete i.dataset.no; };
  const box = h("div.num", { tip: o.tip }, o.ax != null && h("span.ax", { style: `background:var(--${"xyz"[o.ax]})` }), i, o.unit && h("span.u", o.unit)); box.sync = () => { if (document.activeElement !== i) show(); }; return box;
}
function slider(get, set, min = 0, max = 1, o = {}) {
  const n = num(get, (v, f) => { set(v, f); sync(); }, { min, max, step: (max - min) / 200, ...o }); n.style.flex = "0 0 62px"; let fresh = true;
  const r = h("input", { type: "range", min, max, step: o.rstep ?? (max - min) / 200, "aria-label": o.label || "value" }), sync = () => { r.value = get(); r.style.setProperty("--p", (r.value - min) / (max - min) * 100 + "%"); }; sync();
  r.onpointerdown = () => { fresh = true; scrubbing = true; }; r.oninput = () => { set(+r.value, fresh); fresh = false; sync(); n.sync(); }; r.onchange = () => { scrubbing = false; App.refresh(); }; return [r, n];
}
const text = (v, on, o = {}) => h("input.f", { value: v, "aria-label": o.label || "text", placeholder: o.ph, onkeydown: (e) => { e.stopPropagation(); if (e.key === "Enter") e.target.blur(); }, onblur: (e) => { if (e.target.value !== v) on(e.target.value); } });
const drop = (val, opts, on, o = {}) => { const cur = opts.find((k) => k[0] === val); const b = h("button.dd", { tip: o.tip, onclick: () => menu(b, opts.map(([v, l, i, dot]) => ({ label: l, icon: i, dot, check: i || dot ? null : v === val, on: () => on(v) })), { search: opts.length > 7 ? "Search" : null }) }, cur?.[2] && ic(cur[2]), h("span", { style: "flex:1;text-align:left" }, cur ? cur[1] : o.none || "None"), ic("chevron-down")); return b; };
const sw = (v, on, label) => h("button.sw", { role: "switch", "aria-checked": String(!!v), "aria-label": label || "toggle", cls: v ? "on" : "", onclick: () => on(!v) });
const pr = (l, ...c) => h("div.pr", h("span.l", { title: l }, l), h("div.c", c));
const closed = new Set();
function sec(title, rows, trail) { const s = h("section.sec"), build = () => { const c = closed.has(title); s.replaceChildren(h("button", { onclick: () => { c ? closed.delete(title) : closed.add(title); build(); } }, ic(c ? "chevron-right" : "chevron-down"), title, h("span.sp"), trail), ...(c ? [] : [h("div.bd", rows)])); }; build(); return s; }
const head = (title, kind, icon, ...act) => h("div.ph", icon && ic(icon), h("div", { style: "flex:1" }, h("h2", title), h("div.k", kind)), act);

function panel(tabs, active, body, act, onTab) { return [h("div.ptabs", tabs.map(([k, l]) => h("button.t", { cls: k === active ? "on" : "", onclick: () => onTab?.(k) }, l)), h("span.sp"), h("div.act", act)), body]; }
/** Keep each scroller where it was when its panel is rebuilt. */
function fill(el, ...kids) { const at = [...el.querySelectorAll(".scroll")].map((s) => s.scrollTop); const grips = [...el.children].filter((c) => c.classList.contains("grip")); el.replaceChildren(...kids.flat(9).filter(Boolean), ...grips); [...el.querySelectorAll(".scroll")].forEach((s, i) => s.scrollTop = at[i] || 0); }

function boneTree(s, o) {
  const shut = o.shut ||= new Set(), out = [], q = (o.q || "").toLowerCase();
  const go = (i) => {
    const b = s.bones[i], ok = !q || b.name.toLowerCase().includes(q) || b.id.includes(q);
    if (ok) out.push(h("div.tr", { cls: o.sel === i ? "on" : "", style: `padding-left:${8 + (q ? 0 : s.depth[i] * 13)}px`, onclick: (e) => o.pick(i, e), oncontextmenu: (e) => { e.preventDefault(); o.menu?.(i, e); }, onpointerenter: () => o.hover?.(i), onpointerleave: () => o.hover?.(null) },
      s.kids[i].length && !q ? h("button", { "aria-label": "Expand", onclick: (e) => { e.stopPropagation(); shut.has(i) ? shut.delete(i) : shut.add(i); App.refresh(); } }, ic(shut.has(i) ? "chevron-right" : "chevron-down")) : h("span", { style: "width:14px" }), ic("select-point-3d"), h("span.n", b.name), o.badge?.(i)));
    if (q || !shut.has(i)) { o.extra?.(i)?.forEach((x) => out.push(x)); s.kids[i].forEach(go); }
  }; go(0); return out;
}
const searchBox = (ed, key, ph) => { const i = h("input", { id: "q-" + key, placeholder: ph, value: ed[key] || "", "aria-label": ph, onkeydown: (e) => e.stopPropagation(), oninput: () => { ed[key] = i.value; App.refresh(); const n = $("#q-" + key); n.focus(); n.setSelectionRange(9e3, 9e3); } }); return h("div.search", ic("search"), i); };

/** A small stick-figure picture of a clip at a time, for asset cards. */
function thumb(cv, clip, t, s = SK.humanoid) {
  const w = cv.clientWidth || 90, H = cv.clientHeight || 76; cv.width = w * 2; cv.height = H * 2; const x = cv.getContext("2d"); x.scale(2, 2); const W = fk(s, sampleClip(s, clip, t)), P = W.map((b) => [w / 2 + (b.t[0] * .75 + b.t[2] * .66) * H * .5, H * .95 - b.t[1] * H * .5]);
  x.lineCap = "round"; W.forEach((_, i) => { const p = s.parent[i]; if (p <= 0) return; const id = s.bones[i].id; x.strokeStyle = /_r$/.test(id) ? "#6b7280" : /_l$/.test(id) ? "#d4d4d4" : "#a3a3a3"; x.lineWidth = /thigh|shin|foot/.test(id) ? 4 : /neck|spine/.test(id) ? 6 : 3; x.beginPath(); x.moveTo(...P[p]); x.lineTo(...P[i]); x.stroke(); }); const hd = P[s.index.head]; x.fillStyle = "#d4d4d4"; x.beginPath(); x.arc(hd[0], hd[1] - 4, 5, 0, 7); x.fill();
}
/** The asset browser: clips of this skeleton, scrubbed by hovering, dragged into the editor. */
function assetPanel(ed) {
  const grid = h("div.assets", Object.values(CLIPS).filter((c) => !ed.aq || c.name.toLowerCase().includes(ed.aq.toLowerCase())).map((c) => { const cv = h("canvas"); setTimeout(() => thumb(cv, c, c.duration * .25), 0); return h("div.as", { tip: ed.dropClip ? `Drag ${c.name} into the editor` : `Double-click to open ${c.name}`, ondblclick: () => App.openClip(c), onpointermove: (e) => { if (!e.buttons) thumb(cv, c, (e.offsetX / cv.clientWidth) * c.duration * .999); }, onpointerleave: () => thumb(cv, c, c.duration * .25), onpointerdown: (e) => dragClip(e, c, ed) }, cv, h("div", h("span", c.name), h("span.mut", fmt(c.duration) + " s"))); }));
  return [h("div.tools", searchBox(ed, "aq", "Search sequences")), h("div.scroll", grid, h("p.note", { style: "padding:0 10px 10px" }, "Only assets for this skeleton are shown. Move over a card to scrub it."))];
}
function dragClip(e, c, ed) {
  if (!ed.dropClip) return; const g = $("#ghost"), s = [e.clientX, e.clientY]; let on = false; e.preventDefault();
  const mv = (e) => { if (!on && Math.hypot(e.clientX - s[0], e.clientY - s[1]) < 5) return; on = true; g.style.display = "block"; g.textContent = c.name; g.style.left = e.clientX + 12 + "px"; g.style.top = e.clientY + 8 + "px"; ed.dropHover?.(c, e.clientX, e.clientY); };
  const up = (e) => { removeEventListener("pointermove", mv); removeEventListener("pointerup", up); g.style.display = "none"; ed.dropHover?.(null); if (on) ed.dropClip(c, e.clientX, e.clientY); }; addEventListener("pointermove", mv); addEventListener("pointerup", up);
}

/** An immediate-mode 2D surface: what is drawn is what is hit. The engine version is one GPU surface with the same split. */
class Surface {
  constructor(host, draw, o = {}) {
    this.host = host; this.fn = draw; this.o = o; this.c = document.createElement("canvas"); host.append(this.c); this.x = this.c.getContext("2d"); this.hits = []; let d = null; const c = this.c, at = (e) => { const r = c.getBoundingClientRect(); return [e.clientX - r.left, e.clientY - r.top]; };
    const find = (x, y) => { for (let i = this.hits.length - 1; i >= 0; i--) { const k = this.hits[i]; if (k.test ? k.test(x, y) : x >= k.x && x <= k.x + k.w && y >= k.y && y <= k.y + k.h) return k; } return null; };
    c.onpointerdown = (e) => { const [x, y] = at(e); if (e.button === 2) return; c.setPointerCapture(e.pointerId); const k = e.button === 1 ? null : find(x, y); d = { k, sx: x, sy: y, lx: x, ly: y, m: false, b: e.button }; k?.down?.({ x, y, e }); };
    c.onpointermove = (e) => { const [x, y] = at(e); this.mouse = [x, y]; if (!d) { const k = find(x, y); this.hov = k?.id; c.style.cursor = k?.cursor || (k?.click ? "pointer" : o.cursor || "default"); $("#tip").dataset.cv = 1; showTip(k?.tip, e.clientX, e.clientY); return; } if (!d.m && Math.hypot(x - d.sx, y - d.sy) < 3) return; const first = !d.m; d.m = true; const a = { x, y, dx: x - d.lx, dy: y - d.ly, tx: x - d.sx, ty: y - d.sy, sx: d.sx, sy: d.sy, first, e }; d.lx = x; d.ly = y; (d.k?.drag || (d.k ? null : o.drag))?.(a, d.b); };
    c.onpointerup = (e) => { if (!d) return; const [x, y] = at(e), k = d.k, m = d.m, b = d.b, s = d; d = null; if (m) (k ? k.up : o.up)?.({ x, y, sx: s.sx, sy: s.sy, e }); else if (b === 0) k ? k.click?.({ x, y, e }) : o.click?.({ x, y, e }); App.refresh(); };
    c.ondblclick = (e) => { const [x, y] = at(e), k = find(x, y); k ? k.dbl?.({ x, y, e }) : o.dbl?.({ x, y, e }); }; c.oncontextmenu = (e) => { e.preventDefault(); const [x, y] = at(e), k = find(x, y); (k?.menu || (k ? null : o.menu))?.({ x, y, e }); }; c.onpointerleave = () => { this.hov = null; showTip(); }; c.onwheel = (e) => { e.preventDefault(); const [x, y] = at(e); o.wheel?.(e, x, y); };
  }
  draw() { const r = Math.min(devicePixelRatio || 1, 2), w = this.host.clientWidth, H = this.host.clientHeight; if (!w || !H) return; if (this.c.width !== Math.round(w * r) || this.c.height !== Math.round(H * r)) { this.c.width = Math.round(w * r); this.c.height = Math.round(H * r); } this.w = w; this.h = H; const x = this.x; x.setTransform(r, 0, 0, r, 0, 0); x.clearRect(0, 0, w, H); x.font = "12px Arial"; x.textBaseline = "middle"; x.textAlign = "left"; this.hits = []; this.fn(this, x); }
  hit(k) { this.hits.push(k); return this.hov != null && this.hov === k.id; }
  box(x, y, w, h, r, fill, stroke, lw = 1) { const c = this.x; c.beginPath(); c.roundRect(x, y, Math.max(0, w), Math.max(0, h), r); if (fill) { c.fillStyle = fill; c.fill(); } if (stroke) { c.strokeStyle = stroke; c.lineWidth = lw; c.stroke(); } }
  text(t, x, y, col = "#fafafa", max) { const c = this.x; c.fillStyle = col; if (max != null) { if (max < 12) return; if (c.measureText(t).width > max) { while (t.length > 1 && c.measureText(t + "…").width > max) t = t.slice(0, -1); t += "…"; } } c.fillText(t, x, y); }
  line(a, b, c, d, col, w = 1, dash) { const x = this.x; x.beginPath(); x.setLineDash(dash || []); x.moveTo(a, b); x.lineTo(c, d); x.strokeStyle = col; x.lineWidth = w; x.stroke(); x.setLineDash([]); }
  diamond(x, y, r, fill, stroke, lw = 1.2) { const c = this.x; c.beginPath(); c.moveTo(x, y - r); c.lineTo(x + r, y); c.lineTo(x, y + r); c.lineTo(x - r, y); c.closePath(); if (fill) { c.fillStyle = fill; c.fill(); } if (stroke) { c.strokeStyle = stroke; c.lineWidth = lw; c.stroke(); } }
}

/** Floating viewport toolbar every editor shares. */
function viewTools(ed, v, extra) {
  const bar = h("div.ft.tl"), build = () => bar.replaceChildren(h("span.dg", "⋮"), btn("user", "", () => { v.show.mesh = !v.show.mesh; build(); }, { tip: "Mesh", on: v.show.mesh, cls: "sm" }), btn("select-point-3d", "", () => { v.show.bones = !v.show.bones; build(); }, { tip: "Bones", on: v.show.bones, cls: "sm" }), btn("label", "", () => { v.show.names = !v.show.names; build(); }, { tip: "Bone names", on: v.show.names, cls: "sm" }), btn("dots-grid-3x3", "", () => { v.show.grid = !v.show.grid; build(); }, { tip: "Ground grid", on: v.show.grid, cls: "sm" }), h("span.sepv"), btn("maximize", "", () => v.frame(), { tip: "Frame character (F)", cls: "sm" }), ...(extra ? [h("span.sepv"), ...extra(build)] : [])); build(); return bar;
}
/** One transport for every editor: same buttons, same order, same keys. */
function transport(ed, extra = [], o = {}) {
  const p = ed.play; return h("div.trans", { cls: o.cls }, btn("skip-prev", "", () => ed.seek(0), { tip: "Start (Home)" }), !o.small && btn("nav-arrow-right", "", () => ed.step(-1), { tip: "Back one frame (Left)", cls: "flipx" }), btn(p.on ? "pause" : "play", "", () => ed.toggle(), { tip: "Play or pause (Space)", cls: "fill" }), !o.small && btn("nav-arrow-right", "", () => ed.step(1), { tip: "Forward one frame (Right)" }), btn("repeat", "", () => { p.loop = !p.loop; App.refresh(); }, { tip: "Loop", on: p.loop }), h("span.time", { id: "clock" }), (() => { const b = btn(null, fmt(p.rate) + "×", () => menu(b, [.1, .25, .5, 1, 1.5, 2].map((r) => ({ label: r + "×", check: p.rate === r, on: () => { p.rate = r; App.refresh(); } }))), { tip: "Preview speed", cls: "sm" }); return b; })(), extra);
}
/** Base of every editor: document with undo, playback clock, panels. */
class Editor {
  constructor() { this.play = { on: true, loop: true, rate: 1 }; this.t = 0; this.past = []; this.future = []; this.rtab = "p"; this.dirty = false; }
  /** One undoable step. With `live`, a gesture keeps merging into the step it began. */
  edit(label, fn, fresh = true) { if (fresh) { this.past.push([label, JSON.stringify(this.doc)]); if (this.past.length > 80) this.past.shift(); this.future = []; } fn(this.doc); this.dirty = true; this.changed?.(); if (!scrubbing && fresh !== null) App.soon(); }
  undo() { this.hop(this.past, this.future, "Undid"); } redo() { this.hop(this.future, this.past, "Redid"); }
  hop(a, b, w) { const s = a.pop(); if (!s) return; b.push([s[0], JSON.stringify(this.doc)]); this.setDoc(JSON.parse(s[1])); this.changed?.(); App.say(`${w}: ${s[0]}`); App.refresh(); }
  setDoc(d) { this.doc = d; }
  /** Pausing lands on a whole frame, so a key made next is exactly at the playhead. */
  toggle() { const p = this.play; p.on = !p.on; if (!p.on) this.t = Math.min(this.length, Math.round(this.t * this.fps) / this.fps); App.refresh(); }
  get length() { return 1; } get fps() { return 30; }
  seek(t) { this.t = clamp(t, 0, this.length); } step(n) { this.play.on = false; this.t = clamp((Math.round(this.t * this.fps) + n) / this.fps, 0, this.length); App.refresh(); }
  advance(dt) { if (!this.play.on) return; this.t += dt * this.play.rate; if (this.t >= this.length) { if (this.play.loop) this.t = wrap(this.t, this.length); else { this.t = this.length; this.play.on = false; App.refresh(); } } }
  clock() { const c = $("#clock"); if (c) c.textContent = `${String(Math.round(this.t * this.fps)).padStart(3, "0")} f   ${this.t.toFixed(2)} / ${this.length.toFixed(2)} s`; }
  problems() { return []; } menus() { return []; }
  right(el) { fill(el, panel([["p", "Properties"], ["a", "Assets"]], this.rtab, this.rtab === "a" ? h("div", { style: "display:contents" }, assetPanel(this)) : h("div.scroll", this.props()), [], (k) => { this.rtab = k; App.refresh(); })); }
  unmount() { this.v?.dispose(); this.v = null; }
}
