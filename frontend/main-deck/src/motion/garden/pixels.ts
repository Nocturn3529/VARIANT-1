const { max, min, round, abs, floor, sqrt } = Math;
export const clamp = (x: number) => max(0, min(1, x));
export const smooth = (x: number) => clamp(x) ** 2 * (3 - 2 * clamp(x));

export function rand(x: number, y = 0) {
  let n = Math.imul(x, 1597334677) ^ Math.imul(y, 3812015801);
  n = Math.imul(n ^ (n >>> 16), 2246822519);
  return ((n ^ (n >>> 13)) >>> 0) / 4294967296;
}

type Ink = number | string;

export function pixels(c: CanvasRenderingContext2D, tones: string[]) {
  const dot = (x: number, y: number, color: Ink, w = 1, h = 1) => {
    c.fillStyle = typeof color === 'string' ? color : tones[color];
    c.fillRect(round(x), round(y), w, h);
  };
  const line = (x: number, y: number, u: number, v: number, color: Ink) => {
    const steps = max(1, Math.ceil(max(abs(u - x), abs(v - y))));
    for (let i = 0; i <= steps; i++)
      dot(x + (u - x) * i / steps, y + (v - y) * i / steps, color);
  };
  const oval = (x: number, y: number, rx: number, ry: number, color: Ink) => {
    for (let j = -floor(ry); j <= floor(ry); j++) {
      const w = round(rx * sqrt(1 - j * j / (ry * ry + .15)));
      dot(x - w, y + j, color, w * 2 + 1);
    }
  };
  return { dot, line, oval };
}
