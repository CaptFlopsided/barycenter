// Task-complete laser show for Linux and macOS. Mirrors the Windows CPU
// renderer in laser_show.rs: six cyan/red beams fan out from the companion's
// head, bounce off the screen edges, leave fading trails and throw sparks,
// for about 3.5 seconds. Drawn with the 2D canvas only.
(function () {
  const q = new URLSearchParams(location.search);
  const num = (k, d) => { const v = parseFloat(q.get(k)); return Number.isFinite(v) ? v : d; };
  const SHOW_SECS = num("secs", 3.5);
  const TRAIL_LEN = 26;
  const canvas = document.getElementById("lasers");
  const ctx = canvas.getContext("2d");
  const dpr = window.devicePixelRatio || 1;
  const W = window.innerWidth, H = window.innerHeight;
  canvas.width = Math.round(W * dpr);
  canvas.height = Math.round(H * dpr);
  ctx.scale(dpr, dpr);

  // Origin arrives in physical screen pixels; convert to CSS pixels in this window.
  const vx = num("vx", 0), vy = num("vy", 0);
  const origin = [(num("ox", vx + W * dpr * 0.5) - vx) / dpr, (num("oy", vy + H * dpr - 60) - vy) / dpr];
  const bounds = { left: 0, top: 0, right: W, bottom: H };

  function advance(b, dt) {
    const hits = [];
    let remaining = dt;
    for (let i = 0; i < 4; i++) {
      if (remaining <= 1e-9) break;
      const nx = b.x + b.vx * remaining, ny = b.y + b.vy * remaining;
      let tHit = 1, hx = false, hy = false;
      if (nx < bounds.left && b.vx < 0) { tHit = Math.min(1, Math.max(0, (bounds.left - b.x) / (b.vx * remaining))); hx = true; }
      else if (nx > bounds.right && b.vx > 0) { tHit = Math.min(1, Math.max(0, (bounds.right - b.x) / (b.vx * remaining))); hx = true; }
      if (ny < bounds.top && b.vy < 0) {
        const t = Math.min(1, Math.max(0, (bounds.top - b.y) / (b.vy * remaining)));
        if (t <= tHit) { tHit = t; hy = true; hx = false; }
      } else if (ny > bounds.bottom && b.vy > 0) {
        const t = Math.min(1, Math.max(0, (bounds.bottom - b.y) / (b.vy * remaining)));
        if (t <= tHit) { tHit = t; hy = true; hx = false; }
      }
      if (!hx && !hy) { b.x = nx; b.y = ny; break; }
      b.x += b.vx * remaining * tHit;
      b.y += b.vy * remaining * tHit;
      if (hx) b.vx = -b.vx;
      if (hy) b.vy = -b.vy;
      b.x = Math.min(bounds.right, Math.max(bounds.left, b.x));
      b.y = Math.min(bounds.bottom, Math.max(bounds.top, b.y));
      hits.push([b.x, b.y]);
      remaining *= 1 - tHit;
    }
    b.x = Math.min(bounds.right, Math.max(bounds.left, b.x));
    b.y = Math.min(bounds.bottom, Math.max(bounds.top, b.y));
    return hits;
  }

  const speed = Math.min(2600, Math.max(700, Math.max(W, H) * 0.75));
  const angles = [-160, -125, -95, -70, -40, -15];
  const beams = angles.map((a, i) => {
    const r = (a * Math.PI) / 180, sp = speed * (0.85 + 0.06 * i);
    return { x: origin[0], y: origin[1], vx: Math.cos(r) * sp, vy: Math.sin(r) * sp, red: i % 2 === 1 };
  });
  const trails = beams.map((b) => [[b.x, b.y]]);
  let sparks = [];
  let t = 0;

  function step(dt) {
    t += dt;
    beams.forEach((b, i) => {
      for (const [hx, hy] of advance(b, dt)) sparks.push({ x: hx, y: hy, born: t, red: b.red });
      trails[i].push([b.x, b.y]);
      if (trails[i].length > TRAIL_LEN) trails[i].splice(0, trails[i].length - TRAIL_LEN);
    });
    sparks = sparks.filter((s) => t - s.born < 0.45);
    if (sparks.length > 64) sparks.splice(0, sparks.length - 64);
  }

  function envelope(x) {
    return Math.min(1, Math.max(0, x / 0.15)) * Math.min(1, Math.max(0, (SHOW_SECS - x) / 0.5));
  }
  const rgba = (r, g, b, a) => "rgba(" + r + "," + g + "," + b + "," + Math.min(1, Math.max(0, a / 255)) + ")";
  function stroke(a, b, color, width) {
    ctx.strokeStyle = color; ctx.lineWidth = width; ctx.lineCap = "round";
    ctx.beginPath(); ctx.moveTo(a[0], a[1]); ctx.lineTo(b[0], b[1]); ctx.stroke();
  }
  function circle(x, y, r, color) {
    ctx.fillStyle = color; ctx.beginPath(); ctx.arc(x, y, Math.max(0.1, r), 0, Math.PI * 2); ctx.fill();
  }

  function render() {
    ctx.clearRect(0, 0, W, H);
    const env = envelope(t);
    if (env <= 0) return;
    const cyan = [40, 235, 255], red = [255, 60, 70];
    trails.forEach((tr, i) => {
      const [r, g, b] = beams[i].red ? red : cyan;
      const n = tr.length;
      for (let k = 1; k < n; k++) {
        const f = k / n;
        const a = 200 * (0.25 + 0.75 * f * f) * env;
        stroke(tr[k - 1], tr[k], rgba(r, g, b, a * 0.35), 9);
        stroke(tr[k - 1], tr[k], rgba(r, g, b, a), 3.5);
        if (f > 0.6) stroke(tr[k - 1], tr[k], rgba(235, 255, 255, a * 0.8), 1.4);
      }
      const last = tr[tr.length - 1];
      if (last) {
        circle(last[0], last[1], 9, rgba(r, g, b, 90 * env));
        circle(last[0], last[1], 4, rgba(255, 255, 255, 240 * env));
      }
    });
    for (const s of sparks) {
      const age = Math.min(1, Math.max(0, (t - s.born) / 0.45));
      const [r, g, b] = s.red ? red : cyan;
      for (let k = 0; k < 7; k++) {
        const ang = (k * Math.PI * 2) / 7 + s.born * 3;
        const d0 = 4 + age * 10, d1 = d0 + 12 * (1 - age);
        stroke([s.x + Math.cos(ang) * d0, s.y + Math.sin(ang) * d0], [s.x + Math.cos(ang) * d1, s.y + Math.sin(ang) * d1], rgba(r, g, b, 230 * (1 - age) * env), 2.5);
      }
    }
    const pulse = 0.6 + 0.4 * Math.abs(Math.sin(t * 18));
    circle(origin[0], origin[1], 16 * pulse, rgba(80, 240, 255, 70 * env));
  }

  let last = performance.now();
  const start = last;
  function frame(now) {
    const dt = Math.min(0.1, Math.max(0.001, (now - last) / 1000));
    last = now;
    step(dt);
    render();
    if ((now - start) / 1000 < SHOW_SECS + 0.3) requestAnimationFrame(frame);
    else ctx.clearRect(0, 0, W, H);
  }
  requestAnimationFrame(frame);
})();
