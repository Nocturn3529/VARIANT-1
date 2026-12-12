import { pixels, smooth } from "./pixels";
const tau = Math.PI * 2, { sin, cos, abs, floor, round, exp, max, min } = Math;
const colors = ['#265438', '#437f35', '#69ac2c', '#8dd628', '#aeeb39', '#d1fd68', '#ebffad'];
const dark = '#142209';

function hash(x: number, y: number) {
  let k = (x * 198491317 + y * 6542989) | 0;
  k = Math.imul(k ^ (k >>> 15), 2246822519);
  return ((k ^ (k >>> 13)) >>> 0) / 4294967296;
}

// Dotted contours behind Sprout in the welcome panel.
export function welcomeField(ctx: CanvasRenderingContext2D) {
  const { width: w, height: h } = ctx.canvas, { dot } = pixels(ctx, colors);
  const ridge = (x: number, i: number) => 34 + i * 5.5 + 6 * sin(.032 * x + i * .93) + 2.6 * sin(.089 * x - .4 * i) + 4 * cos(.018 * x + i * .5);
  for (let x = 0; x < w; x++) {
    for (let i = 0; i < 4; i++) {
      const y = round(ridge(x, i));
      for (let d = 0; d < h - y; d++) {
        const r = hash(x + d, i * 12 - d);
        if (d === 0 || r < .49 - d * .057) {
          const alpha = (1 - smooth((y + d - 38) / 16)) * (.22 + .68 * exp(-((x - w * .73) ** 2) / 2650));
          ctx.globalAlpha = alpha * (d === 0 ? .72 : .62);
          dot(x, y + d, d === 0 ? ['#355436', '#548536', '#7bab38', '#91cf41'][i] : '#355925');
        }
      }
    }
  }
  ctx.globalAlpha = 1;
  // Small branching spores rise from the nearest ridge.
  for (const [x, n, flip] of [[14, 4, 1], [32, 6, -1], [54, 3, 1], [111, 4, -1], [127, 8, 1], [136, 3, -1], [198, 5, -1], [212, 10, 1], [223, 6, 1]]) {
    const y = round(ridge(x, 1));
    for (let k = 0; k < n; k++) {
      const u = x + round(flip * (k / n) ** 2 * 3);
      dot(u, y - k, k === n - 1 ? '#93c043' : '#486c30');
      if (k === floor(n * .56))
        dot(u - flip, y - k - 1, '#698b38', 2, 1);
    }
  }
  for (let i = 0; i < 72; i++) {
    const x = hash(i, 8) * w, y = hash(i, 9) * 36;
    if (x < 85 || y < 5)
      continue;
    ctx.globalAlpha = .12 + hash(i, 11) * .46;
    dot(x, y, i % 3 ? 3 : 6);
  }
  ctx.globalAlpha = 1;
}

