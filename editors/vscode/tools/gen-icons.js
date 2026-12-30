#!/usr/bin/env node
// Creates icons/zex.png, the icon of the extension (128×128 RGBA with transparent
// corners), from the logo tools/zex-logo.svg. It draws and encodes the PNG itself and
// needs only the Node modules `fs`, `path` and `zlib`.
//
// The icons for `.zex` files, icons/zex-light.svg and icons/zex-dark.svg, are drawn by
// hand and not written here. To change the logo, replace the SVG files and run
// `node editors/vscode/tools/gen-icons.js`.
// With `--check` it writes nothing and only reports whether icons/zex.png is
// current.
//
// Only simple logos are supported: one <rect> (the square, with corner radius `rx`)
// and one <path> of straight lines (M, L, H, V, Z, absolute or relative). Curves or
// more shapes are an error.

"use strict";

const fs = require("fs");
const path = require("path");
const zlib = require("zlib");

const DIR = path.join(__dirname, "../icons");
const LOGO = path.join(__dirname, "zex-logo.svg");
const SIZE = 128;

function attrs(tag) {
  const out = {};
  for (const m of tag.matchAll(/([\w:-]+)="([^"]*)"/g)) out[m[1]] = m[2];
  return out;
}

/** The points of a closed path of straight lines. */
function points(d) {
  const tokens = d.match(/[MLHVZmlhvz]|-?\d*\.?\d+(?:e-?\d+)?/g) || [];
  if (tokens.join("").length !== d.replace(/[\s,]/g, "").length) throw new Error(`the logo's path has a command that is not M, L, H, V or Z: ${d}`);
  const out = [];
  let x = 0;
  let y = 0;
  let cmd = null;
  let closed = false;
  for (let i = 0; i < tokens.length; ) {
    if (/[A-Za-z]/.test(tokens[i])) cmd = tokens[i++];
    const num = () => {
      const v = Number(tokens[i++]);
      if (!Number.isFinite(v)) throw new Error(`a number is missing in the logo's path: ${d}`);
      return v;
    };
    const rel = cmd === cmd.toLowerCase();
    switch (cmd.toUpperCase()) {
      case "M":
        if (out.length) throw new Error("the logo's path has more than one outline");
      // falls through: after the first pair, M is L
      case "L": {
        const nx = num();
        const ny = num();
        x = rel ? x + nx : nx;
        y = rel ? y + ny : ny;
        if (cmd === "M") cmd = "L";
        if (cmd === "m") cmd = "l";
        break;
      }
      case "H":
        x = rel ? x + num() : num();
        break;
      case "V":
        y = rel ? y + num() : num();
        break;
      case "Z":
        closed = true;
        if (i < tokens.length) throw new Error("the logo's path goes on after Z");
        continue;
      default:
        throw new Error(`the logo's path has ${cmd}`);
    }
    out.push([x, y]);
  }
  if (!closed || out.length < 3) throw new Error("the logo's path is not a closed outline");
  return out;
}

/** Reads the rounded square and the mark from the SVG of the logo. */
function readLogo(text) {
  const tags = [...text.matchAll(/<\s*([A-Za-z]+)([^>]*)>/g)];
  const names = tags.map((m) => m[1]);
  if (names.join(" ") !== "svg rect path") throw new Error(`the logo should be <svg><rect/><path/></svg>, not ${names.join(" ")}`);
  const svg = attrs(tags[0][2]);
  const box = svg.viewBox.split(/[\s,]+/).map(Number);
  if (box[0] !== 0 || box[1] !== 0 || box[2] !== box[3]) throw new Error(`the logo's viewBox should be a square from 0 0: ${svg.viewBox}`);
  const rect = attrs(tags[1][2]);
  const p = attrs(tags[2][2]);
  for (const c of [rect.fill, p.fill]) if (!/^#[0-9A-Fa-f]{6}$/.test(c || "")) throw new Error(`a colour of the logo is not #RRGGBB: ${c}`);
  return {
    box: box[2],
    tile: { x: Number(rect.x || 0), y: Number(rect.y || 0), w: Number(rect.width), h: Number(rect.height), r: Number(rect.rx || 0), fill: rect.fill },
    mark: { points: points(p.d), fill: p.fill, d: p.d },
  };
}

function rgb(hex) {
  return [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16));
}

/** Whether a point is inside the polygon, by the even-odd rule. */
function inside(pts, x, y) {
  let hit = false;
  for (let i = 0, j = pts.length - 1; i < pts.length; j = i++) {
    const [xi, yi] = pts[i];
    const [xj, yj] = pts[j];
    if (yi > y !== yj > y && x < ((xj - xi) * (y - yi)) / (yj - yi) + xi) hit = !hit;
  }
  return hit;
}

