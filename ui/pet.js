(() => {
  const invoke = (cmd, args = {}) => {
    if (window.__TAURI__ && window.__TAURI__.core && typeof window.__TAURI__.core.invoke === "function") {
      return window.__TAURI__.core.invoke(cmd, args);
    }
    return Promise.resolve(null);
  };

  const canvas = document.getElementById("pet-canvas");
  const ctx = canvas.getContext("2d");
  const menu = document.getElementById("ctx-menu");
  const mStay = document.getElementById("m-stay");
  const mMute = document.getElementById("m-mute");

  // Supersampled HiDPI backing store (2x devicePixelRatio for razor-sharp brushed titanium edges)
  const LOGICAL_W = 184;
  const LOGICAL_H = 210;
  const SS = Math.min(3, Math.max(2, (window.devicePixelRatio || 1) * 2));
  canvas.width = Math.round(LOGICAL_W * SS);
  canvas.height = Math.round(LOGICAL_H * SS);

  // Procedural brushed stainless-steel micro-grain pattern (pure CPU, 0% GPU)
  const grainCanvas = document.createElement("canvas");
  grainCanvas.width = 96;
  grainCanvas.height = 96;
  const gctx = grainCanvas.getContext("2d");
  for (let y = 0; y < 96; y++) {
    const v = Math.sin(y * 1.7) * 0.5 + Math.cos(y * 3.1) * 0.5;
    const alpha = Math.abs(v) * 0.055;
    gctx.fillStyle = v > 0
      ? "rgba(255,255,255," + alpha.toFixed(3) + ")"
      : "rgba(10,16,24," + alpha.toFixed(3) + ")";
    gctx.fillRect(0, y, 96, 1);
  }
  const brushedPattern = ctx.createPattern(grainCanvas, "repeat");

  // 3D Vector helpers (1:1 port of Pet-wheel-final.cs Vec3)
  const vAdd = (a, b) => [a[0] + b[0], a[1] + b[1], a[2] + b[2]];
  const vSub = (a, b) => [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
  const vScale = (a, s) => [a[0] * s, a[1] * s, a[2] * s];
  const vDot = (a, b) => a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
  const vCross = (a, b) => [
    a[1] * b[2] - a[2] * b[1],
    a[2] * b[0] - a[0] * b[2],
    a[0] * b[1] - a[1] * b[0],
  ];
  const vNorm = (a) => {
    const l = Math.hypot(a[0], a[1], a[2]);
    return l > 1e-8 ? [a[0] / l, a[1] / l, a[2] / l] : [0, 0, 1];
  };
  const rotX = (p, r) => { const c = Math.cos(r), s = Math.sin(r); return [p[0], p[1] * c - p[2] * s, p[1] * s + p[2] * c]; };
  const rotY = (p, r) => { const c = Math.cos(r), s = Math.sin(r); return [p[0] * c + p[2] * s, p[1], -p[0] * s + p[2] * c]; };
  const rotZ = (p, r) => { const c = Math.cos(r), s = Math.sin(r); return [p[0] * c - p[1] * s, p[0] * s + p[1] * c, p[2]]; };

  const KeyLight = vNorm([-0.42, 0.58, 0.70]);
  const RimLight = vNorm([0.65, 0.25, 0.35]);
  const ViewDir = [0, 0, 1];
  const clampByte = (v) => Math.max(0, Math.min(255, Math.round(v)));

  const mapUV = (p0, p1, p2, p3, u, v) => {
    const tx = p0[0] + (p1[0] - p0[0]) * u;
    const ty = p0[1] + (p1[1] - p0[1]) * u;
    const bx = p3[0] + (p2[0] - p3[0]) * u;
    const by = p3[1] + (p2[1] - p3[1]) * u;
    return [tx + (bx - tx) * v, ty + (by - ty) * v];
  };

  function drawQuad(p0, p1, p2, p3, fillStyle, strokeStyle, lineWidth) {
    ctx.beginPath();
    ctx.moveTo(p0[0], p0[1]);
    ctx.lineTo(p1[0], p1[1]);
    ctx.lineTo(p2[0], p2[1]);
    ctx.lineTo(p3[0], p3[1]);
    ctx.closePath();
    if (fillStyle) { ctx.fillStyle = fillStyle; ctx.fill(); }
    if (strokeStyle) { ctx.strokeStyle = strokeStyle; ctx.lineWidth = lineWidth || 1; ctx.stroke(); }
  }

  // Exact Pet.cs State Machine: Idle (default!) -> Walk / Wave / occasional WheelRoll -> Idle
  const State = {
    IDLE: "Idle", WALK: "Walk", WAVE: "Wave", WHEEL: "WheelRoll",
    MOONWALK: "Moonwalk", LEVITATE: "Levitate", SCAN: "Scan",
    PUSHUPS: "Pushups", DOMINO: "Domino", HOP: "VictoryHop"
  };
  const CLICK_CYCLE = [State.WHEEL, State.MOONWALK, State.LEVITATE, State.SCAN, State.PUSHUPS, State.DOMINO, State.HOP, State.WAVE];
  let animState = State.IDLE;
  let facing = 1;
  let phase = 0;
  let walkCycle = 0;
  let wheelAngle = 0;
  let wheelBlend = 0;
  let landingSquash = 0;
  let stateTimer = 4.0;
  let targetX = null;
  let posX = 1200;
  let floorY = 840;
  let minX = 20;
  let maxX = 1680;
  let lastFrame = performance.now();
  let lastPosPush = 0;
  let clickCycle = 0;
  let hoverArmed = true;
  let pointerDown = null;
  let dragged = false;
  let caption = "";
  let listeningOn = true;
  let clickTimer = 0;
  let captionTimer = 0;
  // Seconds spent inside the current animation state (Windows uses the same
  // "anim_t" clock so tricks ease in and out instead of snapping).
  let animT = 0;
  let animDur = 3.0;
  let prevAnimState = animState;
  let held = false;
  const smooth = (x) => { x = Math.max(0, Math.min(1, x)); return x * x * (3 - 2 * x); };

  async function refreshBounds(syncPos = false) {
    try {
      const b = await invoke("get_pet_bounds");
      if (b) {
        minX = b.min_x;
        maxX = b.max_x;
        floorY = b.floor_y;
        if (syncPos || posX < minX || posX > maxX) {
          posX = Math.max(minX, Math.min(maxX, b.cur_x || (maxX - 80)));
        }
        // After the user carried him to another monitor, follow the real window
        // position so the next stroll does not snap him back.
        if (typeof b.cur_x === "number" && Math.abs(b.cur_x - posX) > 3 && animState !== State.WALK && animState !== State.WHEEL && animState !== State.MOONWALK) {
          posX = Math.max(minX, Math.min(maxX, b.cur_x));
        }
        mStay.textContent = "Stay on Monitor: " + (b.stay_on_monitor ? "On" : "Off");
        mMute.textContent = "Mute Voice: " + (b.muted ? "On" : "Off");
      }
    } catch (_) {}
  }

  function startTrick(st) {
    animState = st;
    targetX = null;
    if (st === State.WHEEL) {
      const delta = (Math.random() < 0.5 ? -1 : 1) * (220 + Math.random() * 240);
      targetX = Math.max(minX + 16, Math.min(maxX - 16, posX + delta));
      facing = targetX >= posX ? 1 : -1;
      stateTimer = 2.5;
      caption = "ONLINE";
      captionTimer = 2.5;
    } else if (st === State.MOONWALK) {
      const dir = posX > (minX + maxX) * 0.5 ? -1 : 1;
      facing = -dir;
      targetX = Math.max(minX + 12, Math.min(maxX - 12, posX + dir * 150));
      stateTimer = 3.0;
      caption = "ONLINE";
      captionTimer = stateTimer + 0.4;
    } else if (st === State.LEVITATE) {
      stateTimer = 3.4;
      caption = "ZERO-G";
      captionTimer = stateTimer + 0.4;
    } else if (st === State.SCAN) {
      stateTimer = 3.8;
      caption = "SYSTEMS NOMINAL";
      captionTimer = stateTimer + 0.4;
    } else if (st === State.PUSHUPS) {
      stateTimer = 3.4;
      caption = "HUMOR 75%";
      captionTimer = stateTimer + 0.4;
    } else if (st === State.DOMINO) {
      stateTimer = 3.0;
      caption = (window.__BARYCENTER_ASSISTANT_NAME || "Barycenter").toUpperCase();
      captionTimer = stateTimer + 0.4;
    } else if (st === State.HOP) {
      stateTimer = 1.9;
      caption = "LET'S GO";
      captionTimer = stateTimer + 0.4;
    } else if (st === State.WAVE) {
      stateTimer = 2.4;
      caption = "HELLO";
      captionTimer = stateTimer + 0.4;
    }
  }

  function pickNextBehavior() {
    const r = Math.random();
    if (r < 0.34) {
      startTrick(CLICK_CYCLE[Math.floor(Math.random() * CLICK_CYCLE.length)]);
    } else if (r < 0.72) {
      const span = Math.min(280, Math.max(90, (maxX - minX) * 0.25));
      const delta = (Math.random() < 0.5 ? -1 : 1) * (60 + Math.random() * span);
      targetX = Math.max(minX + 12, Math.min(maxX - 12, posX + delta));
      facing = targetX >= posX ? 1 : -1;
      animState = State.WALK;
      stateTimer = 4.0;
      caption = "";
    } else if (r < 0.88) {
      animState = State.IDLE;
      targetX = null;
      stateTimer = 3.2 + Math.random() * 4.5;
      caption = "";
    } else {
      startTrick(State.WAVE);
    }
  }

  // 3x5 pixel font, same glyphs as the Windows companion caption.
  const GLYPHS = {
    A: [2, 5, 7, 5, 5], B: [6, 5, 6, 5, 6], C: [3, 4, 4, 4, 3], D: [6, 5, 5, 5, 6],
    E: [7, 4, 6, 4, 7], F: [7, 4, 6, 4, 4], G: [3, 4, 5, 5, 3], H: [5, 5, 7, 5, 5],
    I: [7, 2, 2, 2, 7], J: [1, 1, 1, 5, 2], K: [5, 5, 6, 5, 5], L: [4, 4, 4, 4, 7],
    M: [5, 7, 7, 5, 5], N: [6, 5, 5, 5, 5], O: [7, 5, 5, 5, 7], P: [6, 5, 6, 4, 4],
    Q: [7, 5, 5, 7, 1], R: [6, 5, 6, 5, 5], S: [3, 4, 2, 1, 6], T: [7, 2, 2, 2, 2],
    U: [5, 5, 5, 5, 7], V: [5, 5, 5, 5, 2], W: [5, 5, 7, 7, 5], X: [5, 5, 2, 5, 5],
    Y: [5, 5, 2, 2, 2], Z: [7, 1, 2, 4, 7],
    0: [7, 5, 5, 5, 7], 1: [2, 6, 2, 2, 7], 2: [6, 1, 2, 4, 7], 3: [6, 1, 2, 1, 6],
    4: [5, 5, 7, 1, 1], 5: [7, 4, 6, 1, 6], 6: [3, 4, 7, 5, 7], 7: [7, 1, 2, 2, 2],
    8: [7, 5, 7, 5, 7], 9: [7, 5, 7, 1, 6],
    "%": [5, 1, 2, 4, 5], "'": [2, 2, 0, 0, 0], "!": [2, 2, 2, 0, 2], "?": [6, 1, 2, 0, 2],
    ".": [0, 0, 0, 0, 2], "-": [0, 0, 7, 0, 0], ":": [0, 2, 0, 2, 0],
    "<": [1, 2, 4, 2, 1], ">": [4, 2, 1, 2, 4],
  };

  // Floating holo readout in the headroom above the robot (Windows layout:
  // box at y=2, pixel size 2 for <= 13 chars, else 1, shrink-to-fit if long).
  function drawCaption(text, t) {
    if (!text) return;
    const chars = Array.from(String(text).toUpperCase());
    const n = chars.length;
    if (!n) return;
    let px = n > 13 ? 1.0 : 2.0;
    const maxBox = LOGICAL_W - 4;
    if (n * 4 * px - px + 10 > maxBox) px = Math.max(0.5, (maxBox - 10 + px) / (n * 4));
    const adv = 4.0 * px;
    const tw = n * adv - px;
    const th = 5.0 * px;
    const padX = 5.0, padY = 3.0;
    const bw = tw + padX * 2.0;
    const bh = th + padY * 2.0;
    const bx = Math.round((LOGICAL_W - bw) * 0.5);
    const by = 2.0;
    ctx.save();
    ctx.fillStyle = "rgba(6,14,22,0.843)";
    ctx.fillRect(bx, by, bw, bh);
    ctx.strokeStyle = "rgba(90,220,240,0.784)";
    ctx.lineWidth = 1.0;
    ctx.strokeRect(bx + 0.5, by + 0.5, bw - 1, bh - 1);
    ctx.strokeStyle = "rgba(90,220,240,0.667)";
    ctx.beginPath();
    ctx.moveTo(LOGICAL_W * 0.5, by + bh);
    ctx.lineTo(LOGICAL_W * 0.5, by + bh + 3.0);
    ctx.stroke();
    const flicker = 0.88 + 0.12 * Math.abs(Math.sin(t * 23.0));
    const x0 = Math.round(bx + padX);
    const y0 = Math.round(by + padY);
    chars.forEach((ch, i) => {
      const g = GLYPHS[ch] || [0, 0, 0, 0, 0];
      for (let row = 0; row < 5; row++) {
        for (let col = 0; col < 3; col++) {
          if (g[row] & (1 << (2 - col))) {
            const x = x0 + i * adv + col * px;
            const y = y0 + row * px;
            ctx.fillStyle = "rgba(60,200,230,0.275)";
            ctx.fillRect(x - 0.5, y - 0.5, px + 1.0, px + 1.0);
            ctx.fillStyle = "rgba(140,240,250," + flicker.toFixed(3) + ")";
            ctx.fillRect(x, y, px, px);
          }
        }
      }
    });
    ctx.restore();
  }

  // Port of the Windows native renderer (pet.rs render_barycenter_base).
  function paint3D(t) {
    const slabPitch = [0, 0, 0, 0];
    const slabLift = [0, 0, 0, 0];
    const slabRoll = [0, 0, 0, 0];
    const slabDx = [0, 0, 0, 0];
    const fdir = facing;
    let bodyYawDeg = fdir * 20.0 + Math.sin(t * 0.7) * 2.5;
    let bodyPitchDeg = -6.5 + Math.cos(t * 0.5) * 1.0;
    let bodyRollDeg = Math.sin(t * 0.6) * 0.7;
    let bodyLift = Math.sin(t * 1.8) * 0.5;
    let underglow = 0.0;
    let splitGap = 0.0;
    const at = animT;
    const prog = animDur > 0.01 ? Math.max(0, Math.min(1, animT / animDur)) : 1.0;

    if (held) {
      // Dangling: wiggle and kick the slab legs.
      const w = Math.sin(t * 11.0);
      const w2 = Math.sin(t * 8.0 + 1.3);
      bodyRollDeg = 7.0 * w;
      slabPitch[0] = 0.45 * w2;
      slabPitch[3] = -0.45 * w2;
      slabPitch[1] = -0.35 * w;
      slabPitch[2] = 0.35 * w;
      slabRoll[0] = -0.12;
      slabRoll[3] = 0.12;
      bodyLift = 2.0;
    } else if (animState === State.WALK) {
      const s = Math.sin(walkCycle);
      const c = Math.cos(walkCycle);
      const outerPitch = 0.34 * s + 0.06 * fdir;
      const innerPitch = -0.28 * s - 0.04 * fdir;
      const stepArc = Math.max(0, Math.sin(walkCycle * 2.0));
      slabPitch[0] = outerPitch;
      slabPitch[3] = outerPitch * 0.96;
      slabPitch[1] = innerPitch;
      slabPitch[2] = innerPitch;
      slabLift[1] = 4.2 * stepArc;
      slabLift[2] = 4.2 * stepArc;
      bodyLift = 2.6 * Math.abs(s);
      bodyPitchDeg += -4.5 * Math.abs(c);
      bodyYawDeg = fdir * 27.0;
      bodyRollDeg = fdir * (-3.2 + 1.8 * c);
    } else if (animState === State.WAVE) {
      const w = Math.sin(t * 10.5);
      bodyYawDeg = fdir * 10.0 + w * 4.0;
      bodyPitchDeg = -4.0;
      slabRoll[0] = 0.16 + 0.06 * w;
      slabRoll[3] = -0.14 - 0.04 * w;
      slabPitch[0] = -0.14 * Math.abs(w);
    } else if (animState === State.MOONWALK) {
      const ph = at * 7.0;
      const s = Math.sin(ph);
      const c = Math.cos(ph);
      slabPitch[0] = 0.30 * s;
      slabPitch[1] = -0.22 * s;
      slabPitch[2] = -0.22 * s;
      slabPitch[3] = 0.28 * s;
      slabLift[0] = 3.5 * Math.max(0, s);
      slabLift[3] = 3.5 * Math.max(0, -s);
      slabLift[1] = 2.0 * Math.max(0, c);
      slabLift[2] = 2.0 * Math.max(0, -c);
      bodyLift = 1.2 + 0.8 * Math.abs(Math.sin(ph * 2.0));
      bodyRollDeg = 4.5 * s;
      bodyYawDeg = fdir * 8.0;
      bodyPitchDeg = -3.0;
    } else if (animState === State.LEVITATE) {
      const up = smooth(prog / 0.22);
      const down = smooth((prog - 0.78) / 0.22);
      const h = up * (1.0 - down);
      const spin = smooth((prog - 0.24) / 0.52);
      const split = smooth((prog - 0.30) / 0.14) * (1.0 - smooth((prog - 0.62) / 0.14));
      bodyLift = 24.0 * h + Math.sin(at * 5.0) * 1.6 * h;
      bodyYawDeg = fdir * 20.0 + spin * 360.0 * fdir;
      bodyPitchDeg = -6.5 + 4.0 * h;
      bodyRollDeg = 0.0;
      splitGap = split;
      for (let i = 0; i < 4; i++) {
        slabDx[i] = (i - 1.5) * 7.0 * split;
        slabLift[i] = (i === 1 || i === 2 ? 5.0 : 2.0) * split;
      }
      underglow = h;
    } else if (animState === State.SCAN) {
      const inn = smooth(prog / 0.18);
      const out = smooth((prog - 0.84) / 0.16);
      const k = inn * (1.0 - out);
      const sweep = Math.sin(at * 2.6);
      bodyRollDeg = 11.0 * k * fdir;
      bodyPitchDeg = -6.5 - 5.0 * k;
      bodyYawDeg = fdir * 14.0 + sweep * 16.0 * k;
      slabRoll[0] = 0.34 * k;
      slabRoll[3] = -0.34 * k;
      slabLift[0] = 3.0 * k;
      slabLift[3] = 3.0 * k;
    } else if (animState === State.PUSHUPS) {
      const inn = smooth(prog / 0.12);
      const out = smooth((prog - 0.88) / 0.12);
      const k = inn * (1.0 - out);
      const bob = Math.sin(at * 6.5);
      bodyPitchDeg = -6.5 - 62.0 * k;
      bodyLift = -30.0 * k + 4.0 * bob * k;
      slabPitch[0] = 0.5 * k;
      slabPitch[3] = 0.5 * k;
      slabPitch[1] = -0.15 * bob * k;
      slabPitch[2] = -0.15 * bob * k;
    } else if (animState === State.DOMINO) {
      const inn = smooth(prog / 0.1);
      const out = smooth((prog - 0.9) / 0.1);
      const k = inn * (1.0 - out);
      for (let i = 0; i < 4; i++) {
        const w = Math.max(0, Math.sin(at * 5.0 - i * 0.75));
        slabLift[i] = 13.0 * w * k;
        slabRoll[i] = 0.10 * w * k * (i < 2 ? -1.0 : 1.0);
      }
      bodyYawDeg = fdir * 6.0;
    } else if (animState === State.HOP) {
      const hop = Math.abs(Math.sin(prog * Math.PI * 3.0));
      const idx = Math.floor(prog * 3.0);
      const amp = idx >= 2.0 ? 26.0 : 14.0;
      bodyLift = amp * hop;
      slabRoll[0] = -0.42 * hop;
      slabRoll[3] = 0.42 * hop;
      slabPitch[1] = 0.2 * hop;
      slabPitch[2] = -0.2 * hop;
      bodyYawDeg = fdir * 12.0;
    }

    const scaleY = 1.0 - 0.07 * landingSquash;
    const scaleX = 1.0 + 0.04 * landingSquash;
    bodyLift -= 4.0 * landingSquash;

    if (wheelBlend > 0.02) {
      bodyYawDeg = bodyYawDeg * (1.0 - wheelBlend) + fdir * 55.0 * wheelBlend;
      bodyPitchDeg = bodyPitchDeg * (1.0 - wheelBlend) + (-3.0) * wheelBlend;
      bodyRollDeg = bodyRollDeg * (1.0 - wheelBlend);
    }

    const bodyYaw = (bodyYawDeg * Math.PI) / 180;
    const bodyPitch = (bodyPitchDeg * Math.PI) / 180;
    const bodyRoll = (bodyRollDeg * Math.PI) / 180;

    const cx = LOGICAL_W * 0.5;
    const focal = 470.0;
    const camZ = 375.0;
    // The window is 184x210: the robot lives in the lower 184 px and the top
    // 26 px are headroom for the caption and hops, exactly like Windows.
    const yoff = LOGICAL_H - 184.0;
    const baseCy = 92.0;
    const feetY = 160.0 + yoff;

    const sw = 15.6, sh = 108.0, sd = 20.5, gap = 1.55;
    const slabX = [-1.5 * (sw + gap), -0.5 * (sw + gap), 0.5 * (sw + gap), 1.5 * (sw + gap)];

    const transformBody = (p) => {
      let q = rotZ(p, bodyRoll);
      q = rotX(q, bodyPitch);
      q = rotY(q, bodyYaw);
      return [q[0], q[1] + bodyLift, q[2]];
    };
    const project = (p) => {
      const dz = camZ - p[2];
      const sc = focal / Math.max(40, dz);
      return [cx + p[0] * sc, baseCy + yoff - p[1] * sc];
    };

    const faces = [];
    let minFootX = 999, maxFootX = -999;
    const wheelRad = (wheelAngle * Math.PI) / 180;
    const stagger = [0, 90, 45, 135];

    const quadIdx = [
      [0, 1, 2, 3],
      [5, 4, 7, 6],
      [4, 0, 3, 7],
      [1, 5, 6, 2],
      [4, 5, 1, 0],
      [3, 2, 6, 7],
    ];

    for (let sIdx = 0; sIdx < 4; sIdx++) {
      const hw = sw * 0.5, hh = sh * 0.5, hd = sd * 0.5;
      const verts = [
        [-hw,  hh,  hd], [ hw,  hh,  hd], [ hw, -hh,  hd], [-hw, -hh,  hd],
        [-hw,  hh, -hd], [ hw,  hh, -hd], [ hw, -hh, -hd], [-hw, -hh, -hd],
      ];
      const tv = new Array(8), pv = new Array(8);
      const xBase = slabX[sIdx];

      for (let k = 0; k < 8; k++) {
        let p = [verts[k][0] * scaleX, verts[k][1] * scaleY, verts[k][2]];
        let ps = rotZ(rotX(p, slabPitch[sIdx]), slabRoll[sIdx]);
        ps = [ps[0] + xBase + slabDx[sIdx], ps[1] + slabLift[sIdx], ps[2]];
        if (splitGap > 0.001) ps[2] += (sIdx % 2 === 0 ? 4.0 : -4.0) * splitGap;
        if (wheelBlend > 0.001) {
          const pitchW = wheelRad + (stagger[sIdx] * Math.PI) / 180;
          let pw = rotX(p, pitchW);
          pw = [pw[0] + xBase * 1.85, pw[1] + 7.0, pw[2]];
          p = [
            ps[0] + (pw[0] - ps[0]) * wheelBlend,
            ps[1] + (pw[1] - ps[1]) * wheelBlend,
            ps[2] + (pw[2] - ps[2]) * wheelBlend,
          ];
        } else {
          p = ps;
        }
        tv[k] = transformBody(p);
        pv[k] = project(tv[k]);
        if (pv[k][1] > feetY - 26) {
          if (pv[k][0] < minFootX) minFootX = pv[k][0];
          if (pv[k][0] > maxFootX) maxFootX = pv[k][0];
        }
      }

      for (let f = 0; f < 6; f++) {
        const [i0, i1, i2, i3] = quadIdx[f];
        const n = vNorm(vCross(vSub(tv[i3], tv[i0]), vSub(tv[i1], tv[i0])));
        const center = vScale(vAdd(vAdd(tv[i0], tv[i1]), vAdd(tv[i2], tv[i3])), 0.25);
        const toCam = vNorm(vSub([0, 0, camZ], center));
        if (vDot(n, toCam) <= 0.01) continue;

        let ao = 1.0;
        if (wheelBlend < 0.1) {
          if (f === 2 && sIdx > 0) ao = 0.56;
          if (f === 3 && sIdx < 3) ao = 0.56;
        }
        faces.push({ p0: pv[i0], p1: pv[i1], p2: pv[i2], p3: pv[i3], avgZ: center[2], n, sIdx, kind: f, ao });
      }
    }

    // Recessed dark gunmetal central rotary axle
    const axW = 28.0 + 9.0 * wheelBlend, axH = 5.2, axD = 5.2;
    const apv = [[-axW, axH, axD], [axW, axH, axD], [axW, -axH, axD], [-axW, -axH, axD]].map((v) => project(transformBody(v)));
    faces.push({ p0: apv[0], p1: apv[1], p2: apv[2], p3: apv[3], avgZ: -6.0, n: [0, 0, 1], sIdx: -1, kind: 6, ao: 1.0 });

    ctx.save();
    ctx.setTransform(SS, 0, 0, SS, 0, 0);
    ctx.clearRect(0, 0, LOGICAL_W, LOGICAL_H);
    if (listeningOn) {
      // Same two flat translucent cyan discs as the Windows companion.
      const pulse = 0.55 + 0.45 * Math.abs(Math.sin(t * 3.4));
      ctx.fillStyle = "rgba(40,210,230," + ((38.0 * pulse) / 255).toFixed(3) + ")";
      ctx.beginPath();
      ctx.arc(92, 108, 78, 0, Math.PI * 2);
      ctx.fill();
      ctx.fillStyle = "rgba(70,230,245," + ((28.0 * pulse) / 255).toFixed(3) + ")";
      ctx.beginPath();
      ctx.arc(92, 108, 62, 0, Math.PI * 2);
      ctx.fill();
    }

    // Contact shadow + optional cyan underside glow, matching the Windows renderer.
    const airTotal = Math.min(160.0, Math.max(0, bodyLift) * 1.25);
    const shrink = 1.0 / (1.0 + airTotal / 38.0);
    const sxCenter = minFootX < maxFootX ? (minFootX + maxFootX) * 0.5 : cx;
    const sxRadius = (minFootX < maxFootX ? Math.max(30, (maxFootX - minFootX) * 0.56 + 10) : 38) * shrink;
    if (underglow > 0.02) {
      const gr = sxRadius * 1.35 + 8.0;
      const ug = ctx.createRadialGradient(0, 0, 0, 0, 0, gr);
      ug.addColorStop(0, "rgba(70,225,245," + ((150.0 * underglow) / 255).toFixed(3) + ")");
      ug.addColorStop(1, "rgba(70,225,245,0)");
      ctx.save();
      ctx.translate(sxCenter, feetY + 1.0);
      ctx.scale(1, 0.20);
      ctx.fillStyle = ug;
      ctx.beginPath();
      ctx.arc(0, 0, gr, 0, Math.PI * 2);
      ctx.fill();
      ctx.restore();
    }
    const shadowA = Math.round(130.0 * (0.35 + 0.65 * shrink)) / 255;
    const shadowY = feetY + 1.5;
    const shGrad = ctx.createRadialGradient(0, 0, 0, 0, 0, Math.max(4, sxRadius));
    shGrad.addColorStop(0, "rgba(6,10,16," + shadowA.toFixed(3) + ")");
    shGrad.addColorStop(1, "rgba(6,10,16,0)");
    ctx.save();
    ctx.translate(sxCenter, shadowY);
    ctx.scale(1, 0.14);
    ctx.fillStyle = shGrad;
    ctx.beginPath();
    ctx.arc(0, 0, Math.max(4, sxRadius), 0, Math.PI * 2);
    ctx.fill();
    ctx.restore();

    faces.sort((a, b) => a.avgZ - b.avgZ);

    for (const fc of faces) {
      if (fc.kind === 6) {
        drawQuad(fc.p0, fc.p1, fc.p2, fc.p3, "#161D24", "#36424C", 0.7);
        continue;
      }

      const ndl1 = Math.max(0, vDot(fc.n, KeyLight));
      const ndl2 = Math.max(0, vDot(fc.n, RimLight));
      const halfVec = vNorm(vAdd(KeyLight, ViewDir));
      const spec = Math.pow(Math.max(0, vDot(fc.n, halfVec)), 26.0);

      const slabTone = (fc.sIdx === 0 || fc.sIdx === 3) ? 0.90 : 1.00;
      const lit = (0.30 + 0.58 * ndl1 + 0.22 * ndl2) * fc.ao * slabTone;
      const hi = Math.min(1.22, lit + 0.34 * spec + 0.10);
      const lo = Math.max(0.14, lit * 0.72);

      const topCol = "rgb(" + clampByte(hi * 204) + "," + clampByte(hi * 212) + "," + clampByte(hi * 220) + ")";
      const midCol = "rgb(" + clampByte(lit * 188) + "," + clampByte(lit * 197) + "," + clampByte(lit * 206) + ")";
      const botCol = "rgb(" + clampByte(lo * 176) + "," + clampByte(lo * 186) + "," + clampByte(lo * 196) + ")";

      const grad = ctx.createLinearGradient(fc.p0[0], fc.p0[1], fc.p2[0], fc.p2[1]);
      grad.addColorStop(0.0, topCol);
      grad.addColorStop(0.45, midCol);
      grad.addColorStop(0.62, topCol);
      grad.addColorStop(1.0, botCol);
      drawQuad(fc.p0, fc.p1, fc.p2, fc.p3, grad, null, 0);

      if (brushedPattern) {
        drawQuad(fc.p0, fc.p1, fc.p2, fc.p3, brushedPattern, null, 0);
      }

      const specEdgeA = (clampByte(115 + 125 * ndl1 + 70 * spec) / 255).toFixed(2);
      ctx.strokeStyle = "rgba(236,245,252," + specEdgeA + ")";
      ctx.lineWidth = 0.95;
      ctx.beginPath();
      ctx.moveTo(fc.p3[0], fc.p3[1]);
      ctx.lineTo(fc.p0[0], fc.p0[1]);
      ctx.lineTo(fc.p1[0], fc.p1[1]);
      ctx.stroke();

      ctx.strokeStyle = "rgba(18,24,30,0.82)";
      ctx.lineWidth = 1.05;
      ctx.beginPath();
      ctx.moveTo(fc.p1[0], fc.p1[1]);
      ctx.lineTo(fc.p2[0], fc.p2[1]);
      ctx.lineTo(fc.p3[0], fc.p3[1]);
      ctx.stroke();

      if (fc.kind === 0 || fc.kind === 2 || fc.kind === 3) {
        for (const v of [0.43, 0.64, 0.83]) {
          const a = mapUV(fc.p0, fc.p1, fc.p2, fc.p3, 0.03, v);
          const b = mapUV(fc.p0, fc.p1, fc.p2, fc.p3, 0.97, v);
          ctx.strokeStyle = "rgba(20,26,32,0.68)";
          ctx.lineWidth = 0.9;
          ctx.beginPath(); ctx.moveTo(a[0], a[1]); ctx.lineTo(b[0], b[1]); ctx.stroke();

          const ah = mapUV(fc.p0, fc.p1, fc.p2, fc.p3, 0.03, v + 0.009);
          const bh = mapUV(fc.p0, fc.p1, fc.p2, fc.p3, 0.97, v + 0.009);
          ctx.strokeStyle = "rgba(235,244,252,0.34)";
          ctx.lineWidth = 0.65;
          ctx.beginPath(); ctx.moveTo(ah[0], ah[1]); ctx.lineTo(bh[0], bh[1]); ctx.stroke();
        }
      }

      if (fc.kind === 0) {
        if (fc.sIdx === 0) {
          // Engraved name plate line (Windows draws this instead of text; the
          // old "BARYCENTER" text was wider than the slab and spilled off it).
          const la = mapUV(fc.p0, fc.p1, fc.p2, fc.p3, 0.16, 0.15);
          const lb = mapUV(fc.p0, fc.p1, fc.p2, fc.p3, 0.84, 0.15);
          ctx.strokeStyle = "rgba(24,30,38,0.84)";
          ctx.lineWidth = 1.6;
          ctx.beginPath(); ctx.moveTo(la[0], la[1]); ctx.lineTo(lb[0], lb[1]); ctx.stroke();
          for (let row = 0; row < 3; row++) {
            for (let col = 0; col < 3; col++) {
              if ((row + col) % 2 === 0 || row === 0) {
                const dp = mapUV(fc.p0, fc.p1, fc.p2, fc.p3, 0.28 + col * 0.22, 0.24 + row * 0.032);
                ctx.fillStyle = "rgba(22,28,36,0.72)";
                ctx.beginPath(); ctx.arc(dp[0], dp[1], 0.85, 0, Math.PI * 2); ctx.fill();
              }
            }
          }
          for (let k = 0; k < 3; k++) {
            const v = 0.885 + k * 0.028;
            const a = mapUV(fc.p0, fc.p1, fc.p2, fc.p3, 0.18, v);
            const b = mapUV(fc.p0, fc.p1, fc.p2, fc.p3, 0.82, v);
            ctx.strokeStyle = "rgba(20,26,32,0.70)";
            ctx.lineWidth = 0.9;
            ctx.beginPath(); ctx.moveTo(a[0], a[1]); ctx.lineTo(b[0], b[1]); ctx.stroke();
          }
        } else if (fc.sIdx === 1 || fc.sIdx === 2) {
          const s0 = mapUV(fc.p0, fc.p1, fc.p2, fc.p3, 0.13, 0.10);
          const s1 = mapUV(fc.p0, fc.p1, fc.p2, fc.p3, 0.87, 0.10);
          const s2 = mapUV(fc.p0, fc.p1, fc.p2, fc.p3, 0.87, 0.37);
          const s3 = mapUV(fc.p0, fc.p1, fc.p2, fc.p3, 0.13, 0.37);
          drawQuad(s0, s1, s2, s3, "#0A1018", "#3B4A5A", 0.75);

          if (fc.sIdx === 1) {
            const widths = [0.76, 0.54, 0.68, 0.42];
            widths.forEach((w, idx) => {
              const vv = 0.18 + idx * 0.15;
              const pulse = 0.72 + 0.25 * Math.sin(t * 2.2 + idx * 1.1);
              const a = mapUV(s0, s1, s2, s3, 0.14, vv);
              const b = mapUV(s0, s1, s2, s3, 0.14 + w * 0.72, vv);
              ctx.strokeStyle = "rgba(116,226,238," + pulse.toFixed(2) + ")";
              ctx.lineWidth = 1.15;
              ctx.beginPath(); ctx.moveTo(a[0], a[1]); ctx.lineTo(b[0], b[1]); ctx.stroke();
            });
            const led = mapUV(s0, s1, s2, s3, 0.32, 0.82);
            const ledGrad = ctx.createRadialGradient(led[0], led[1], 0.3, led[0], led[1], 4.5);
            ledGrad.addColorStop(0, "rgba(255,184,76,0.95)");
            ledGrad.addColorStop(1, "rgba(255,184,76,0)");
            ctx.fillStyle = ledGrad;
            ctx.beginPath(); ctx.arc(led[0], led[1], 4.5, 0, Math.PI * 2); ctx.fill();
            ctx.fillStyle = "#FFBE55";
            ctx.beginPath(); ctx.arc(led[0], led[1], 1.35, 0, Math.PI * 2); ctx.fill();
          } else {
            if (animState === State.WAVE) {
              for (let k = 0; k < 4; k++) {
                const barH = 0.22 + 0.56 * Math.abs(Math.sin(t * 6.0 + k * 0.95));
                const u0 = 0.12 + k * 0.21, u1 = u0 + 0.14;
                const e0 = mapUV(s0, s1, s2, s3, u0, 0.88 - barH);
                const e1 = mapUV(s0, s1, s2, s3, u1, 0.88 - barH);
                const e2 = mapUV(s0, s1, s2, s3, u1, 0.88);
                const e3 = mapUV(s0, s1, s2, s3, u0, 0.88);
                drawQuad(e0, e1, e2, e3, k % 2 === 0 ? "#52E8C8" : "#78DAFA", null, 0);
              }
            } else {
              const aTop = mapUV(s0, s1, s2, s3, 0.14, 0.20);
              const bTop = mapUV(s0, s1, s2, s3, 0.86, 0.20);
              ctx.strokeStyle = "#E6B468";
              ctx.lineWidth = 1.2;
              ctx.beginPath(); ctx.moveTo(aTop[0], aTop[1]); ctx.lineTo(bTop[0], bTop[1]); ctx.stroke();
              [0.40, 0.56, 0.72].forEach((vv, idx) => {
                const a = mapUV(s0, s1, s2, s3, 0.14, vv);
                const b = mapUV(s0, s1, s2, s3, 0.14 + (0.62 - idx * 0.12), vv);
                ctx.strokeStyle = "rgba(116,216,236,0.75)";
                ctx.lineWidth = 1.05;
                ctx.beginPath(); ctx.moveTo(a[0], a[1]); ctx.lineTo(b[0], b[1]); ctx.stroke();
              });
            }
          }
        } else if (fc.sIdx === 3) {
          for (let k = 0; k < 3; k++) {
            const v = 0.885 + k * 0.028;
            const a = mapUV(fc.p0, fc.p1, fc.p2, fc.p3, 0.18, v);
            const b = mapUV(fc.p0, fc.p1, fc.p2, fc.p3, 0.82, v);
            ctx.strokeStyle = "rgba(20,26,32,0.70)";
            ctx.lineWidth = 0.9;
            ctx.beginPath(); ctx.moveTo(a[0], a[1]); ctx.lineTo(b[0], b[1]); ctx.stroke();
          }
        }
      }
    }
    drawCaption(caption, t);
    ctx.restore();
  }

  function tick(now) {
    const dt = Math.min(0.05, (now - lastFrame) / 1000);
    lastFrame = now;
    phase += dt;
    if (animState !== prevAnimState) {
      prevAnimState = animState;
      animT = 0;
      animDur = Math.max(0.3, stateTimer);
    }
    animT += dt;
    landingSquash = Math.max(0, landingSquash - dt * 3.5);
    if (captionTimer > 0) {
      captionTimer -= dt;
      if (captionTimer <= 0) caption = "";
    }

    if (animState === State.WHEEL) {
      wheelBlend = Math.min(1.0, wheelBlend + dt * 4.5);
      const speed = 250.0 * (0.4 + 0.6 * wheelBlend);
      wheelAngle = (wheelAngle + facing * speed * dt * 1.45) % 360;
      const dx = (targetX ?? posX) - posX;
      if (Math.abs(dx) <= speed * dt + 2.0) {
        posX = targetX ?? posX;
        targetX = null;
        animState = State.IDLE;
        landingSquash = 0.6;
        stateTimer = 3.0 + Math.random() * 4.0;
      } else {
        posX += Math.sign(dx) * speed * dt;
      }
    } else if (animState === State.WALK || animState === State.MOONWALK) {
      wheelBlend = Math.max(0, wheelBlend - dt * 4.5);
      const speed = animState === State.MOONWALK ? 48.0 : 64.0;
      walkCycle += dt * 5.2;
      const dx = (targetX ?? posX) - posX;
      if (targetX === null || Math.abs(dx) <= speed * dt + 1.5) {
        if (targetX !== null) posX = targetX;
        targetX = null;
        animState = State.IDLE;
        stateTimer = 3.0 + Math.random() * 4.5;
        caption = "";
      } else {
        if (animState !== State.MOONWALK) facing = dx >= 0 ? 1 : -1;
        posX += Math.sign(dx) * speed * dt;
      }
    } else {
      wheelBlend = Math.max(0, wheelBlend - dt * 4.0);
      stateTimer -= dt;
      if (stateTimer <= 0) {
        if (captionTimer <= 0) caption = "";
        pickNextBehavior();
      }
    }

    if ((animState === State.WALK || animState === State.WHEEL || animState === State.MOONWALK) && now - lastPosPush > 32) {
      lastPosPush = now;
      invoke("set_pet_position", { x: Math.round(posX), y: Math.round(floorY) }).catch(() => {});
    }

    paint3D(phase);
    requestAnimationFrame(tick);
  }

  canvas.addEventListener("mouseenter", () => {
    if (hoverArmed && (animState === State.IDLE || animState === State.WALK)) {
      hoverArmed = false;
      startTrick(State.WAVE);
    }
  });
  canvas.addEventListener("mouseleave", () => { hoverArmed = true; });
  canvas.addEventListener("mousedown", (e) => {
    if (e.button === 0) {
      menu.classList.remove("open");
      pointerDown = { x: e.screenX, y: e.screenY };
      dragged = false;
    }
  });
  window.addEventListener("mousemove", (e) => {
    if (!pointerDown || dragged) return;
    if (Math.hypot(e.screenX - pointerDown.x, e.screenY - pointerDown.y) > 4) {
      dragged = true;
      held = true;
      invoke("start_pet_drag").catch(() => {});
    }
  });
  async function toggleHandsFreeFromPet() {
    try {
      const cur = await invoke("get_handsfree_status");
      const next = !(cur && cur.enabled);
      const st = await invoke("set_handsfree_enabled", { enabled: next });
      listeningOn = !!(st && st.enabled);
      caption = listeningOn ? "LISTENING ON" : "LISTENING OFF";
      captionTimer = 2.0;
    } catch (_) {}
  }

  function applyHandsFreeStatus(st) {
    if (!st) return;
    const was = listeningOn;
    listeningOn = !!st.enabled;
    if (was !== listeningOn && captionTimer <= 0) {
      caption = listeningOn ? "LISTENING ON" : "LISTENING OFF";
      captionTimer = 2.0;
    }
  }

  window.addEventListener("mouseup", () => {
    if (pointerDown && dragged) {
      held = false;
      // Let the native drag settle, then adopt the monitor he was dropped on.
      setTimeout(() => refreshBounds(false), 150);
      setTimeout(() => refreshBounds(false), 600);
    }
    if (pointerDown && !dragged) {
      if (clickTimer) clearTimeout(clickTimer);
      clickTimer = setTimeout(() => {
        clickTimer = 0;
        toggleHandsFreeFromPet();
      }, 280);
    }
    pointerDown = null;
    dragged = false;
  });
  canvas.addEventListener("dblclick", () => {
    if (clickTimer) { clearTimeout(clickTimer); clickTimer = 0; }
    menu.classList.remove("open");
    invoke("restore_from_pet");
  });
  canvas.addEventListener("contextmenu", (e) => {
    e.preventDefault();
    menu.classList.toggle("open");
  });

  document.getElementById("m-restore").addEventListener("click", () => {
    menu.classList.remove("open");
    invoke("restore_from_pet");
  });
  document.getElementById("m-wave").addEventListener("click", () => {
    menu.classList.remove("open");
    startTrick(State.WAVE);
  });
  document.getElementById("m-trick").addEventListener("click", () => {
    menu.classList.remove("open");
    startTrick(CLICK_CYCLE[clickCycle % CLICK_CYCLE.length]);
    clickCycle += 1;
  });
  document.getElementById("m-roll").addEventListener("click", () => {
    menu.classList.remove("open");
    const delta = (posX > (minX + maxX) * 0.5 ? -1 : 1) * 260;
    targetX = Math.max(minX + 16, Math.min(maxX - 16, posX + delta));
    facing = targetX >= posX ? 1 : -1;
    animState = State.WHEEL;
  });
  mStay.addEventListener("click", async () => {
    const stay = await invoke("toggle_pet_stay");
    mStay.textContent = "Stay on Monitor: " + (stay ? "On" : "Off");
    menu.classList.remove("open");
    refreshBounds(true);
  });
  mMute.addEventListener("click", async () => {
    const muted = await invoke("toggle_pet_mute");
    mMute.textContent = "Mute Voice: " + (muted ? "On" : "Off");
    menu.classList.remove("open");
  });
  document.getElementById("m-quit").addEventListener("click", () => invoke("quit_app"));

  const mLaser = document.getElementById("m-laser-test");
  if (mLaser) {
    mLaser.addEventListener("click", () => {
      menu.classList.remove("open");
      invoke("test_laser_show").catch(() => {});
    });
  }
  {
    const evc = window.__TAURI__ && window.__TAURI__.event;
    if (evc && typeof evc.listen === "function") {
      evc.listen("pet-celebrate", (e) => {
        const p = e.payload || {};
        const secs = Number(p.secs) > 0 ? Number(p.secs) : 3.5;
        if (!held) { startTrick(State.HOP); stateTimer = Math.max(1.0, secs); }
        caption = String(p.caption || "TASK COMPLETE");
        captionTimer = secs;
      });
    }
  }

  const hash = location.hash || "";
  if (hash.includes("pose=")) {
    const p = hash.split("pose=")[1];
    if (p === "walk") { animState = State.WALK; walkCycle = 1.15; }
    else if (p === "wheel") { animState = State.WHEEL; wheelBlend = 1.0; wheelAngle = 32; }
    else if (p === "wave") { animState = State.WAVE; phase = 2.4; }
    else { animState = State.IDLE; phase = 1.0; }
    paint3D(phase);
    return;
  }

  invoke("get_handsfree_status").then(applyHandsFreeStatus).catch(() => {});
  const ev = window.__TAURI__ && window.__TAURI__.event;
  if (ev && typeof ev.listen === "function") {
    ev.listen("handsfree-state", (e) => applyHandsFreeStatus(e.payload));
  }
  refreshBounds(true);
  setInterval(() => refreshBounds(false), 5000);
  requestAnimationFrame(tick);

  let currentScale = 1.0;
  const mSpeaker = document.getElementById("m-speaker");
  const mSizeCycle = document.getElementById("m-size-cycle");

  function syncAudioModeLabel(mode) {
    if (mSpeaker && mode) {
      mSpeaker.textContent = "Speaker Mode: " + (mode.speaker_mode ? "On" : "Off");
    }
  }
  function syncScaleLabel(s) {
    currentScale = Number(s) || 1.0;
    if (mSizeCycle) {
      mSizeCycle.textContent = "Size: " + Math.round(currentScale * 100) + "%";
    }
  }

  invoke("get_pet_scale").then((s) => { if (s != null) syncScaleLabel(s); }).catch(() => {});
  invoke("get_audio_mode").then((m) => syncAudioModeLabel(m)).catch(() => {});

  if (mSpeaker) {
    mSpeaker.addEventListener("click", async () => {
      menu.classList.remove("open");
      const cur = await invoke("get_audio_mode").catch(() => null);
      const next = cur ? !cur.speaker_mode : true;
      const saved = await invoke("set_audio_mode", { speakerMode: next }).catch(() => null);
      syncAudioModeLabel(saved);
      caption = next ? "SPEAKER MODE ON" : "SPEAKER MODE OFF";
      captionTimer = 1.8;
    });
  }
  if (mSizeCycle) {
    mSizeCycle.addEventListener("click", async () => {
      menu.classList.remove("open");
      const presets = [0.7, 1.0, 1.4, 1.8];
      const next = presets.find((v) => v > currentScale + 0.05) || presets[0];
      const applied = await invoke("set_pet_scale", { scale: next }).catch(() => next);
      syncScaleLabel(applied);
      caption = "SIZE " + Math.round((applied || next) * 100) + "%";
      captionTimer = 1.4;
    });
  }

  window.addEventListener("wheel", async (e) => {
    if (!e.ctrlKey) return;
    e.preventDefault();
    const step = e.deltaY < 0 ? 0.1 : -0.1;
    const next = Math.max(0.5, Math.min(2.0, Math.round((currentScale + step) * 100) / 100));
    const applied = await invoke("set_pet_scale", { scale: next }).catch(() => next);
    syncScaleLabel(applied);
    caption = "SIZE " + Math.round((applied || next) * 100) + "%";
    captionTimer = 1.4;
  }, { passive: false });

  if (window.__TAURI__ && window.__TAURI__.event && typeof window.__TAURI__.event.listen === "function") {
    window.__TAURI__.event.listen("pet-scale-changed", (ev) => syncScaleLabel(ev.payload)).catch(() => {});
    window.__TAURI__.event.listen("audio-mode-changed", (ev) => syncAudioModeLabel(ev.payload)).catch(() => {});
    window.__TAURI__.event.listen("harness-status", (ev) => {
      const p = ev && ev.payload;
      if (!p) return;
      if (p.status === "busy") {
        startTrick(State.SCAN);
        caption = (p.label || "WORKING").toUpperCase().slice(0, 28);
        captionTimer = 4.0;
      } else if (p.status === "needs-attention") {
        startTrick(State.HOP);
        caption = (p.label || "ATTENTION").toUpperCase().slice(0, 28);
        captionTimer = 6.0;
      } else {
        animState = State.IDLE;
        caption = (p.label || "READY").toUpperCase().slice(0, 28);
        captionTimer = 2.5;
      }
    }).catch(() => {});
    window.__TAURI__.event.listen("harness-notify", (ev) => {
      const p = ev && ev.payload;
      if (!p || !p.message) return;
      caption = String(p.message).slice(0, 32);
      captionTimer = Math.max(2, Math.min(12, Number(p.duration_sec) || 5));
      if (p.level === "error" || p.level === "warning") startTrick(State.HOP);
      else startTrick(State.WAVE);
    }).catch(() => {});
    const approvalBar = document.getElementById("pet-approval-bar");
    const approvalText = document.getElementById("pet-approval-text");
    const approveBtn = document.getElementById("pet-approve-btn");
    const denyBtn = document.getElementById("pet-deny-btn");
    let pendingApprovalId = null;
    async function finishPetApproval(approved) {
      if (!pendingApprovalId) return;
      const id = pendingApprovalId;
      pendingApprovalId = null;
      if (approvalBar) approvalBar.classList.remove("open");
      try {
        await invoke("approve_tool_call", { id, approved });
      } catch (_) {}
      caption = approved ? "APPROVED" : "DENIED";
      captionTimer = 2.0;
    }
    if (approveBtn) approveBtn.addEventListener("click", () => finishPetApproval(true));
    if (denyBtn) denyBtn.addEventListener("click", () => finishPetApproval(false));
    window.__TAURI__.event.listen("agent-approval-request", (ev) => {
      const req = ev && ev.payload;
      if (!req || !req.id || !approvalBar || !approvalText) return;
      pendingApprovalId = req.id;
      approvalText.textContent = req.summary || req.tool || "Permission requested";
      approvalBar.classList.add("open");
      startTrick(State.HOP);
      caption = "APPROVAL?";
      captionTimer = 8.0;
    }).catch(() => {});
  }
})();