export function sprout(ctx: CanvasRenderingContext2D, t: number, hero = false) {
  const { width: w, height: h } = ctx.canvas, { dot: p } = pixels(ctx, colors);
  const phase = (t + .4) % 21;
  const right = smooth((phase - 1.2) / 3.1), left = smooth((phase - 7) / 4.2), home = smooth((phase - 15.2) / 3.5);
  const walk = 14 * right - 49 * left + 35 * home;
  const vel = sin(Math.PI * right) - sin(Math.PI * left) + sin(Math.PI * home);
  const drift = hero ? 1.5 * sin(t * 1.2) : walk;
  const x0 = round(hero ? w * .713 + drift : w / 2 + 22 + drift);
  const ground = hero ? 36 : h - 3;
  const stretch = sin(t * 2.6) * .55 + abs(vel) * sin(walk * 1.45) * .75;
  const reach = sin(Math.PI * smooth((phase - 3.8) / 3.1)) + sin(Math.PI * smooth((phase - 11.3) / 3.6));
  const look = hero ? -.8 : cos(phase * tau / 21 - .38);
  const side = look > .28 ? 1 : look < -.28 ? -1 : 0;
  // A clutch of released cells drifts, branches, and decays, then goes quiet.
  for (let i = 0; i < 7; i++) {
    const age = ((t + i * .4 + 2.4) % 6.6) / 3.5;
    if (age >= 1)
      continue;
    const v = i % 2 ? 1 : -1;
    const x = x0 + v * (10 + 8 * age + 2 * sin(i + 3 * age)), y = ground - 6 - (13 + i % 4) * age + sin(age * 5 + i);
    const tone = age < .2 ? 1 : age < .52 ? 3 : age < .75 ? 1 : 0;
    p(x, y, tone);
    if (i % 3 === 0 && age < .57)
      p(x + v * round(4 * age), y + 1, 1);
  }
  ctx.save();
  ctx.translate(x0, ground);
  // Paired growths bend in opposite directions as the body travels.
  const lean = vel * 1.5 + side * .6, top = -13 + stretch - reach;
  for (const dir of [-1, 1]) {
    const long = dir === -1, swing = 1.2 * sin(t * 2.1 + dir) + dir * reach * 1.7;
    const tx = dir * (long ? 4.5 : 6.6) + swing - vel * 2, ty = top - (long ? 7.5 : 5.4) + cos(t * 2.1 + dir) * .7 - 1.2 * reach;
    for (let i = 0; i < 12; i++) {
      const u = i / 11, x = dir * 1.4 + lean * (1 - u) + (tx - dir * 1.4) * u * u;
      p(x, top + 2 + (ty - top - 2) * u, i < 7 ? 2 : 4, 2, 1);
    }
    p(tx - 1, ty - 1, 3, 3, 3);
    p(tx - 1, ty - 1, 5, 3, 2);
    p(tx - 1, ty, 4, 4, 1);
    p(tx, ty - 1, 6, 1, 1);
    if (long) {
      p(tx - 1, ty - 2, 4, 2, 1);
      p(tx - 2, ty - 1, 3, 1, 2);
    }
  }
  // Root pads hold the baseline as neighboring body cells lift and settle.
  for (let j = 0; j < 4; j++) {
    const u = j * 4.65 - 7 + sin(walk * .95 + j * 2) * abs(vel);
    const lift = round(max(0, abs(vel) * 1.65 * sin(walk * 1.18 + j * Math.PI) + .45 * sin(t * 2.8 + j)));
    p(u - 1, -4 - lift, 1, 3, 4);
    p(u - 1, -2 - lift, 3, 3, 2);
    p(u - 2, -1 - lift, 2, 4, 1);
  }
  // Union of a few live cell clusters. A discrete edge preserves the pixel silhouette.
  const lobes = [
    [lean, -7.7 + stretch * .45, 8.2 - reach * .5, 6.6 - stretch * .42 + reach * .8],
    [-6.2 + lean * .36, -5.7 + sin(t * 2.8) * .54, 4.05, 3.76],
    [6.3 + lean * .36, -5.35 - cos(t * 2.5) * .66, 3.85, 3.65],
    [1, -4, 7.55, 2.9]
  ];
  const edge = (x: number, y: number) => {
    let strength = -10;
    for (const [cx, cy, rx, ry] of lobes) {
      const a = 1 - ((x - cx) / rx) ** 2 - ((y - cy) / ry) ** 2;
      strength = max(strength, a) + .025 * max(0, 1 - abs(a - strength) * 3);
    }
    return strength;
  };
  for (let y = -17; y < 0; y++)
    for (let x = -12; x <= 12; x++) {
      const here = edge(x, y);
      if (here < 0)
        continue;
      const light = edge(x - .35, y - 1);
      let color = y < -5 ? 4 : y < -3 ? 3 : 2;
      if (light < 0)
        color = 5;
      else if (edge(x + .32, y + 1) < 0)
        color = 1;
      else if (abs(x - lean) > 6)
        color -= 1;
      if (hash(x, y) > .86 && (y < -10 || abs(x) > 6 || y > -4))
        color += hash(x, y + 1) > .52 ? 1 : -1;
      p(x, y, max(1, min(5, color)));
    }
  // The eyes follow moving spores. Short, asynchronous blinks break the cycle.
  const faceX = round(lean * .7 + look * 1.8), faceY = round(-9 + stretch * .45 - reach);
  const blink = (t + 1.4) % 5.4 < .21 || (t + 1) % 8.12 < .15;
  for (const d of [-1, 1]) {
    const x = faceX + (d === -1 ? -3 : 2);
    if (blink)
      p(x, faceY + 2, dark, 2, 1);
    else {
      p(x, faceY, dark, 2, 4);
      p(x, faceY, '#24370c', 2, 1);
    }
  }
  p(faceX - .4, faceY + 3, '#517b1c', 1, 1);
  p(faceX - 5, faceY + 3, 5, 2, 1);
  p(faceX + 4, faceY + 3, 5, 2, 1);
  ctx.restore();
}
