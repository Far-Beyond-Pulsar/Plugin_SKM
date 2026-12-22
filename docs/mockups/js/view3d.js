// The shared 3D viewport: a WebGL surface for the lit character, grid and shadow, with bones and gizmos over it.
class View3D {
  constructor(host, o = {}) {
    this.host = host; this.o = o; this.cam = { yaw: .55, pitch: .14, dist: 3.5, at: [0, .92, 0], ...o.cam }; this.show = { mesh: true, bones: true, names: false, grid: true, ...o.show };
    this.c = document.createElement("canvas"); this.ov = document.createElement("canvas"); host.append(this.c, this.ov);
    const gl = this.gl = this.c.getContext("webgl2", { antialias: true, stencil: true, alpha: false }); this.x = this.ov.getContext("2d"); this.hits = [];
    if (gl) this.init();
    this.bind();
  }
  prog(v, f) { const gl = this.gl, p = gl.createProgram(); for (const [t, s] of [[gl.VERTEX_SHADER, v], [gl.FRAGMENT_SHADER, f]]) { const h = gl.createShader(t); gl.shaderSource(h, "#version 300 es\nprecision highp float;" + s); gl.compileShader(h); if (!gl.getShaderParameter(h, gl.COMPILE_STATUS)) console.error(gl.getShaderInfoLog(h)); gl.attachShader(p, h); } gl.bindAttribLocation(p, 0, "p"); gl.bindAttribLocation(p, 1, "n"); gl.bindAttribLocation(p, 2, "k"); gl.linkProgram(p); return { p, u: (n) => gl.getUniformLocation(p, n) }; }
  init() {
    const gl = this.gl;
    this.pm = this.prog(`in vec3 p,n;in float k;uniform mat4 vp;uniform float flat_;out vec3 N,P;out float K;void main(){vec3 q=p;if(flat_>.5){q=vec3(p.x+p.y*.32,.002,p.z-p.y*.42);}N=n;P=p;K=k;gl_Position=vp*vec4(q,1.);}`,
      `in vec3 N,P;in float K;uniform vec3 eye,col,tint;uniform float a,flat_;out vec4 o;void main(){if(flat_>.5){o=vec4(0,0,0,a);return;}vec3 n=normalize(N),v=normalize(eye-P);float d=max(dot(n,normalize(vec3(-.32,1.,.5))),0.);float h=n.y*.5+.5;vec3 base=mix(col,tint,K);vec3 c=base*(mix(vec3(.13,.14,.17),vec3(.34,.36,.42),h)+vec3(1.,.96,.9)*d*.85);float r=pow(1.-max(dot(n,v),0.),3.);c+=vec3(.35,.45,.65)*r*.35;c+=pow(max(dot(reflect(-v,n),normalize(vec3(-.32,1.,.5))),0.),24.)*.12;o=vec4(pow(c,vec3(1./2.2)),a);}`);
    this.pg = this.prog(`in vec3 p;uniform mat4 vp;out vec2 w;void main(){w=p.xz;gl_Position=vp*vec4(p,1.);}`,
      `in vec2 w;uniform vec2 off;uniform float g;out vec4 o;float ln(vec2 c,float s,float t){vec2 q=c/s,f=fwidth(q);vec2 l=1.-smoothstep(f*t*.5,f*(t*.5+1.),abs(fract(q-.5)-.5));return max(l.x,l.y);}void main(){float d=length(w),fd=exp(-d*.17);vec3 b=vec3(.055);vec3 c=mix(b,vec3(.105,.108,.115),fd);if(g>.5){vec2 q=w+off;c+=ln(q,.25,1.)*.028*exp(-d*.6);c+=ln(q,1.,1.2)*.085*fd;}o=vec4(c,1.);}`);
    this.gb = gl.createBuffer(); gl.bindBuffer(gl.ARRAY_BUFFER, this.gb); const G = 60; gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-G, 0, -G, G, 0, -G, G, 0, G, -G, 0, -G, G, 0, G, -G, 0, G]), gl.STATIC_DRAW);
    this.vb = gl.createBuffer(); this.ib = gl.createBuffer(); gl.enable(gl.DEPTH_TEST);
  }
  bind() {
    const c = this.ov; let d = null;
    c.oncontextmenu = (e) => e.preventDefault();
    c.onpointerdown = (e) => {
      c.setPointerCapture(e.pointerId); const r = c.getBoundingClientRect(), x = e.clientX - r.left, y = e.clientY - r.top;
      const h = e.button === 0 && !e.altKey ? [...this.hits].reverse().find((h) => h.test(x, y)) : null;
      d = { x: e.clientX, y: e.clientY, sx: x, sy: y, b: e.button, sh: e.shiftKey, h, moved: false }; if (h?.down) h.down(e);
    };
    c.onpointermove = (e) => {
      const r = c.getBoundingClientRect(), x = e.clientX - r.left, y = e.clientY - r.top; this.mouse = [x, y];
      if (!d) { const h = [...this.hits].reverse().find((h) => h.test(x, y)); this.hov = h?.id; c.style.cursor = h ? h.cursor || "pointer" : "default"; return; }
      const dx = e.clientX - d.x, dy = e.clientY - d.y; if (!d.moved && Math.hypot(dx, dy) < 3) return; d.moved = true; d.x = e.clientX; d.y = e.clientY;
      if (d.h?.drag) return d.h.drag({ dx, dy, x, y, e });
      const m = this.cam;
      if (d.b === 1 || d.sh) { const { r: R, u: U } = this.axes(), k = m.dist * .0016; m.at = V.add(m.at, V.add(V.mul(R, -dx * k), V.mul(U, dy * k))); }
      else { m.yaw -= dx * .007; m.pitch = clamp(m.pitch + dy * .006, -.2, 1.5); }
    };
    c.onpointerup = (e) => { if (d) { if (!d.moved) { if (d.h?.click) d.h.click(e); else if (d.b === 0) this.o.empty?.(e); } else d.h?.up?.(e); } d = null; };
    c.onpointerleave = () => { this.hov = null; };
    c.onwheel = (e) => { e.preventDefault(); this.cam.dist = clamp(this.cam.dist * Math.exp(e.deltaY * .001), .6, 14); };
  }
  axes() { const { yaw, pitch } = this.cam, f = [-Math.sin(yaw) * Math.cos(pitch), -Math.sin(pitch), -Math.cos(yaw) * Math.cos(pitch)], r = V.norm(V.cross(f, [0, 1, 0])); return { f, r, u: V.cross(r, f) }; }
  matrices(w, h) {
    const { f, r, u } = this.axes(), e = this.eye = V.sub(this.cam.at, V.mul(f, this.cam.dist)), t = 1 / Math.tan(.36), n = .05, fr = 80, as = w / h, P = [t / as, 0, 0, 0, 0, t, 0, 0, 0, 0, (fr + n) / (n - fr), -1, 0, 0, 2 * fr * n / (n - fr), 0];
    const M = [r[0], u[0], -f[0], 0, r[1], u[1], -f[1], 0, r[2], u[2], -f[2], 0, -V.dot(r, e), -V.dot(u, e), V.dot(f, e), 1], o = new Float32Array(16);
    for (let c = 0; c < 4; c++) for (let k = 0; k < 4; k++) { let s = 0; for (let j = 0; j < 4; j++) s += P[j * 4 + k] * M[c * 4 + j]; o[c * 4 + k] = s; } return o;
  }
  px(p) { const m = this.vp, w = m[3] * p[0] + m[7] * p[1] + m[11] * p[2] + m[15]; return [((m[0] * p[0] + m[4] * p[1] + m[8] * p[2] + m[12]) / w * .5 + .5) * this.w, (.5 - (m[1] * p[0] + m[5] * p[1] + m[9] * p[2] + m[13]) / w * .5) * this.h, w]; }
  /** How far a drag of (dx, dy) pixels moves a point at `p` in the view plane. */
  dragPlane(p, dx, dy) { const { r, u } = this.axes(), k = this.px(p)[2] * .75 / this.h; return V.add(p, V.add(V.mul(r, dx * k), V.mul(u, -dy * k))); }
  skin(ch) {
    const m = ch.mesh, s = ch.skel, w = ch.world, n = m.pos.length / 3, out = new Float32Array(n * 7), off = ch.at || [0, 0, 0], J = m.joints.map((b) => s.index[b]);
    for (let i = 0; i < n; i++) {
      const p = [m.pos[i * 3], m.pos[i * 3 + 1], m.pos[i * 3 + 2]], q = [m.nrm[i * 3], m.nrm[i * 3 + 1], m.nrm[i * 3 + 2]]; let P = [0, 0, 0], N = [0, 0, 0], k = 0;
      for (let j = 0; j < 4; j++) { const wt = m.wgt[i * 4 + j]; if (!wt) continue; const b = J[m.jnt[i * 4 + j]]; P = V.add(P, V.mul(V.add(w[b].t, Q.rot(w[b].q, V.sub(p, s.bindWorld[b].t))), wt)); N = V.add(N, V.mul(Q.rot(w[b].q, q), wt)); k += (ch.tintW ? ch.tintW[b] : 0) * wt; }
      out.set([P[0] + off[0], P[1] + off[1], P[2] + off[2], N[0], N[1], N[2], k], i * 7);
    } return out;
  }
  draw(chars, o = {}) {
    const dpr = Math.min(devicePixelRatio || 1, 2), w = this.host.clientWidth, h = this.host.clientHeight; if (!w || !h) return; this.w = w; this.h = h;
    for (const c of [this.c, this.ov]) if (c.width !== Math.round(w * dpr) || c.height !== Math.round(h * dpr)) { c.width = Math.round(w * dpr); c.height = Math.round(h * dpr); }
    this.vp = this.matrices(w, h); const gl = this.gl;
    if (gl) {
      gl.viewport(0, 0, this.c.width, this.c.height); gl.clearColor(.055, .055, .055, 1); gl.depthMask(true); gl.clear(gl.COLOR_BUFFER_BIT | gl.DEPTH_BUFFER_BIT | gl.STENCIL_BUFFER_BIT);
      gl.useProgram(this.pg.p); gl.uniformMatrix4fv(this.pg.u("vp"), false, this.vp); gl.uniform2f(this.pg.u("off"), 0, o.scroll || 0); gl.uniform1f(this.pg.u("g"), this.show.grid ? 1 : 0); gl.bindBuffer(gl.ARRAY_BUFFER, this.gb); gl.enableVertexAttribArray(0); gl.disableVertexAttribArray(1); gl.disableVertexAttribArray(2); gl.vertexAttribPointer(0, 3, gl.FLOAT, false, 0, 0); gl.disable(gl.BLEND); gl.drawArrays(gl.TRIANGLES, 0, 6);
      const u = this.pm.u; gl.useProgram(this.pm.p); gl.uniformMatrix4fv(u("vp"), false, this.vp); gl.uniform3fv(u("eye"), this.eye); gl.enable(gl.BLEND); gl.blendFunc(gl.SRC_ALPHA, gl.ONE_MINUS_SRC_ALPHA); gl.enableVertexAttribArray(1); gl.enableVertexAttribArray(2);
      if (this.show.mesh) for (const ch of [...chars].sort((a, b) => (b.alpha ?? 1) - (a.alpha ?? 1))) {
        const v = this.skin(ch); gl.bindBuffer(gl.ARRAY_BUFFER, this.vb); gl.bufferData(gl.ARRAY_BUFFER, v, gl.DYNAMIC_DRAW); gl.bindBuffer(gl.ELEMENT_ARRAY_BUFFER, this.ib); gl.bufferData(gl.ELEMENT_ARRAY_BUFFER, new Uint32Array(ch.mesh.idx), gl.DYNAMIC_DRAW);
        [[0, 3, 0], [1, 3, 12], [2, 1, 24]].forEach(([l, n, f]) => gl.vertexAttribPointer(l, n, gl.FLOAT, false, 28, f));
        const al = ch.alpha ?? 1; gl.uniform3fv(u("col"), ch.color || [.5, .52, .56]); gl.uniform3fv(u("tint"), ch.tint || [.1, .3, .95]);
        if (al >= 1) { gl.uniform1f(u("flat_"), 1); gl.uniform1f(u("a"), .42); gl.enable(gl.STENCIL_TEST); gl.stencilFunc(gl.EQUAL, 0, 255); gl.stencilOp(gl.KEEP, gl.KEEP, gl.INCR); gl.depthMask(false); gl.drawElements(gl.TRIANGLES, ch.mesh.idx.length, gl.UNSIGNED_INT, 0); gl.depthMask(true); gl.disable(gl.STENCIL_TEST); }
        gl.uniform1f(u("flat_"), 0);
        if (al < 1) { gl.colorMask(false, false, false, false); gl.uniform1f(u("a"), 1); gl.drawElements(gl.TRIANGLES, ch.mesh.idx.length, gl.UNSIGNED_INT, 0); gl.colorMask(true, true, true, true); gl.depthFunc(gl.LEQUAL); }
        gl.uniform1f(u("a"), al); gl.drawElements(gl.TRIANGLES, ch.mesh.idx.length, gl.UNSIGNED_INT, 0); gl.depthFunc(gl.LESS);
      }
    }
    const x = this.x; x.setTransform(dpr, 0, 0, dpr, 0, 0); x.clearRect(0, 0, w, h); x.font = "12px Arial"; x.lineJoin = "round"; this.hits = [];
    for (const ch of chars) if (ch.bones !== false && this.show.bones) this.bones(ch);
    o.over?.(x); this.gizmo();
  }
  bones(ch) {
    const x = this.x, s = ch.skel, off = ch.at || [0, 0, 0], P = ch.world.map((b) => this.px(V.add(b.t, off))), sel = ch.sel, hov = this.hov;
    for (let i = 0; i < P.length; i++) for (const k of s.kids[i]) {
      if (i === 0) continue; const a = P[i], b = P[k], dx = b[0] - a[0], dy = b[1] - a[1], l = Math.hypot(dx, dy); if (l < 2) continue; const t = Math.min(6, l * .13), nx = -dy / l * t, ny = dx / l * t, m = .16, on = i === sel;
      x.beginPath(); x.moveTo(a[0], a[1]); x.lineTo(a[0] + dx * m + nx, a[1] + dy * m + ny); x.lineTo(b[0], b[1]); x.lineTo(a[0] + dx * m - nx, a[1] + dy * m - ny); x.closePath(); x.fillStyle = on ? "#3b82f6aa" : (ch.boneColor || "#ffffff") + "1c"; x.fill(); x.strokeStyle = on ? "#93c5fd" : (ch.boneColor || "#ffffff") + "88"; x.lineWidth = on ? 1.6 : 1; x.stroke();
    }
    P.forEach((p, i) => {
      const on = i === sel, id = (ch.id || "") + i, r = on ? 5 : hov === id ? 5 : 3; x.beginPath(); x.arc(p[0], p[1], r, 0, 7); x.fillStyle = on ? "#3b82f6" : hov === id ? "#fff" : "#0a0a0a"; x.fill(); x.strokeStyle = on ? "#fff" : (ch.boneColor || "#ffffff") + "cc"; x.lineWidth = 1.3; x.stroke();
      if (on || hov === id || this.show.names) this.label(s.bones[i].name, p[0] + 10, p[1] - 8, on);
      if (ch.pick) this.hits.push({ id, test: (a, b) => Math.hypot(a - p[0], b - p[1]) < 9, click: (e) => ch.pick(i, e) });
    });
  }
  label(t, x0, y, on) { const x = this.x, w = x.measureText(t).width; x.fillStyle = on ? "#1d4ed8e8" : "#0a0a0ad0"; x.beginPath(); x.roundRect(x0, y - 12, w + 10, 18, 4); x.fill(); x.fillStyle = "#fafafa"; x.fillText(t, x0 + 5, y + 1); }
  /** Rotation rings at a bone; `turn(axis, degrees)` while dragging. */
  rings(at, axes, turn, done) {
    const x = this.x, r = this.cam.dist * .075, C = this.px(at), col = ["#e2464c", "#33c26a", "#5794ea"];
    axes.forEach((n, ax) => {
      const a = V.norm(V.cross(n, Math.abs(n[1]) < .9 ? [0, 1, 0] : [1, 0, 0])), b = V.cross(n, a), pts = []; for (let i = 0; i <= 48; i++) { const g = i / 48 * Math.PI * 2; pts.push(this.px(V.add(at, V.add(V.mul(a, Math.cos(g) * r), V.mul(b, Math.sin(g) * r))))); }
      const id = "ring" + ax, hot = this.hov === id || this.ringOn === ax; x.beginPath(); pts.forEach((p, i) => i ? x.lineTo(p[0], p[1]) : x.moveTo(p[0], p[1])); x.strokeStyle = hot ? "#fff" : col[ax]; x.lineWidth = hot ? 3 : 2; x.stroke();
      const face = V.dot(n, V.sub(this.eye, at)) > 0 ? 1 : -1;
      this.hits.push({ id, cursor: "grab", test: (mx, my) => pts.some((p) => Math.hypot(p[0] - mx, p[1] - my) < 7), down: () => this.ringOn = ax, click: () => this.ringOn = null, up: () => { this.ringOn = null; done?.(); }, drag: ({ dx, dy, x: mx, y: my }) => { let g = Math.atan2(my - C[1], mx - C[0]) - Math.atan2(my - dy - C[1], mx - dx - C[0]); if (g > Math.PI) g -= 2 * Math.PI; if (g < -Math.PI) g += 2 * Math.PI; turn(ax, -g * 180 / Math.PI * face); } });
    });
  }
  gizmo() { const x = this.x, { r, u } = this.axes(), cx = this.w - 44, cy = this.h - (this.o.gizmoUp || 44); [["X", [1, 0, 0], "#e2464c", 1.5708, 0], ["Y", [0, 1, 0], "#33c26a", null, 1.45], ["Z", [0, 0, 1], "#5794ea", 0, 0]].forEach(([n, v, c, yaw, pitch]) => { const a = cx + V.dot(v, r) * 24, b = cy - V.dot(v, u) * 24; x.strokeStyle = c; x.lineWidth = 2; x.beginPath(); x.moveTo(cx, cy); x.lineTo(a, b); x.stroke(); x.fillStyle = c; x.beginPath(); x.arc(a, b, 8, 0, 7); x.fill(); x.fillStyle = "#0a0a0a"; x.font = "bold 10px Arial"; x.textAlign = "center"; x.fillText(n, a, b + 3.5); x.textAlign = "left"; x.font = "12px Arial"; this.hits.push({ id: "giz" + n, test: (p, q) => Math.hypot(p - a, q - b) < 9, click: () => { if (yaw != null) this.cam.yaw = yaw; this.cam.pitch = pitch; } }); }); }
  frame() { Object.assign(this.cam, { yaw: .55, pitch: .14, dist: 3.5, at: [0, .92, 0], ...this.o.cam }); }
  dispose() { this.gl?.getExtension("WEBGL_lose_context")?.loseContext(); }
}
