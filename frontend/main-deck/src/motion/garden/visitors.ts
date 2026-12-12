import { pixels, smooth } from "./pixels";
const { PI, sin, cos, round, max, abs } = Math, tau = PI * 2;

// The moth's four wings rotate about separate joints. Branching veins and
// the light patches on the wings follow the same projection as the membrane.
export function moth(c: CanvasRenderingContext2D, t: number) {
  const cx = c.canvas.width / 2, base = c.canvas.height - 3;
  const pal = ['#092e21', '#16513a', '#177454', '#28a968', '#6ad754', '#aded4a', '#d9ff82', '#f1ffcd'];
  const { dot, line, oval } = pixels(c, pal);
  const cycle = t * tau / 16, lift = (.55 + .45 * cos(cycle * 2 + .8)) ** 1.12;
  const sway = sin(cycle - .7), roll = cos(cycle - .7);
  const x = cx + 36 * sway + 9 * sin(3 * cycle);
  const y = max(16, base - 10 - lift * (3.2 + .84 * cos(cycle * 6)) + .56 * sin(t * 5.1));
  for (let i = 0; i < 7; i++) {
    const u = (t * .64 + i * .147) % 1;
    const d = i % 2 ? -1 : 1;
    dot(x + d * (11 + u * 11) + 2 * sin(t + i), y - 1 + u * 6 + sin(i * 17) * 4, u > .67 ? 1 : u > .29 ? 2 : 4);
  }
  c.save();
  c.translate(round(x), round(y));
  const beat = .5 + .5 * cos(2 * PI * (1.35 * t + .36 * sin(cycle * 2)));
  const fold = (.68 * beat + .32 * cos(4 * cycle) ** 2) * (.38 + .62 * lift);
  for (const s of [-1, 1]) {
    const spread = 1.04 - .45 * fold - s * roll * .05;
    for (let wing = 0; wing <= 1; wing++) {
      const project = (u: number, v: number) => {
        const dx = u * spread;
        return [s * round(1 + dx), round(v + u * (wing ? .23 - .33 * fold + s * .055 * roll : .03 - .12 * fold + s * .055 * roll) + (wing ? -1 : 1.2))];
      };
      const p = (u: number, v: number, k: number) => { const [a, b] = project(u, v); dot(a, b, k); };
      const limit = wing ? 16 : 12;
      for (let i = 0; i <= limit; i++) {
        const u = i / limit;
        const mid = wing ? -u * 8.6 : 3.95 * u;
        const radius = (wing ? 6.45 : 4.65) * Math.pow(sin(PI * (u * .94 + .035)), .66);
        for (let j = round(mid - radius); j <= round(mid + radius); j++) {
          const edge = abs(j - mid) / radius;
          let shade = edge > .82 ? 2 : wing ? 3 : 2;
          if (wing && j < mid + .5)
            shade = u > .54 ? 5 : 4;
          if (!wing && j > mid + .1)
            shade = 3;
          if (edge > .8 && j < mid && wing)
            shade = 6;
          if (i < 3)
            shade = 2;
          if (wing && i > 12 && j > mid)
            shade = 3;
          p(i, j, shade);
        }
      }
      for (let i = 1; i < limit; i++) {
        const u = i / limit;
        p(i, wing ? -round(9 * u) : round(4 * u), i < 5 ? 1 : wing ? 3 : 2);
        if (wing && i >= 6 && i <= 10)
          p(i, -4 - (i - 6) * 1.55, 3);
      }
      if (wing) {
        for (const [u, v, b] of [[9, -6, 1], [10, -6, 1], [11, -6, 1], [9, -7, 1], [11, -7, 1], [9, -8, 1], [10, -8, 1], [11, -8, 1], [10, -7, 7], [6, -5, 6], [8, -8, 6], [13, -10, 7]])
          p(u, v, b);
      }
      else {
        p(7, 3, 5);
        p(7, 4, 4);
        p(8, 3, 5);
        p(5, 4, 4);
        p(10, 6, 4);
        p(11, 7, 4);
        p(12, 8, 5);
      }
    }
  }
  // A bright abdomen bends behind the thorax. The two feelers move independently.
  for (let j = 4; j >= 0; j--) {
    const u = round(.6 * sin(t * 3 - j * .7) - roll * j * .28);
    dot(u - 1, j + 2, j === 4 ? 6 : j % 2 ? 3 : 4, 3, 1);
  }
  oval(0, 1, 2.4, 2.8, 2);
  for (const s of [-1, 1]) {
    const end = s * (3 + sin(t * 3 + s));
    line(s, -4, s * 2, -8, 1);
    line(s * 2, -8, end, -10, 5);
    dot(end, -11, 6, 2, 2);
    dot(s * 3, 3, 4, 1, 2);
  }
  oval(0, -1, 4.6, 4, 3);
  oval(0, -1, 4, 3.8, 5);
  dot(-2, -5, 6, 5);
  dot(-3, -4, 6, 3);
  const blink = (t + .37) % 4.7 < .18;
  for (const s of [-1, 1]) {
    const u = s === 1 ? 1 : -3;
    dot(u, blink ? 0 : -2, '#0d251d', 2, blink ? 1 : 3);
    if (!blink)
      dot(u, -2, 1);
    dot(s * 3, 1, 6);
  }
  dot(0, 1, 3);
  c.restore();
}

