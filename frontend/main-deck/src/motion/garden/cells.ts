import {clamp, rand, smooth} from "./pixels";
import type {Scene} from "./scenery";

const {floor, cos, sin, hypot, min, max} = Math;
const tones = ["#40783b", "#93e64d", "#78d646", "#66b73c", "#60a343", "#519144",
  "#457b3a", "#387037", "#376637", "#325236", "#315134"];

// Conway B3/S23. Cell values keep the age of each survivor. A separate
// afterglow fades over three generations without affecting births.
export function cellColony({w, h, ctx}: Scene) {
  const columns = floor(w / 2), rows = floor(h / 2);
  let live = new Uint8Array(columns * rows);
  let next = new Uint8Array(live.length);
  const afterglow = new Uint8Array(live.length);
  const opacity = new Float32Array(live.length);
  for (let y = 1; y < rows - 1; y++) {
    for (let x = 1; x < columns - 1; x++) {
      const i = x + y * columns;
      const band = hypot(x / columns - .5, y / rows - .5);
      const pockets = sin(x * .25 + 2 * sin(y * .26)) * cos(y * .22 + x * .04);
      if (band > .21 && band < .49 && pockets > .33 && rand(x, y) < .35) live[i] = 1;
      const center = smooth((hypot((x * 2 - w / 2) / 78, (y * 2 - h * .47) / 38) - 1) * 1.4);
      opacity[i] = center * clamp(min(x, y, columns - x, rows - y) / 13);
    }
  }
  const alive = (cell: number) => Number(live[cell] > 0);
  function advance(generation: number) {
    for (let y = 1; y < rows - 1; y++) {
      for (let x = 1; x < columns - 1; x++) {
        const i = x + y * columns, above = i - columns, below = i + columns;
        const neighbors = alive(i - 1) + alive(i + 1)
          + alive(above - 1) + alive(above) + alive(above + 1)
          + alive(below - 1) + alive(below) + alive(below + 1);
        next[i] = neighbors === 3 || (live[i] && neighbors === 2) ? min(live[i] + 1, 10) : 0;
        afterglow[i] = next[i] ? 3 : max(0, afterglow[i] - 1);
      }
    }
    [live, next] = [next, live];
    // Occasionally seed a small glider so a settled colony can wake up.
    if (generation % 14 === 0 && columns >= 10 && rows >= 10) {
      const x = floor(columns * (generation % 28 === 0 ? .75 : .22));
      const y = floor(rows * (.3 + .34 * rand(generation, 33)));
      for (const step of [-columns, -columns + 1, -1, 0, columns]) live[y * columns + x + step] = 1;
    }
  }

  let previous: number | undefined;
  return (seconds: number) => {
    const generation = floor(seconds * 3);
    if (generation === previous) return;
    for (let g = previous ?? generation - 3; g < generation; g++) advance(g);
    previous = generation;
    ctx.clearRect(0, 0, w, h);
    for (let i = 0; i < live.length; i++) {
      const age = live[i];
      if (!age && !afterglow[i]) continue;
      ctx.globalAlpha = opacity[i] * (age ? .59 : afterglow[i] * .12);
      ctx.fillStyle = tones[age];
      const size = age ? 1.6 : 1;
      ctx.fillRect(i % columns * 2, floor(i / columns) * 2, size, size);
    }
    ctx.globalAlpha = 1;
  };
}
