// Optional artwork build (Node >= 22). The Rust client ships the resulting ICO.
// Run from any directory with node clients/windows/packaging/render-mark.mjs.
import { writeFileSync } from 'node:fs';
import { deflateSync, crc32 } from 'node:zlib';
const dest = p => new URL('../' + p, import.meta.url);
const sizes = [16, 20, 24, 28, 32, 36, 40, 44, 48, 50, 56, 60, 64, 70, 72, 80, 96, 100, 120, 128, 160, 192, 256];
// A single W. silhouette, individually sampled for each Windows scale.
const glyph = [[8,29],[21,29],[28,56],[35,34],[45,34],[52,56],[61,25],[75,20],[59,75],[46,75],[40,55],[34,75],[21,75]];
const red = [250, 22, 34], black = [9, 9, 10], paper = [250, 250, 250];

function pixel(x, y) {
  if ((x-80)**2 + (y-67)**2 <= 8.5**2) return 2;
  const dx = Math.max(0, Math.abs(x - 50) - 25);
  const dy = Math.max(0, Math.abs(y - 50) - 25);
  if (dx * dx + dy * dy > 625) return -1;
  let inside = false;
  for (let i = 0, j = glyph.length - 1; i < glyph.length; j = i++) {
    const [a, b] = glyph[i], [c, d] = glyph[j];
    if ((b > y) !== (d > y) && x < a + (y - b) * (c - a) / (d - b)) inside = !inside;
  }
  return inside ? 1 : 0;
}

function u32(value) {
  const buf = Buffer.alloc(4);
  buf.writeUInt32BE(value);
  return buf;
}

function chunk(type, data) {
  const payload = Buffer.concat([Buffer.from(type), data]);
  return Buffer.concat([u32(data.length), payload, u32(crc32(payload))]);
}

function frame(size, fg, dot) {
  // Sample the vector independently at every target size. No raster scaling.
  const samples = size <= 48 ? 16 : 8;
  const step = 100 / size;
  const rgba = Buffer.alloc(size * (4 * size + 1));
  let offset = 0;
  for (let y = 0; y < size; y++) {
    offset++; // PNG filter None
    for (let x = 0; x < size; x++) {
      let ink = 0, spot = 0, cover = 0;
      for (let v = 0; v < samples; v++) for (let u = 0; u < samples; u++) {
        const color = pixel((x + (u + 0.5) / samples) * step, (y + (v + 0.5) / samples) * step);
        if (color >= 0) cover++;
        if (color === 1) ink++;
        if (color === 2) spot++;
      }
      const base = cover - ink - spot;
      for (let k = 0; k < 3; k++) {
        rgba[offset++] = Math.round((paper[k] * base + fg[k] * ink + dot[k] * spot) / (cover || 1));
      }
      rgba[offset++] = Math.round(255 * cover / (samples * samples));
    }
  }
  return Buffer.concat([
    Buffer.from('89504e470d0a1a0a', 'hex'),
    chunk('IHDR', Buffer.concat([u32(size), u32(size), Buffer.from([8, 6, 0, 0, 0])])),
    chunk('IDAT', deflateSync(rgba, {level:9})),
    chunk('IEND', Buffer.alloc(0))
  ]);
}

function render(fg, dot) {
  const header = Buffer.alloc(6 + sizes.length * 16);
  header.writeUInt16LE(1, 2);
  header.writeUInt16LE(sizes.length, 4);
  let offset = header.length;
  const images = sizes.map((size, i) => {
    const data = frame(size, fg, dot), pos = 6 + i * 16;
    header[pos] = header[pos + 1] = size % 256;
    header.writeUInt16LE(1, pos + 4);
    header.writeUInt16LE(32, pos + 6);
    header.writeUInt32LE(data.length, pos + 8);
    header.writeUInt32LE(offset, pos + 12);
    offset += data.length;
    return data;
  });
  return Buffer.concat([header, ...images]);
}
const normal = render(black, red);
const live = render(red, black);
writeFileSync(dest('src/windive/windive.ico'),normal);
writeFileSync(dest('desktop/windive.ico'),normal);
writeFileSync(dest('src/windive/live.ico'),live);
const svg = '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100">\n' +
  '  <rect width="100" height="100" rx="25" fill="#fafafa"/>\n' +
  '  <polygon points="' + glyph.join(' ') + '" fill="#09090a"/>\n' +
  '  <circle cx="80" cy="67" r="8.5" fill="#fa1622"/>\n</svg>\n';
writeFileSync(dest('src/windive/mark.svg'),svg);
