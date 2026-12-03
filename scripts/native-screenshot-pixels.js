'use strict';

function inspectSrgbPng(contents, png, inspect, ...args) {
  return contents.executeJavaScript(`(async () => {
    const bytes = Uint8Array.fromBase64(${JSON.stringify(png.toString('base64'))});
    const image = await createImageBitmap(new Blob([bytes], {type:'image/png'}));
    try {
      const {width, height} = image;
      const canvas = new OffscreenCanvas(width, height);
      const context = canvas.getContext('2d', {colorSpace:'srgb', willReadFrequently:true});
      context.drawImage(image, 0, 0);
      const {data} = context.getImageData(0, 0, width, height);
      return (${inspect.toString()})(data, width, height, ...${JSON.stringify(args)});
    } finally {
      image.close();
    }
  })()`);
}

function browserMarker(pixels, width, height, viewport, expected) {
  function at(x, y) {
    const column = Math.floor(x * width / viewport.width);
    const row = Math.floor(y * height / viewport.height);
    const offset = (row * width + column) * 4;
    return Array.from(pixels.subarray(offset, offset + 4));
  }
  const center = at(700, 370);
  const left = at(670, 370);
  const above = at(700, 340);
  const painted = center[3] === 255 && expected.every((value, i) => value === 255 ? center[i] > 240 : center[i] < 16);
  const surrounded = [left, above].every(pixel => pixel[3] === 255 && pixel.slice(0, 3).every(value => value < 48));
  return {center, left, above, matches: painted && surrounded};
}

module.exports = {inspectSrgbPng, browserMarker};
