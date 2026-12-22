// Math, skeletons, clip sampling, blending and IK. Mirrors what the runtime does closely enough to preview with.
const V = {
  add: (a, b) => [a[0] + b[0], a[1] + b[1], a[2] + b[2]], sub: (a, b) => [a[0] - b[0], a[1] - b[1], a[2] - b[2]],
  mul: (a, s) => [a[0] * s, a[1] * s, a[2] * s], dot: (a, b) => a[0] * b[0] + a[1] * b[1] + a[2] * b[2],
  cross: (a, b) => [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]],
  len: (a) => Math.hypot(a[0], a[1], a[2]), norm: (a) => { const l = V.len(a) || 1; return [a[0] / l, a[1] / l, a[2] / l]; },
  lerp: (a, b, t) => [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t],
};
const clamp = (v, a, b) => Math.min(b, Math.max(a, v)), lerp = (a, b, t) => a + (b - a) * t, RAD = Math.PI / 180;
const Q = {
  id: () => [0, 0, 0, 1],
  mul: (a, b) => [a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1], a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0], a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3], a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2]],
  inv: (a) => [-a[0], -a[1], -a[2], a[3]],
  rot: (q, v) => { const u = [q[0], q[1], q[2]], c = V.cross(u, v), d = V.add(c, V.mul(v, q[3])); return V.add(v, V.mul(V.cross(u, d), 2)); },
  norm: (q) => { const l = Math.hypot(...q) || 1; return q.map((v) => v / l); },
  // The engine's order: X first, then Y, then Z (Rz * Ry * Rx).
  euler: (r) => { const a = (i) => { const h = r[i] * RAD / 2, q = [0, 0, 0, Math.cos(h)]; q[i] = Math.sin(h); return q; }; return Q.mul(a(2), Q.mul(a(1), a(0))); },
  slerp: (a, b, t) => { let d = a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3], s = 1; if (d < 0) { d = -d; s = -1; } if (d > .9995) return Q.norm(a.map((v, i) => v + (b[i] * s - v) * t)); const o = Math.acos(d), k = Math.sin(o); return a.map((v, i) => (Math.sin((1 - t) * o) * v + Math.sin(t * o) * s * b[i]) / k); },
  between: (a, b) => { a = V.norm(a); b = V.norm(b); const d = V.dot(a, b); if (d < -.9999) { const o = V.norm(V.cross(Math.abs(a[0]) < .9 ? [1, 0, 0] : [0, 1, 0], a)); return [...o, 0]; } return Q.norm([...V.cross(a, b), 1 + d]); },
};

function makeSkeleton(src) {
  const s = { ...src, index: {}, parent: [], kids: [], depth: [] };
  s.bones.forEach((b, i) => { s.index[b.id] = i; s.kids[i] = []; });
  s.bones.forEach((b, i) => { const p = b.parent == null ? -1 : s.index[b.parent]; s.parent[i] = p; s.depth[i] = p < 0 ? 0 : s.depth[p] + 1; if (p >= 0) s.kids[p].push(i); });
  s.bindWorld = fk(s, bindPose(s));
  return s;
}
const bindPose = (s) => s.bones.map((b) => ({ t: [...b.t], q: Q.id() }));
function fk(s, pose) {
  const w = [];
  for (let i = 0; i < pose.length; i++) { const p = s.parent[i]; w[i] = p < 0 ? { t: pose[i].t, q: pose[i].q } : { t: V.add(w[p].t, Q.rot(w[p].q, pose[i].t)), q: Q.mul(w[p].q, pose[i].q) }; }
  return w;
}
const SK = { humanoid: makeSkeleton(DATA.skeletons.humanoid), stylized: makeSkeleton(DATA.skeletons.stylized) };
const CLIPS = DATA.clips, clipById = (id) => Object.values(CLIPS).find((c) => c.id === id);
const wrap = (t, d) => ((t % d) + d) % d;

