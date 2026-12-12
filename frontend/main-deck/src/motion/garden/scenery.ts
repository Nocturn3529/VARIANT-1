import { pixels, smooth, rand } from "./pixels";
const { PI, sin, cos, round, floor, max, min, abs, hypot } = Math, tau = PI * 2;

export type Scene = {
  ctx: CanvasRenderingContext2D;
  w: number;
  h: number;
  land?: HTMLCanvasElement;
};

// Cache the ridges. Only the grasses and airborne seeds change each frame.
export function meadow(s: Scene, t: number) {
  const { w, h, ctx } = s;
  const tones = ['#102019', '#182e20', '#244429', '#386032', '#63933c', '#99c44a', '#d1ef77'];
  const ridge = (x: number, i: number) => {
    const a = x / w, edge = abs(a - .5) * 2;
    return h - ((.04 + .155 * edge ** 2.7) * (1 + i * .16) + .05 * i) * h + min(h / 250, 1) * (4 * sin(x * .046 + i * 3) + 3 * sin(.105 * x + .8 * i) + 1.6 * sin(.22 * x + i));
  };
  if (!s.land) {
    const base = ctx.canvas.ownerDocument.createElement('canvas');
    base.width = w;
    base.height = h;
    const layer = base.getContext('2d');
    if (!layer)
      return;
    s.land = base;
    const { dot } = pixels(layer, tones);
    const glow = layer.createLinearGradient(0, h * .52, 0, h);
    glow.addColorStop(0, '#18261d00');
    glow.addColorStop(1, '#16271975');
    layer.fillStyle = glow;
    layer.fillRect(0, 0, w, h);
    for (let i = 2; i >= 0; i--) {
      for (let x = 0; x < w; x++) {
        const a = round(ridge(x, i));
        dot(x, a, '#0b120e', 1, h - a);
        if (rand(x, i + 500) > .14)
          dot(x, a, 3 - i);
        for (let d = 1; d < min(h - a, 26); d++)
          if (rand(x, d + i * 140) < .64 * Math.pow(.84, d))
            dot(x, a + d, max(0, 2 - i - floor(d / 6)));
        if (rand(x, 12 * i + 38) > .81)
          dot(x, a - 1, 2 - i);
      }
    }
    const fade = layer.createLinearGradient(0, h - 24, 0, h);
    fade.addColorStop(0, '#090a0a00');
    fade.addColorStop(1, '#090a0aee');
    layer.fillStyle = fade;
    layer.fillRect(0, h - 24, w, 24);
  }
  ctx.drawImage(s.land, 0, 0);
  const { dot, line } = pixels(ctx, tones);
  for (let i = 0; i < min(110, w * .25); i++) {
    const x = rand(i, 19) * w, edge = abs(x / w - .5) * 2;
    const alt = i % 4 === 0 ? 1 : 0, y = ridge(x, alt);
    const height = round((.3 + rand(i, 2) ** 3) * (3.3 + min(h * .09, 21) * edge ** 1.7));
    const wind = sin(x * .064 + t * 1.6) + .5 * sin(t * 2.4 + i);
    const sway = .13 * height * wind;
    const leaf = y - height;
    ctx.globalAlpha = .32 + .64 * edge;
    let last = x;
    for (let j = 1; j <= height; j++) {
      const u = j / height, step = x + u * (sway * u + 3 * sin(i));
      line(last, y - j + 1, step, y - j, j < height * .5 ? 1 : 2);
      if (j > 3 && j % 4 === 0) {
        const toward = j % 8 === 0 ? 1 : -1;
        line(step, y - j, step + 2.5 * toward, y - j - 2, 3);
        dot(step + toward, y - j - 2, 2);
      }
      last = step;
    }
    if (height > 8 && i % 3 === 0) {
      dot(last - 1, leaf - 1, 4, 3, 2);
      dot(last, leaf - 2, 5);
      if (height > 13)
        dot(last + 1, leaf - 2, 3);
    }
    else
      dot(last, leaf, 3);
  }
  // Seed motes drift up and fade out before they reach the letters.
  for (let i = 0; i < 62; i++) {
    const u = (rand(i, 16) + t * (.022 + rand(i, 95) * .048)) % 1;
    const x = rand(i, 87) * w + 8 * sin(i + t * .64) + u * 9;
    const y = ridge(x, 1) - u * (22 + rand(i, 12) * h * .58);
    const clear = smooth((hypot((x - w / 2) / 82, (y - h / 2 + 6) / 50) - 1) * 1.7);
    ctx.globalAlpha = sin(PI * u) * clear * (.34 + .32 * sin(i + t * 1.6));
    dot(x, y, i % 6 ? 5 : 6);
    if (i % 7 === 0) {
      ctx.globalAlpha *= .25;
      dot(x - 1, y - 1, 5, 3, 3);
    }
  }
  ctx.globalAlpha = 1;
}

// Fireflies share a pair of moving attractors. Slightly different lags and
// phases split and reunite the two streams around the clear central area.
export function fireflies({ w, h, ctx }: Scene, t: number) {
  const { dot } = pixels(ctx, ['#4c8d56', '#7fcb42', '#d6ff7a']);
  for (let i = 0; i < 94; i++) {
    const far = rand(i, 1), phase = rand(i, 77) * tau;
    const u = t * (.16 + .082 * rand(i, 2)) + phase;
    const wave = t * .24 + sin(u * 2 + .9 * t) * .32;
    const a = u + .43 * sin(u * 3 + wave) + .27 * sin(u * 2 - .17 * t) + .03 * cos(t + i);
    const rx = min(w * .47, max(95, w * (.22 + far * .22))), ry = min(h * .4, max(45, h * (.20 + far * .21)));
    const r = .99 + .094 * sin(phase + wave * 3);
    const x = w * .5 + rx * cos(a) * r;
    const y = h * .48 + ry * sin(a) * r + 7 * sin(u * 3 + t * .6);
    const brightness = .65 + .35 * cos(phase * 9 + t * 2.4);
    const clear = smooth((hypot((x - w / 2) / 73, (y - h * .47) / 43) - 1) * 2.3);
    const hue = i % 8 === 0 ? 2 : i % 3 ? 1 : 0;
    ctx.globalAlpha = clear * brightness * (hue === 2 ? .94 : .54);
    dot(x, y, hue);
    if (hue === 2) {
      ctx.globalAlpha *= .23;
      dot(x - 1, y - 1, 1, 3, 3);
      ctx.globalAlpha *= .28;
      dot(x - 2, y - 2, 0, 5, 5);
    }
    for (let j = 1; j < 5; j++) {
      ctx.globalAlpha *= .6;
      dot(x + j * sin(a), y - j * .63 * cos(a), 1);
    }
  }
  ctx.globalAlpha = 1;
}