function inRoundedRect(t, x, y) {
  if (x < t.x || y < t.y || x > t.x + t.w || y > t.y + t.h) return false;
  const r = Math.min(t.r, t.w / 2, t.h / 2);
  const cx = Math.min(Math.max(x, t.x + r), t.x + t.w - r);
  const cy = Math.min(Math.max(y, t.y + r), t.y + t.h - r);
  return (x - cx) ** 2 + (y - cy) ** 2 <= r * r;
}

/** RGBA pixels of the PNG, with 4×4 samples per pixel for smooth edges. */
function pixels(logo) {
  const k = logo.box / SIZE; // from a pixel to a unit of the logo
  const tile = rgb(logo.tile.fill);
  const mark = rgb(logo.mark.fill);
  const out = Buffer.alloc(SIZE * SIZE * 4);
  const N = 4;
  for (let py = 0; py < SIZE; py++) {
    for (let px = 0; px < SIZE; px++) {
      let bg = 0;
      let fg = 0;
      for (let sy = 0; sy < N; sy++) {
        for (let sx = 0; sx < N; sx++) {
          const x = (px + (sx + 0.5) / N) * k;
          const y = (py + (sy + 0.5) / N) * k;
          // The mark is visible only on the square, so skip samples outside it.
          if (!inRoundedRect(logo.tile, x, y)) continue;
          bg++;
          if (inside(logo.mark.points, x, y)) fg++;
        }
      }
      const o = (py * SIZE + px) * 4;
      if (!bg) continue;
      const f = fg / bg;
      for (let c = 0; c < 3; c++) out[o + c] = Math.round(tile[c] * (1 - f) + mark[c] * f);
      out[o + 3] = Math.round((bg / (N * N)) * 255);
    }
  }
  return out;
}

const CRC = new Uint32Array(256).map((_, n) => {
  let c = n;
  for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
  return c >>> 0;
});

function crc32(buf) {
  let c = 0xffffffff;
  for (const b of buf) c = CRC[(c ^ b) & 0xff] ^ (c >>> 8);
  return (c ^ 0xffffffff) >>> 0;
}

function chunk(type, data) {
  const head = Buffer.alloc(8);
  head.writeUInt32BE(data.length, 0);
  head.write(type, 4, "ascii");
  const crc = Buffer.alloc(4);
  crc.writeUInt32BE(crc32(Buffer.concat([head.subarray(4), data])), 0);
  return Buffer.concat([head, data, crc]);
}

function png(rgba) {
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(SIZE, 0);
  ihdr.writeUInt32BE(SIZE, 4);
  ihdr[8] = 8; // bits per sample
  ihdr[9] = 6; // RGBA
  // compression 0, filter 0, no interlace
  const stride = 1 + SIZE * 4;
  const rows = Buffer.alloc(SIZE * stride);
  for (let y = 0; y < SIZE; y++) {
    rows[y * stride] = 0; // filter: none
    rgba.copy(rows, y * stride + 1, y * SIZE * 4, (y + 1) * SIZE * 4);
  }
  return Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    chunk("IHDR", ihdr),
    chunk("IDAT", zlib.deflateSync(rows, { level: 9 })),
    chunk("IEND", Buffer.alloc(0)),
  ]);
}

/** The chunks of a PNG with their data, and the pixels uncompressed. */
function content(buf) {
  const out = [];
  for (let at = 8; at < buf.length; ) {
    const end = at + 8 + buf.readUInt32BE(at);
    const type = buf.toString("latin1", at + 4, at + 8);
    const data = buf.subarray(at + 8, end);
    out.push(type, (type === "IDAT" ? zlib.inflateSync(data) : data).toString("latin1"));
    at = end + 4;
  }
  return out;
}

/** Whether two PNGs show the same picture. The compressed bytes depend on the version of Node. */
function same(a, b) {
  try {
    return JSON.stringify(content(a)) === JSON.stringify(content(b));
  } catch {
    return false; // not a PNG, or one that is cut off
  }
}

/** Creates icons/zex.png from the logo. */
function generate(text = fs.readFileSync(LOGO, "utf8")) {
  return png(pixels(readLogo(text)));
}

if (require.main === module) {
  const file = path.join(DIR, "zex.png");
  const buf = generate();
  if (process.argv.includes("--check")) {
    if (!fs.existsSync(file) || !same(fs.readFileSync(file), buf)) {
      console.error("icons/zex.png is not current; run node editors/vscode/tools/gen-icons.js");
      process.exit(1);
    }
    console.log("icons/zex.png is current");
  } else {
    fs.mkdirSync(DIR, { recursive: true });
    fs.writeFileSync(file, buf);
    console.log("wrote icons/zex.png");
  }
}

module.exports = { generate, same, readLogo, points, inside, SIZE, DIR, LOGO };