function trackSample(tr, t) {
  const k = tr.keys; let i = 0; while (i < k.length - 1 && k[i + 1].t <= t) i++;
  const a = k[i], b = k[Math.min(i + 1, k.length - 1)], u = b.t > a.t ? clamp((t - a.t) / (b.t - a.t), 0, 1) : 0;
  return { a, b, u };
}
const cv = (k, c) => c < 3 ? k.T[c] : k.R[c - 3], setCv = (k, c, v) => { if (c < 3) k.T[c] = v; else k.R[c - 3] = v; };
/** Slope (per second) of channel c at key i: the authored one, or automatic. */
function slope(tr, i, c) { const k = tr.keys, a = k[i]; if (a.m?.[c] != null) return a.m[c]; const p = k[Math.max(0, i - 1)], n = k[Math.min(k.length - 1, i + 1)]; return n.t > p.t ? (cv(n, c) - cv(p, c)) / (n.t - p.t) : 0; }
/** Channel c (0-2 position, 3-5 rotation) of a track at time t. */
function chan(tr, c, t) { const { a, b, u } = trackSample(tr, t), A = cv(a, c), B = cv(b, c); if (a.ip === "step") return A; if (a.ip !== "cubic") return lerp(A, B, u); const i = tr.keys.indexOf(a), d = b.t - a.t, u2 = u * u, u3 = u2 * u; return (2 * u3 - 3 * u2 + 1) * A + (u3 - 2 * u2 + u) * d * slope(tr, i, c) + (3 * u2 - 2 * u3) * B + (u3 - u2) * d * slope(tr, Math.min(i + 1, tr.keys.length - 1), c); }
function sampleClip(s, c, t, inPlace = true) {
  const p = bindPose(s);
  for (const tr of c.tracks) { const i = s.index[tr.bone]; if (i == null || !tr.keys.length) continue; const { a, b, u } = trackSample(tr, t); p[i].t = a.ip === "step" ? a.T : V.lerp(a.T, b.T, u); p[i].q = a.ip === "step" ? Q.euler(a.R) : a.ip === "cubic" ? Q.euler([3, 4, 5].map((c) => chan(tr, c, t))) : Q.slerp(Q.euler(a.R), Q.euler(b.R), u); }
  if (inPlace && c.root) { p[0].t = [0, p[0].t[1], 0]; }
  return p;
}
function rootAt(c, t) { const tr = c.tracks.find((k) => k.bone === "root"); if (!tr || !c.root) return 0; const last = tr.keys[tr.keys.length - 1], n = Math.floor(t / c.duration), { a, b, u } = trackSample(tr, wrap(t, c.duration)); return n * last.T[2] + lerp(a.T[2], b.T[2], u); }
function blendPoses(list) {
  const L = list.filter((l) => l.w > 1e-4); if (!L.length) return list[0].pose;
  const sum = L.reduce((a, l) => a + l.w, 0);
  return L[0].pose.map((b0, i) => { const t = [0, 0, 0], q = [0, 0, 0, 0]; for (const { pose, w } of L) { const k = w / sum, b = pose[i], s = b.q[0] * b0.q[0] + b.q[1] * b0.q[1] + b.q[2] * b0.q[2] + b.q[3] * b0.q[3] < 0 ? -k : k; for (let j = 0; j < 3; j++) t[j] += b.t[j] * k; for (let j = 0; j < 4; j++) q[j] += b.q[j] * s; } return { t, q: Q.norm(q) }; });
}
function layerPose(base, over, mask, w) { return base.map((b, i) => { const k = mask[i] * w; return k <= 0 ? b : { t: V.lerp(b.t, over[i].t, k), q: Q.slerp(b.q, over[i].q, k) }; }); }
function maskWeights(s, spec) {
  const w = s.bones.map(() => spec.default_weight || 0);
  for (const br of spec.branches) { const r = s.index[br.bone]; if (r == null) continue; const go = (i, d) => { w[i] = br.weight; if (br.depth == null || d < br.depth) s.kids[i].forEach((k) => go(k, d + 1)); }; go(r, 0); }
  return w;
}
function chainBones(s, a, b) { const out = []; let i = s.index[b]; while (i >= 0) { out.unshift(i); if (s.bones[i].id === a) return out; i = s.parent[i]; } return []; }
// Point the bones of a chain at new joint positions, keeping lengths.
function aimChain(s, pose, bones, pts) {
  for (let k = 0; k < bones.length - 1; k++) {
    const w = fk(s, pose), i = bones[k], cur = V.sub(w[bones[k + 1]].t, w[i].t), want = V.sub(pts[k + 1], w[i].t);
    if (V.len(want) < 1e-5) continue;
    const nq = Q.mul(Q.between(cur, want), w[i].q), p = s.parent[i]; pose[i].q = Q.norm(p < 0 ? nq : Q.mul(Q.inv(w[p].q), nq));
  }
}
function solveTwoBone(s, pose, bones, goal, pole, alpha = 1) {
  const w = fk(s, pose), n = bones.length, A = w[bones[0]].t, B = w[bones[1]].t, C = w[bones[n - 1]].t; goal = V.lerp(C, goal, alpha);
  const a = V.len(V.sub(B, A)), b = V.len(V.sub(C, B)), dv = V.sub(goal, A), d = clamp(V.len(dv), Math.abs(a - b) + 1e-3, a + b - 1e-3), dir = V.norm(dv);
  let up = pole || V.sub(B, V.lerp(A, C, .5)); up = V.sub(up, V.mul(dir, V.dot(up, dir))); if (V.len(up) < 1e-3) { up = [0, 0, -1]; up = V.sub(up, V.mul(dir, V.dot(up, dir))); } up = V.norm(up);
  const x = (a * a - b * b + d * d) / (2 * d), h = Math.sqrt(Math.max(0, a * a - x * x));
  aimChain(s, pose, [bones[0], bones[1], bones[n - 1]], [A, V.add(A, V.add(V.mul(dir, x), V.mul(up, h))), V.add(A, V.mul(dir, d))]);
  return V.len(dv) > a + b;
}
function solveFabrik(s, pose, bones, goal, alpha = 1, it = 10) {
  const w = fk(s, pose), P = bones.map((i) => w[i].t), L = P.slice(1).map((p, i) => V.len(V.sub(p, P[i]))), n = P.length - 1, root = P[0]; goal = V.lerp(P[n], goal, alpha);
  for (let k = 0; k < it; k++) { P[n] = goal; for (let i = n - 1; i >= 0; i--) P[i] = V.add(P[i + 1], V.mul(V.norm(V.sub(P[i], P[i + 1])), L[i])); P[0] = root; for (let i = 1; i <= n; i++) P[i] = V.add(P[i - 1], V.mul(V.norm(V.sub(P[i], P[i - 1])), L[i - 1])); }
  aimChain(s, pose, bones, P);
}
const clone = (o) => JSON.parse(JSON.stringify(o));