// A traveling compression wave drives the snail's foot. The shell rolls
// slightly off phase with the head and the two eyes retract at rest.
export function snail(c: CanvasRenderingContext2D, t: number) {
  const cx = c.canvas.width / 2, base = c.canvas.height - 3, phase = t * tau / 24;
  const { dot, line, oval } = pixels(c, ['#132d1a', '#25592d', '#378644', '#63ad39', '#91d436', '#b1ef43', '#d8fc7c', '#f1ffbe']);
  const going = cos(phase + .24), dir = going > 0 ? 1 : -1, pace = abs(going), wiggle = sin(t * 3.8);
  const x = cx + 33 * sin(phase + .24);
  c.save();
  c.translate(round(x), round(base - 1));
  c.scale(dir, 1);
  const pull = smooth((.33 - pace) / .33), squish = pace * wiggle, turn = smooth(pace / .24);
  // The mucus trail vanishes into individual cells.
  for (let i = 0; i < 9; i++) {
    const age = (t * .51 + i * .109) % 1;
    if (age > .86 || age > pace + .1)
      continue;
    dot(-13 - age * 18, -1 - age * age * (3 + i % 3) + .5 * cos(t * 1.5 + i), age > .52 ? 1 : age > .26 ? 2 : 4, i % 3 === 0 ? 2 : 1, 1);
  }
  const head = round(1 + (8 + squish - pull * 1.5) * turn), cy = round(-5 + cos(t * 2.1) * .45 + pull);
  for (let i = round(-6 - 8 * turn); i <= head + 3; i++) {
    const wave = sin(t * 4 - i * .86), top = round(1 + 4.5 * smooth((i + 14) / 10) + .38 * wave);
    dot(i, -top, 3, 1, top);
    dot(i, -2, 4, 1, 2);
    dot(i, -top, 5);
    if (wave < .35)
      dot(i, 0, 2);
  }
  const shellX = round(-3 * turn + squish * .6), shellY = -10 + round(.54 * sin(t * 3.8 - .8));
  oval(shellX, shellY, 8.6, 8.6, 1);
  oval(shellX, shellY, 8, 8, 3);
  oval(shellX - 1, shellY - 1, 7.3, 7, 4);
  for (let i = 0; i < 134; i++) {
    const a = i * .103 + .12 * sin(t * 3.8), r = 1.2 + i * .051;
    const xx = shellX + cos(a) * r, yy = shellY + sin(a) * r;
    dot(xx, yy, 2, 2, 2);
    dot(xx, yy, 1);
    dot(shellX + cos(a) * (r + .96), shellY + sin(a) * (r + .96), i % 15 > 10 ? 6 : 5);
  }
  dot(shellX - 4, shellY - 7, 6, 4);
  dot(shellX - 5, shellY - 6, 7, 2);
  // Leaf bud on the shell opens into a tiny frond.
  const lean = 1.5 * sin(t * 1.8);
  line(-5, shellY - 7, -5 + lean, shellY - 10, 3);
  dot(-6 + lean, shellY - 11, 4, 3, 2);
  dot(-4 + lean, shellY - 12, 5, 3, 2);
  dot(-3 + lean, shellY - 12, 6, 2);
  dot(-8 + lean, shellY - 11, 3, 2, 2);
  dot(-9 + lean, shellY - 12, 5, 2);
  const blink = (t + .1) % 5.2 < .26;
  for (let s = 0; s <= 1; s++) {
    const tx = head + (s ? 4 : -1) + round(sin(2 * t + s) * .6);
    const ty = cy - 7 - s + round(3 * pull + .6 * sin(2.25 * t + s));
    line(head - 1 + s * 3, cy - 1, tx, ty, 4);
    line(head + s * 3, cy - 1, tx + 1, ty, 5);
    oval(tx, ty, 2, 2, 5);
    dot(tx - 1, ty - 2, 6, 3);
    dot(tx, blink ? ty : ty - 1, 0, 2, blink ? 1 : 3);
  }
  oval(head, cy, 4.1, 4.2, 4);
  oval(head + 1, cy - 1, 3.8, 3, 5);
  dot(head + 1, cy, 1, 2);
  dot(head + 3, cy - 1, 1);
  dot(head - 2, cy - 1, 6, 2);
  dot(head + 1, cy + 2, 4, 2);
  c.restore();
}
