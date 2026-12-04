// Living ASCII render mode: her portrait (the same matted face PNG) rebuilt as
// a 3D cloud of glyphs, projected onto a 2D canvas each frame with a soft
// bloom pass. Does nothing unless VESPER_RENDER_MODE === 'ascii'.
//
// Look: ink-on-black. Dark areas stay empty, light is drawn in a lavender ->
// white palette, and only saturated pixels (gold eyes, earrings, the watch)
// keep their own color. Depth comes from a distance transform of her
// silhouette, so head, hair and body each read as rounded volumes.
//
// Always: decode-in on launch, slow light drifting across her, hair sway,
// blinks, mouse parallax, a scramble sweep on every state change.
// idle      gentle sway and breathing
// listening leans in, lime sonar rings pulse out from her chest with mic level
// thinking  a halo of code glyphs orbits her head, glyph rain runs down her
// speaking  her mouth shapes the voice envelope, violet rings ripple from it
// error     red, RGB-split glitch rows, stutter
// paused    dimmed, motion settles
if (typeof VESPER_RENDER_MODE !== 'undefined' && VESPER_RENDER_MODE === 'ascii'
    && !document.body.classList.contains('mini')) {
  const { startEnvelope, mouthWeightAt } = await import('./lipsync.js');

  const ROWS = 118;              // vertical resolution in characters
  const CROP = 0.66;             // show the top of the art: head to chest (bust)
  const CHAR_ASPECT = 0.6;       // monospace glyph width / height
  const ALPHA_FLOOR = 40;        // below this a pixel is background
  const INK_FLOOR = 0.16;        // darker cells than this stay empty
  const RAMP = ' .:-=+*xX#%@';
  const CODE = '01{}[]<>/\\*+=#$%&?';
  const FOCAL = 1300;            // px; lower = stronger perspective
  const FPS = REDUCED ? 15 : 30;
  // feature anchors, fractions of the image
  const EYES = [{ x: 0.41, y: 0.292 }, { x: 0.595, y: 0.292 }];
  const MOUTH = { x: 0.5, y: 0.338 };
  const CHEST = { x: 0.5, y: 0.52 };
  const HEAD = { x: 0.5, y: 0.22 };
  // ink palette, dark -> light
  const PAL = [[0, [34, 26, 64]], [0.4, [98, 82, 170]], [0.72, [196, 188, 240]], [1, [255, 252, 255]]];

  //             tint rgb         mix   sway  zoom  pitch
  const MODES = {
    idle:      [[205, 195, 255], 0.00, 0.10, 1.00,  0.00],
    listening: [[200, 236,  86], 0.30, 0.04, 1.05, -0.05],
    thinking:  [[255, 120,  70], 0.25, 0.14, 0.98,  0.03],
    speaking:  [[190, 110, 255], 0.30, 0.07, 1.02, -0.02],
    error:     [[255,  60,  70], 0.55, 0.03, 1.00,  0.00],
  };
  const cur = { r: 205, g: 195, b: 255, mix: 0, sway: 0.1, zoom: 1, pitch: 0,
                halo: 0, rain: 0, sonar: 0, voice: 0, glitch: 0 };

  const canvas = document.createElement('canvas');
  canvas.id = 'vesper-canvas';  // reuses the orb's z-index and dock-to-corner CSS
  document.body.appendChild(canvas);
  const ctx = canvas.getContext('2d');
  const glow = document.createElement('canvas');
  const gctx = glow.getContext('2d');

  let fig = null;
  let cellH = 7, cellW = 7 * CHAR_ASPECT;
  let img = null, depthImg = null, introT = -1;

  // cheap deterministic noise in [0,1)
  function hash(a, b) {
    let h = (a * 374761393 + b * 668265263) | 0;
    h = Math.imul(h ^ (h >>> 13), 1274126177);
    return ((h ^ (h >>> 16)) >>> 0) / 4294967296;
  }
  function palette(l) {
    for (let k = 1; k < PAL.length; k++) {
      if (l <= PAL[k][0]) {
        const [l0, c0] = PAL[k - 1], [l1, c1] = PAL[k], f = (l - l0) / (l1 - l0);
        return [c0[0] + (c1[0] - c0[0]) * f, c0[1] + (c1[1] - c0[1]) * f, c0[2] + (c1[2] - c0[2]) * f];
      }
    }
    return PAL[PAL.length - 1][1];
  }

  function layout() {
    const dpr = Math.min(devicePixelRatio || 1, 2);
    canvas.width = innerWidth * dpr;
    canvas.height = innerHeight * dpr;
    canvas.style.width = innerWidth + 'px';
    canvas.style.height = innerHeight + 'px';
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    glow.width = canvas.width >> 1;
    glow.height = canvas.height >> 1;
    if (!img || !img.width) return;

    const figH = innerHeight * 0.84;
    cellH = figH / ROWS;
    cellW = cellH * CHAR_ASPECT;
    const cols = Math.round((figH * img.width / (img.height * CROP)) / cellW);
    const rows = ROWS;

    // Let the browser average each cell's pixels by drawing the art at grid size.
    const s = document.createElement('canvas');
    s.width = cols; s.height = rows;
    const sc = s.getContext('2d', { willReadFrequently: true });
    sc.drawImage(img, 0, 0, img.width, img.height * CROP, 0, 0, cols, rows);
    const px = sc.getImageData(0, 0, cols, rows).data;
    const n = cols * rows;
    // optional baked depth map (scripts/make_depth_map.py): white = near.
    // Centered on 0.5 so she turns around her own middle, not the back plane.
    let depth = null;
    if (depthImg && depthImg.width) {
      sc.clearRect(0, 0, cols, rows);
      sc.drawImage(depthImg, 0, 0, depthImg.width, depthImg.height * CROP, 0, 0, cols, rows);
      const dp = sc.getImageData(0, 0, cols, rows).data;
      depth = new Float32Array(n);
      for (let i = 0; i < n; i++) depth[i] = dp[i * 4] / 255 - 0.5;
    }
    const lum = new Float32Array(n), mask = new Uint8Array(n);
    const raw = new Float32Array(n);
    for (let i = 0; i < n; i++) {
      raw[i] = Math.pow((0.2126 * px[i * 4] + 0.7152 * px[i * 4 + 1] + 0.0722 * px[i * 4 + 2]) / 255, 0.75);
      mask[i] = px[i * 4 + 3] >= ALPHA_FLOOR ? 1 : 0;
    }
    // local contrast (unsharp mask): at this resolution her eyes, brows and
    // lips are 1-2 cells, so lift each cell away from its neighbourhood mean
    for (let y = 0; y < rows; y++) for (let x = 0; x < cols; x++) {
      let sum = 0, cnt = 0;
      for (let dy = -2; dy <= 2; dy++) for (let dx = -2; dx <= 2; dx++) {
        const xx = x + dx, yy = y + dy;
        if (xx < 0 || yy < 0 || xx >= cols || yy >= rows || !mask[yy * cols + xx]) continue;
        sum += raw[yy * cols + xx]; cnt++;
      }
      const i = y * cols + x;
      lum[i] = Math.min(1, Math.max(0, raw[i] + (raw[i] - (cnt ? sum / cnt : raw[i])) * 1.6));
    }

    // two-pass chamfer distance to the silhouette edge -> rounded depth
    const dist = new Float32Array(n);
    for (let i = 0; i < n; i++) dist[i] = mask[i] ? 1e9 : 0;
    const D = (x, y) => (x < 0 || y < 0 || x >= cols || y >= rows) ? 0 : dist[y * cols + x];
    for (let y = 0; y < rows; y++) for (let x = 0; x < cols; x++) {
      const i = y * cols + x; if (!mask[i]) continue;
      dist[i] = Math.min(dist[i], D(x - 1, y) + 1, D(x, y - 1) + 1, D(x - 1, y - 1) + 1.414, D(x + 1, y - 1) + 1.414);
    }
    for (let y = rows - 1; y >= 0; y--) for (let x = cols - 1; x >= 0; x--) {
      const i = y * cols + x; if (!mask[i]) continue;
      dist[i] = Math.min(dist[i], D(x + 1, y) + 1, D(x, y + 1) + 1, D(x + 1, y + 1) + 1.414, D(x - 1, y + 1) + 1.414);
    }
    let maxD = 1;
    for (let i = 0; i < n; i++) if (dist[i] > maxD) maxD = dist[i];

    const L = (x, y) => lum[Math.min(rows - 1, Math.max(0, y)) * cols + Math.min(cols - 1, Math.max(0, x))];
    const M = (x, y) => x >= 0 && y >= 0 && x < cols && y < rows && mask[y * cols + x];
    const depthScale = cols * cellW * 0.45;
    const cells = [];
    for (let y = 0; y < rows; y++) {
      for (let x = 0; x < cols; x++) {
        const i = y * cols + x;
        if (!mask[i]) continue;
        const outline = !(M(x - 1, y) && M(x + 1, y) && M(x, y - 1) && M(x, y + 1));
        const l = lum[i];
        // Sobel on luminance -> line glyph along strong interior edges
        const gx = (L(x + 1, y - 1) + 2 * L(x + 1, y) + L(x + 1, y + 1)) - (L(x - 1, y - 1) + 2 * L(x - 1, y) + L(x - 1, y + 1));
        const gy = (L(x - 1, y + 1) + 2 * L(x, y + 1) + L(x + 1, y + 1)) - (L(x - 1, y - 1) + 2 * L(x, y - 1) + L(x + 1, y - 1));
        let edge = '';
        if (!outline && Math.hypot(gx, gy) > 0.75) {
          let ang = Math.atan2(gy, gx); if (ang < 0) ang += Math.PI;
          // edge runs perpendicular to the gradient; y is down in screen space
          edge = '|/-\\|'[Math.round(ang / (Math.PI / 4))];
        }
        if (l < INK_FLOOR && !outline && !edge) continue;

        const r = px[i * 4], g = px[i * 4 + 1], b = px[i * 4 + 2];
        const sat = Math.max(r, g, b) - Math.min(r, g, b);
        const fx = x / cols, fy = y / rows * CROP;  // fractions of the full image
        let eye = 0;
        for (const e of EYES) {
          const ex = (fx - e.x) / 0.055, ey = (fy - e.y) / 0.016;
          if (ex * ex + ey * ey < 1) eye = Math.abs(fy - e.y) < 0.5 / rows ? 2 : 1;  // 2 = lid line
        }
        const mx = (fx - MOUTH.x) / 0.022, my = (fy - MOUTH.y) / 0.008;
        const side = Math.abs(fx - 0.5);
        cells.push({
          x, y, l, edge, outline, eye,
          mouth: mx * mx + my * my < 1,
          // long side hair below the shoulders sways, more toward the tips
          hair: fy > 0.3 && side > 0.17 && l > 0.5 && sat < 60 ? Math.min(1, (fy - 0.3) * 1.8) : 0,
          X: (x - cols / 2) * cellW,
          Y: (y - rows / 2) * cellH,
          // negative = toward camera; baked depth map, rounded off by the silhouette distance
          Z: -(depth ? depth[i] + Math.sqrt(dist[i] / maxD) * 0.15 : Math.sqrt(dist[i] / maxD) - 0.5) * depthScale,
          fade: Math.min(1, (rows - y) / (rows * 0.18)),  // soft bottom edge of the bust
          keep: sat > 70 && l > 0.3 ? [Math.min(255, r * 1.15), Math.min(255, g * 1.15), Math.min(255, b * 1.1)] : null,
          seed: hash(x, y),
        });
      }
    }
    const anchor = (a) => ({ x: a.x * cols, y: a.y / CROP * rows, X: (a.x - 0.5) * cols * cellW, Y: (a.y / CROP - 0.5) * rows * cellH });
    fig = { cols, rows, cells, mouth: anchor(MOUTH), chest: anchor(CHEST), head: anchor(HEAD),
            width: cols * cellW, height: rows * cellH };
    if (introT < 0) introT = performance.now() / 1000;
    // resizing the canvas resets its context state, so the font goes here
    ctx.font = `${cellH.toFixed(2)}px "Cascadia Mono", Consolas, monospace`;
    ctx.textBaseline = 'middle';
    ctx.textAlign = 'center';
  }
  addEventListener('resize', layout);

  img = new Image();
  img.onload = layout;
  img.src = VESPER_FACE_URL;
  depthImg = new Image();
  depthImg.onload = layout;  // missing map -> silhouette-only depth
  depthImg.src = VESPER_FACE_URL.replace(/\.png$/i, '_depth.png');
  layout();

  let visemeState = null;
  addEventListener('vesper:viseme', (e) => {
    visemeState = startEnvelope(e.detail.envelope, e.detail.interval_ms, performance.now());
  });

  let mouseX = 0, mouseY = 0, ptrX = 0, ptrY = 0;  // -1..1, eased for parallax
  addEventListener('pointermove', (e) => {
    ptrX = e.clientX / innerWidth * 2 - 1;
    ptrY = e.clientY / innerHeight * 2 - 1;
  });

  let amp = 0, dim = 0, last = 0, prevState = null, changeT = -10, nextBlink = 3, mouthSmooth = 0;
  const lerp = (a, b, k) => a + (b - a) * k;

  function frame(now) {
    requestAnimationFrame(frame);
    if (now - last < 1000 / FPS) return;
    last = now;
    const t = now / 1000;
    ctx.clearRect(0, 0, innerWidth, innerHeight);
    if (!fig) return;

    const st = MODES[state] ? state : 'idle';
    if (st !== prevState) { if (prevState) changeT = t; prevState = st; }
    const paused = document.body.classList.contains('paused') || document.body.classList.contains('silenced');
    const motion = REDUCED || paused ? 0 : 1;
    const [tint, mix, sway, zoom, pitch] = MODES[st];
    const k = 0.06;
    cur.r = lerp(cur.r, tint[0], k); cur.g = lerp(cur.g, tint[1], k); cur.b = lerp(cur.b, tint[2], k);
    cur.mix = lerp(cur.mix, mix, k);
    cur.sway = lerp(cur.sway, paused ? 0.01 : sway, k);
    cur.zoom = lerp(cur.zoom, zoom, k);
    cur.pitch = lerp(cur.pitch, pitch, k);
    cur.halo = lerp(cur.halo, st === 'thinking' && motion ? 1 : 0, 0.05);
    cur.rain = lerp(cur.rain, st === 'thinking' && motion ? 1 : 0, 0.05);
    cur.sonar = lerp(cur.sonar, st === 'listening' && motion ? 1 : 0, 0.06);
    cur.voice = lerp(cur.voice, st === 'speaking' && motion ? 1 : 0, 0.08);
    cur.glitch = lerp(cur.glitch, st === 'error' ? 1 : 0, 0.1);
    dim = lerp(dim, paused ? 1 : 0, 0.06);
    mouseX = lerp(mouseX, ptrX, 0.05);
    mouseY = lerp(mouseY, ptrY, 0.05);

    // the orb loop normally owns these; the HUD's mode-colored accents read them
    const root = document.documentElement.style;
    root.setProperty('--mode-r', Math.round(cur.r));
    root.setProperty('--mode-g', Math.round(cur.g));
    root.setProperty('--mode-b', Math.round(cur.b));

    // listening amplitude arrives over the websocket into the page's volTarget
    amp = lerp(amp, volTarget, 0.25);
    volTarget *= 0.82;
    const mouthRaw = st !== 'speaking' ? 0
      : visemeState ? mouthWeightAt(visemeState, now)
      : Math.max(0, Math.sin(t * 9) * 0.6 + Math.sin(t * 3.7) * 0.4);
    mouthSmooth = lerp(mouthSmooth, mouthRaw, 0.5);
    const mouth = mouthSmooth;

    if (t > nextBlink + 0.16) nextBlink = t + 2.5 + hash(Math.floor(t), 3) * 4.5;
    const blinking = motion && t > nextBlink && t < nextBlink + 0.16;

    const { cols, rows, cells } = fig;
    const stutter = Math.floor(t * 2.5);
    const yaw = Math.sin(t * 0.33) * cur.sway * motion + mouseX * 0.32
      + cur.glitch * (hash(stutter, 1) - 0.5) * 0.1;
    const pit = cur.pitch + Math.sin(t * 0.23) * cur.sway * 0.3 * motion - mouseY * 0.07;
    const cy = Math.cos(yaw), sy = Math.sin(yaw), cp = Math.cos(pit), sp = Math.sin(pit);
    const scale = cur.zoom * (1 + 0.01 * Math.sin(t * 0.9) * motion);
    const ox = innerWidth / 2, oy = innerHeight / 2 + cellH * 6;
    const project = (X, Y, Z, out) => {
      const x1 = X * cy + Z * sy, z1 = -X * sy + Z * cy;
      const y2 = Y * cp - z1 * sp, z2 = Y * sp + z1 * cp;
      const s = FOCAL / (FOCAL + z2) * scale;
      out.x = ox + x1 * s; out.y = oy + y2 * s; out.z = z2;
    };
    const P = { x: 0, y: 0, z: 0 };
    const rgb = (r, g, b) => `rgb(${r | 0},${g | 0},${b | 0})`;

    // ── rings behind her: sonar (listening) and voice (speaking) ──
    const ring = (center, strength, speed, color, count) => {
      if (strength < 0.01) return;
      const maxR = fig.width * 0.95;
      for (let k2 = 0; k2 < count; k2++) {
        const f = (t * speed + k2 / count) % 1;
        const R = 40 + f * maxR;
        const a = strength * (1 - f) * (1 - f);
        if (a < 0.02) continue;
        const pts = Math.floor((Math.PI * 2 * R) / (cellW * 1.8));
        ctx.fillStyle = rgb(color[0] * a, color[1] * a, color[2] * a);
        for (let p = 0; p < pts; p++) {
          const ang = p / pts * Math.PI * 2;
          project(center.X + Math.cos(ang) * R, center.Y + Math.sin(ang) * R * 0.92, fig.width * 0.25, P);
          ctx.fillText(hash(p, k2) < 0.15 ? ':' : '.', P.x, P.y);
        }
      }
    };
    ring(fig.chest, cur.sonar * (0.45 + amp * 1.2), 0.32, [200, 236, 86], 4);
    ring(fig.mouth, cur.voice * (0.25 + mouth * 0.9), 0.55, [190, 120, 255], 5);

    // ── her ──
    const intro = t - introT;
    const band = (t - changeT) / 0.7 * rows;  // state-change scramble sweep
    const codeTick = Math.floor(t * 10);
    const glitchTick = Math.floor(t * 8);
    const m = cur.mix, dimK = 1 - dim * 0.6;
    for (let n = 0; n < cells.length; n++) {
      const c = cells[n];
      const reveal = (c.y / rows) * 1.1 + c.seed * 0.3;
      if (intro < reveal || c.seed > c.fade * 1.3) continue;  // not yet decoded / dissolved bust edge

      let X = c.X, Y = c.Y, Z = c.Z, Lv = c.l, ch = null, cr = 0, cg = 0, cb = 0;

      // light drifting across her like water caustics
      Lv += Math.sin(c.x * 0.14 + t * 0.6) * Math.sin(c.y * 0.09 - t * 0.45) * 0.07 * motion;
      if (c.hair) X += Math.sin(t * 0.8 + c.y * 0.05) * c.hair * cellW * 1.6 * motion;
      if (cur.voice > 0.01 && c.y < fig.mouth.y + 14) Y += Math.sin(t * 5) * mouth * cellH * 0.35;

      if (cur.voice > 0.01) {
        const dx = c.x - fig.mouth.x, dy = (c.y - fig.mouth.y) * 0.6;
        const d = Math.sqrt(dx * dx + dy * dy);
        const w = Math.max(0, Math.sin(d * 0.45 - t * 8)) * Math.exp(-d / 26) * mouth * cur.voice;
        Lv += w * 0.5; Z -= w * cellW * 3;
      }
      if (cur.sonar > 0.01) {
        const dx = c.x - fig.chest.x, dy = (c.y - fig.chest.y) * 0.6;
        const d = Math.sqrt(dx * dx + dy * dy);
        const w = Math.max(0, Math.sin(d * 0.2 - t * 5)) * Math.exp(-d / 50) * (0.3 + amp) * cur.sonar;
        Lv += w * 0.35; Z -= w * cellW * 2.5;
      }
      if (cur.rain > 0.01) {
        const head = ((t * (0.18 + hash(c.x, 1) * 0.25) + hash(c.x, 2)) % 1.5) * rows;
        const d = head - c.y;
        if (d >= 0 && d < 10) {
          Lv += (1 - d / 10) * 0.6 * cur.rain;
          if (d < 1.5) ch = CODE[(hash(c.x * 7 + c.y, codeTick) * CODE.length) | 0];
        }
      }

      Lv = Math.min(1, Math.max(0, Lv));
      if (ch) { /* rain head already picked */ }
      else if (intro < reveal + 0.25 || Math.abs(c.y - band) < 2.5) {
        ch = CODE[(hash(n, codeTick) * CODE.length) | 0];
        Lv = Math.min(1, Lv + 0.4);
      } else if (c.eye && blinking) {
        if (c.eye !== 2) continue;
        ch = '-'; Lv = 0.35;
      } else if (c.mouth && mouth > 0.2) {
        ch = mouth > 0.7 ? 'O' : mouth > 0.45 ? 'o' : '-';
        cr = 170; cg = 90; cb = 140;
      } else if (c.edge) {
        ch = c.edge; Lv = Math.max(Lv, 0.5);
      } else if (c.outline && Lv < INK_FLOOR + 0.08) {
        ch = '.'; Lv = 0.32;
      } else {
        ch = RAMP[Math.max(1, Math.round(Lv * (RAMP.length - 1)))];
        if (motion && hash(n, Math.floor(t * 3)) < 0.012) ch = CODE[(c.seed * CODE.length) | 0];
      }

      if (!cr) {
        const base = c.keep || palette(Lv * 0.9);  // keep headroom so skin is not blown out
        cr = lerp(base[0], cur.r * (0.35 + 0.65 * Lv), m);
        cg = lerp(base[1], cur.g * (0.35 + 0.65 * Lv), m);
        cb = lerp(base[2], cur.b * (0.35 + 0.65 * Lv), m);
      }

      project(X, Y, Z, P);
      const fog = Math.min(1.1, Math.max(0.4, 1 - P.z / (FOCAL * 0.45))) * dimK * c.fade;
      let gx = 0;
      const glitchRow = cur.glitch > 0.3 && hash(c.y >> 1, glitchTick) < 0.12;
      if (cur.glitch > 0.01) gx = (hash(c.y >> 3, stutter) - 0.5) * cellW * 2.5 * cur.glitch;
      if (glitchRow) {
        const off = (hash(glitchTick, c.y) - 0.5) * cellW * 8;
        ctx.fillStyle = 'rgba(255,40,70,0.7)'; ctx.fillText(ch, P.x + gx + off - 2, P.y);
        ctx.fillStyle = 'rgba(60,220,255,0.6)'; ctx.fillText(ch, P.x + gx + off + 2, P.y);
        continue;
      }
      ctx.fillStyle = rgb(cr * fog, cg * fog, cb * fog);
      ctx.fillText(ch, P.x + gx, P.y);
    }

    // ── thinking halo: two counter-rotating rings of code around her head ──
    if (cur.halo > 0.01) {
      const rings = [[fig.width * 0.5, 0.7, 0.28, 120], [fig.width * 0.38, -1.1, -0.18, 90]];
      rings.forEach(([R, spd, tilt, count], ri) => {
        for (let p = 0; p < count; p++) {
          const ang = p / count * Math.PI * 2 + t * spd;
          project(fig.head.X + Math.cos(ang) * R, fig.head.Y + Math.sin(ang) * R * tilt, Math.sin(ang) * R, P);
          const front = P.z < 0 ? 1 : 0.4;
          const a = Math.min(1, cur.halo * front * (0.8 + 0.4 * Math.sin(ang * 3 + t * 2)));
          ctx.fillStyle = rgb(255 * a, 170 * a, 110 * a);
          ctx.fillText(CODE[(hash(p + ri * 97, codeTick) * CODE.length) | 0], P.x, P.y);
        }
      });
    }

    // ── bloom: a blurred half-res copy added back on top ──
    gctx.clearRect(0, 0, glow.width, glow.height);
    gctx.filter = 'blur(4px)';
    gctx.drawImage(canvas, 0, 0, glow.width, glow.height);
    ctx.save();
    ctx.setTransform(1, 0, 0, 1, 0, 0);
    ctx.globalCompositeOperation = 'lighter';
    ctx.globalAlpha = 0.32 * dimK;
    ctx.drawImage(glow, 0, 0, canvas.width, canvas.height);
    ctx.restore();
  }

  requestAnimationFrame(frame);
}
