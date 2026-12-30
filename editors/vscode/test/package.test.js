// Tests the extension as a package: it uses no npm packages, every file it names exists,
// the snippets are valid, and pack.sh builds a .vsix with the same layout as vsce.

"use strict";

const fs = require("fs");
const os = require("os");
const path = require("path");
const zlib = require("zlib");
const { execFileSync } = require("child_process");
const { builtinModules } = require("module");
const { Suite, assert } = require("./lib/harness");
const fake = require("./lib/fake-vscode");

const ROOT = path.join(__dirname, "..");
const pkg = JSON.parse(fs.readFileSync(path.join(ROOT, "package.json"), "utf8"));
/** A .vsix built by vsce to compare with. Optional. */
const REFERENCE = process.env.ZEX_REFERENCE_VSIX;

function requires(file) {
  const text = fs.readFileSync(file, "utf8");
  return [...text.matchAll(/require\(\s*["']([^"']+)["']\s*\)/g)].map((m) => m[1]);
}

const ICONS = ["icons/zex-dark.svg", "icons/zex-light.svg", "icons/zex.png"];

/** Reads a PNG independently of the code that writes it: chunks, CRCs, IHDR, IDAT. */
function readPng(buf) {
  assert.ok(buf.subarray(0, 8).equals(Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a])), "the PNG signature");
  const chunks = [];
  let at = 8;
  while (at < buf.length) {
    const len = buf.readUInt32BE(at);
    const type = buf.toString("ascii", at + 4, at + 8);
    const data = buf.subarray(at + 8, at + 8 + len);
    assert.strictEqual(buf.readUInt32BE(at + 8 + len), zlib.crc32(buf.subarray(at + 4, at + 8 + len)), `the CRC of ${type}`);
    chunks.push({ type, data });
    at += 12 + len;
  }
  assert.strictEqual(at, buf.length, "nothing after the last chunk");
  assert.deepStrictEqual([chunks[0].type, chunks[chunks.length - 1].type], ["IHDR", "IEND"]);
  const h = chunks[0].data;
  const ihdr = { width: h.readUInt32BE(0), height: h.readUInt32BE(4), depth: h[8], colour: h[9], compression: h[10], filter: h[11], interlace: h[12] };
  const raw = zlib.inflateSync(Buffer.concat(chunks.filter((c) => c.type === "IDAT").map((c) => c.data)));
  return { ihdr, raw, types: chunks.map((c) => c.type) };
}

function unzipList(file) {
  return execFileSync("/usr/bin/unzip", ["-Z1", file], { encoding: "utf8" }).split("\n").filter(Boolean);
}

module.exports = function () {
  const s = new Suite("package");
  let packed = null;
  let outDir = null;
  s.after = async () => {
    if (outDir) fs.rmSync(outDir, { recursive: true, force: true });
  };

  s.test("no npm: no dependencies, no scripts that install", () => {
    for (const k of ["dependencies", "devDependencies", "optionalDependencies", "peerDependencies", "bundledDependencies"]) {
      assert.strictEqual(pkg[k], undefined, k);
    }
    assert.ok(!fs.existsSync(path.join(ROOT, "node_modules")), "a node_modules directory");
    assert.ok(!fs.existsSync(path.join(ROOT, "package-lock.json")));
  });

  s.test("the code requires only vscode, Node's own modules and its own files", () => {
    const files = ["extension.js", ...fs.readdirSync(path.join(ROOT, "src")).map((f) => `src/${f}`)];
    for (const f of files) {
      for (const r of requires(path.join(ROOT, f))) {
        const ok = r === "vscode" || builtinModules.includes(r.replace(/^node:/, "")) || r.startsWith(".");
        assert.ok(ok, `${f} requires ${r}`);
        if (r.startsWith(".")) {
          const target = require.resolve(path.join(ROOT, path.dirname(f), r));
          assert.ok(target.startsWith(ROOT) && !target.includes(`${path.sep}test${path.sep}`), `${f} requires ${r} outside of the package`);
        }
      }
    }
  });

  s.test("every file that package.json names is there, and is JSON where it should be", () => {
    assert.ok(fs.existsSync(path.join(ROOT, pkg.main)));
    const c = pkg.contributes;
    for (const p of [...c.languages.map((l) => l.configuration), ...c.grammars.map((g) => g.path), ...c.snippets.map((x) => x.path)]) {
      JSON.parse(fs.readFileSync(path.join(ROOT, p), "utf8"));
    }
    assert.deepStrictEqual(pkg.activationEvents, ["onLanguage:zex", "workspaceContains:**/zex.toml"]);
    const cmds = c.commands.map((x) => x.command).sort();
    const text = fs.readFileSync(path.join(ROOT, "extension.js"), "utf8");
    for (const cmd of cmds) assert.ok(text.includes(`"${cmd}"`), `${cmd} is not registered`);
  });

  s.test("the icons: of files (two SVGs of the logo) and of the extension (a PNG made from the logo)", () => {
    const lang = pkg.contributes.languages.find((l) => l.id === "zex");
    assert.deepStrictEqual(lang.icon, { light: "./icons/zex-light.svg", dark: "./icons/zex-dark.svg" });
    assert.strictEqual(pkg.icon, "icons/zex.png");
    assert.deepStrictEqual(fs.readdirSync(path.join(ROOT, "icons")).sort(), ["zex-dark.svg", "zex-light.svg", "zex.png"]);
    const { generate, same } = require("../tools/gen-icons");
    const [now, made] = [fs.readFileSync(path.join(ROOT, "icons/zex.png")), generate()];
    // Compare the pixels, not the compressed bytes, which depend on the version of Node.
    assert.deepStrictEqual(readPng(now), readPng(made), "icons/zex.png is not current: run node editors/vscode/tools/gen-icons.js");
    assert.ok(same(now, made), "`gen-icons.js --check` says the same");
  });

  s.test("an icon with one other pixel is not current; the same pixels packed otherwise are", () => {
    const { generate, same } = require("../tools/gen-icons");
    const made = generate();
    const { raw } = readPng(made);
    const repack = (rows, level) => {
      const at = made.indexOf("IDAT") - 4;
      const data = zlib.deflateSync(rows, { level });
      const body = Buffer.concat([Buffer.from("IDAT"), data]);
      const [len, crc] = [Buffer.alloc(4), Buffer.alloc(4)];
      len.writeUInt32BE(data.length);
      crc.writeUInt32BE(zlib.crc32(body));
      return Buffer.concat([made.subarray(0, at), len, body, crc, made.subarray(at + 12 + made.readUInt32BE(at))]);
    };
    const other = repack(raw, 1);
    assert.ok(!other.equals(made));
    assert.ok(same(other, made));
    assert.deepStrictEqual(readPng(other), readPng(made));
    const wrong = Buffer.from(raw);
    wrong[64 * (1 + 128 * 4) + 1 + 64 * 4] ^= 1;
    assert.ok(!same(repack(wrong, 9), made));
    for (const bad of [Buffer.alloc(0), Buffer.from("no picture"), made.subarray(0, 100)]) assert.ok(!same(bad, made));
  });

  s.test("the logo is read as it is drawn, and one it cannot draw is refused", () => {
    const { readLogo, points } = require("../tools/gen-icons");
    const logo = readLogo(fs.readFileSync(path.join(ROOT, "tools/zex-logo.svg"), "utf8"));
    assert.strictEqual(logo.box, 64);
    assert.deepStrictEqual(logo.tile, { x: 0, y: 0, w: 64, h: 64, r: 15, fill: "#0D1117" });
    assert.strictEqual(logo.mark.fill, "#3DDC84");
    assert.deepStrictEqual(logo.mark.points, [[16, 12], [50, 12], [36, 30], [45, 30], [27, 43], [50, 43], [50, 52], [14, 52], [30, 34], [21, 34], [33, 21], [16, 21]]);
    assert.deepStrictEqual(points("m1 2h3v4l-1 1z"), [[1, 2], [4, 2], [4, 6], [3, 7]]);
    assert.throws(() => points("M0 0C1 1 2 2 3 3Z"), /not M, L, H, V or Z/);
    assert.throws(() => points("M0 0H4V4"), /not a closed outline/);
    assert.throws(() => points("M0 0H4V4ZM8 8H9V9Z"), /after Z/);
    assert.throws(() => readLogo('<svg viewBox="0 0 64 64"><path fill="#000000" d="M0 0H1V1Z"/></svg>'), /<svg><rect\/><path\/><\/svg>/);
  });

  s.test("the SVGs: only svg, path, rect and g; no text, script, link or style; the shape and colours of the logo", () => {
    const logo = fs.readFileSync(path.join(ROOT, "tools/zex-logo.svg"), "utf8");
    const d = /<path[^>]* d="([^"]+)"/.exec(logo)[1];
    const fillsOf = (text) => [...new Set([...text.matchAll(/fill="([^"]+)"/g)].map((m) => m[1]))];
    for (const [file, fills] of [["icons/zex-dark.svg", ["#3DDC84"]], ["icons/zex-light.svg", ["#12A150"]], ["tools/zex-logo.svg", ["#0D1117", "#3DDC84"]]]) {
      const text = fs.readFileSync(path.join(ROOT, file), "utf8");
      const tags = [...text.matchAll(/<\/?\s*([^\s>/]+)/g)].map((m) => m[1]);
      assert.ok(tags.length > 0, file);
      for (const t of tags) assert.ok(["svg", "path", "rect", "g"].includes(t), `${file}: <${t}>`);
      const attrs = [...text.matchAll(/\s([^\s=<>]+)\s*=/g)].map((m) => m[1]);
      for (const a of attrs) assert.ok(["xmlns", "viewBox", "width", "height", "fill", "d", "x", "y", "rx", "ry", "transform"].includes(a), `${file}: the attribute ${a}`);
      assert.ok(!/href|url\(|script|style|<!|<\?|&/i.test(text), `${file}: a link, a script, a style, an entity or a declaration`);
      assert.ok(text.includes('xmlns="http://www.w3.org/2000/svg"'), file);
      assert.ok(/viewBox="[\d. ]+"/.test(text), file);
      assert.deepStrictEqual(fillsOf(text).sort(), fills, `${file}: flat colours`);
      assert.strictEqual(/<path[^>]* d="([^"]+)"/.exec(text)[1], d, `${file}: the Z of the logo`);
    }
    for (const old of ["#7C5CFF", "#5B3FE0", "#1E1B2E"]) {
      for (const f of ["README.md", "icons/zex-dark.svg", "icons/zex-light.svg", "tools/gen-icons.js"]) {
        assert.ok(!fs.readFileSync(path.join(ROOT, f), "utf8").toUpperCase().includes(old), `${f} still has ${old}`);
      }
    }
  });

  s.test("the icons of files leave a margin round the Z, as those of other languages do", () => {
    const { points } = require("../tools/gen-icons");
    for (const file of ["icons/zex-dark.svg", "icons/zex-light.svg"]) {
      const text = fs.readFileSync(path.join(ROOT, file), "utf8");
      assert.ok(!/<rect/.test(text), `${file}: no square behind the Z`);
      const [bx, by, bw, bh] = /viewBox="([^"]+)"/.exec(text)[1].split(/[\s,]+/).map(Number);
      const pts = points(/<path[^>]* d="([^"]+)"/.exec(text)[1]);
      const xs = pts.map((p) => p[0]);
      const ys = pts.map((p) => p[1]);
      const [x0, x1, y0, y1] = [Math.min(...xs), Math.max(...xs), Math.min(...ys), Math.max(...ys)];
      assert.ok(x0 > bx && y0 > by && x1 < bx + bw && y1 < by + bh, `${file}: the Z is inside the box`);
      // A Z that fills the box looks too big at 16 px, so it takes up about two thirds.
      assert.ok((y1 - y0) / bh <= 0.7 && (x1 - x0) / bw <= 0.7, `${file}: the Z is ${Math.round(((y1 - y0) / bh) * 100)} % of the box`);
      for (const m of [x0 - bx, y0 - by, bx + bw - x1, by + bh - y1]) assert.ok(m >= 0.1 * bw, `${file}: a margin of ${m} of ${bw}`);
    }
  });

  s.test("the PNG: 128×128, 8-bit RGBA, transparent corners, the green Z on the dark square", () => {
    const { ihdr, raw, types } = readPng(fs.readFileSync(path.join(ROOT, "icons/zex.png")));
    assert.deepStrictEqual(ihdr, { width: 128, height: 128, depth: 8, colour: 6, compression: 0, filter: 0, interlace: 0 });
    assert.ok(types.every((t) => ["IHDR", "IDAT", "IEND"].includes(t)), types.join(" "));
    const stride = 1 + 128 * 4;
    assert.strictEqual(raw.length, 128 * stride);
    for (let y = 0; y < 128; y++) assert.strictEqual(raw[y * stride], 0, `the filter of row ${y}`);
    const px = (x, y) => [...raw.subarray(y * stride + 1 + x * 4, y * stride + 1 + x * 4 + 4)];
    // The logo is 64 units wide, so a pixel is half a unit. The corner radius is 15 units.
    for (const [x, y] of [[0, 0], [127, 0], [0, 127], [127, 127], [4, 4], [123, 123]]) assert.strictEqual(px(x, y)[3], 0, `the corner ${x},${y}`);
    const GREEN = [0x3d, 0xdc, 0x84, 255];
    const TILE = [0x0d, 0x11, 0x17, 255];
    assert.deepStrictEqual(px(60, 32), GREEN, "the top bar");
    assert.deepStrictEqual(px(60, 96), GREEN, "the bottom bar");
    assert.deepStrictEqual(px(8, 64), TILE, "the square, left of the Z");
    assert.deepStrictEqual(px(64, 2), TILE, "the square, above the Z");
    assert.deepStrictEqual(px(120, 64), TILE, "the square, right of the Z");
    let alpha = 0;
    for (let y = 0; y < 128; y++) for (let x = 0; x < 128; x++) alpha += px(x, y)[3] === 255 ? 1 : 0;
    // The area of the square minus its rounded corners: 128² − (4 − π)·30².
    const want = 128 * 128 - (4 - Math.PI) * 30 * 30;
    assert.ok(Math.abs(alpha - want) < 200, `opaque pixels: ${alpha}, about ${Math.round(want)}`);
  });

  s.test("the changelog begins with this version", () => {
    const text = fs.readFileSync(path.join(ROOT, "CHANGELOG.md"), "utf8");
    assert.strictEqual(/^## (\S+)/m.exec(text)[1], pkg.version);
  });

  s.test("the snippets: unique prefixes, the ones that were asked for", () => {
    const sn = JSON.parse(fs.readFileSync(path.join(ROOT, "snippets/zex.json"), "utf8"));
    const prefixes = Object.values(sn).map((x) => x.prefix);
    assert.strictEqual(new Set(prefixes).size, prefixes.length);
    for (const p of ["fc", "pfc", "fix", "var", "type", "view", "interface", "match", "loop", "if", "ifelse", "test", "import", "main"]) {
      assert.ok(prefixes.includes(p), p);
    }
    for (const [name, x] of Object.entries(sn)) {
      assert.ok(!/\b(?:fn|let)\b|=>|\) ->|\bList<|\bMap</.test(`${name} ${x.prefix} ${x.description.replace(/ is \w+<.*?>/, "")} ${x.body.join("\n")}`), `${name}: the spelling from before`);
      assert.ok(Array.isArray(x.body) && x.body.length, name);
      assert.ok(typeof x.description === "string", name);
    }
  });

  s.test("pack.sh makes the .vsix with /usr/bin/zip", () => {
    outDir = fs.mkdtempSync(path.join(process.env.ZEX_TEST_TMP || os.tmpdir(), "zex-vsix-"));
    const out = execFileSync("/bin/sh", [path.join(ROOT, "pack.sh"), outDir], { encoding: "utf8" }).trim();
    assert.strictEqual(out, path.join(outDir, `${pkg.name}-${pkg.version}.vsix`));
    packed = out;
    execFileSync("/usr/bin/unzip", ["-tq", packed]);
    assert.deepStrictEqual(fs.readdirSync(outDir), [path.basename(packed)], "the staging directory is removed");
  });

  s.test("the .vsix has the layout of one that vsce made", () => {
    assert.ok(packed, "no .vsix");
    const list = unzipList(packed);
    assert.deepStrictEqual(list.slice(0, 2), ["extension.vsixmanifest", "[Content_Types].xml"]);
    assert.ok(list.slice(2).every((f) => f.startsWith("extension/") && !f.endsWith("/")), list.join("\n"));
    if (REFERENCE) {
      const ref = unzipList(REFERENCE);
      assert.deepStrictEqual(ref.slice(0, 2), list.slice(0, 2), "the first two entries");
      assert.ok(ref.every((f) => !f.endsWith("/")), "vsce makes no directory entries either");
      assert.ok(ref.includes("extension/package.json") && list.includes("extension/package.json"));
    }
    for (const f of ["package.json", "extension.js", "src/client.js", "src/rpc.js", "syntaxes/zex.tmLanguage.json", "snippets/zex.json", "data/stdlib.json", "readme.md", ...ICONS]) {
      assert.ok(list.includes(`extension/${f}`), f);
    }
    assert.ok(!list.some((f) => /\/test\/|\/tools\/|pack\.sh/.test(f)), "tests and tools stay out");
    assert.ok(list.includes("extension/changelog.md"), "the changelog");
    assert.deepStrictEqual(list.filter((f) => f.startsWith("extension/icons/")).sort(), ICONS.map((f) => `extension/${f}`).sort(), "the icons, and no others");
  });

  s.test("the .vsix has the files that pack.sh names, the licence, and no others", () => {
    const named = /^FILES="([^"]+)"/m.exec(fs.readFileSync(path.join(ROOT, "pack.sh"), "utf8"))[1].split(/\s+/);
    assert.deepStrictEqual(unzipList(packed).slice(2).sort(), [...named, "LICENSE.txt"].map((f) => `extension/${/^(README|CHANGELOG)\.md$/.test(f) ? f.toLowerCase() : f}`).sort());
    const licence = execFileSync("/usr/bin/unzip", ["-p", packed, "extension/LICENSE.txt"]);
    assert.ok(licence.equals(fs.readFileSync(path.join(ROOT, "LICENSE"))));
    const top = path.join(ROOT, "../../LICENSE");
    if (fs.existsSync(top)) assert.ok(licence.equals(fs.readFileSync(top)), "LICENSE is the one at the top of the repository");
    assert.ok(/^MIT License/.test(licence.toString()) && pkg.license === "MIT");
  });

  s.test("nothing in the .vsix names this machine, its user, an address or a folder of theirs", () => {
    const names = [os.homedir(), os.userInfo().username, os.hostname(), os.hostname().split(".")[0], path.resolve(ROOT, "../..")].filter((n) => n.length > 3);
    const raw = fs.readFileSync(packed);
    for (const n of names) assert.ok(!raw.includes(n), "a name of this machine in the bytes of the .vsix");
    for (const f of unzipList(packed)) {
      const buf = execFileSync("/usr/bin/unzip", ["-p", packed, f.replace(/[[\]]/g, "\\$&")]);
      const text = buf.toString("latin1");
      for (const n of names) assert.ok(!text.toLowerCase().includes(n.toLowerCase()), `${f} has a name of this machine`);
      const bad = /\/(?:Users|home|private|var\/folders)\/[^\s"`]*|[A-Za-z]:\\Users|[\w.+-]+@[\w-]+\.[a-z]{2,}|zex-work|side-session/i.exec(text);
      assert.ok(!bad, `${f}: ${bad && bad[0]}`);
    }
  });

  s.test("packing again gives the same bytes", () => {
    const again = fs.mkdtempSync(path.join(process.env.ZEX_TEST_TMP || os.tmpdir(), "zex-vsix-"));
    try {
      const out = execFileSync("/bin/sh", [path.join(ROOT, "pack.sh"), again], { encoding: "utf8", env: { ...process.env, TZ: "Asia/Ho_Chi_Minh" } }).trim();
      assert.ok(fs.readFileSync(out).equals(fs.readFileSync(packed)));
    } finally {
      fs.rmSync(again, { recursive: true, force: true });
    }
  });

  s.test("the manifest and the content types agree with package.json and the files", () => {
    const manifest = execFileSync("/usr/bin/unzip", ["-p", packed, "extension.vsixmanifest"], { encoding: "utf8" });
    const id = /<Identity Language="en-US" Id="([^"]+)" Version="([^"]+)" Publisher="([^"]+)" \/>/.exec(manifest);
    assert.deepStrictEqual(id.slice(1), [pkg.name, pkg.version, pkg.publisher]);
    assert.ok(manifest.includes(`<Property Id="Microsoft.VisualStudio.Code.Engine" Value="${pkg.engines.vscode}" />`));
    assert.ok(manifest.includes('Path="extension/package.json"'));
    assert.ok(manifest.includes('<Asset Type="Microsoft.VisualStudio.Services.Content.Details" Path="extension/readme.md"'));
    // The same tags as vsce writes: keywords, `snippet`, and the id, aliases and extensions of the language.
    const lang = pkg.contributes.languages[0];
    const tags = new Set([...pkg.keywords, "snippet", lang.id, ...lang.aliases, ...lang.extensions.map((e) => `__ext_${e.slice(1)}`)]);
    assert.strictEqual(/<Tags>([^<]*)<\/Tags>/.exec(manifest)[1], [...tags].join(","));
    assert.strictEqual(/<Categories>([^<]*)<\/Categories>/.exec(manifest)[1], pkg.categories.join(","));
    assert.strictEqual(/<GalleryFlags>([^<]*)<\/GalleryFlags>/.exec(manifest)[1], pkg.preview ? "Public Preview" : "Public");
    assert.ok(pkg.keywords.length <= 30, "the Marketplace takes at most 30 keywords");
    // Without a repository there must be no links to one in the Marketplace.
    assert.strictEqual(pkg.repository, undefined, "`repository` is set: pack.sh must then write the properties Links.*");
    if (REFERENCE) {
      const ref = execFileSync("/usr/bin/unzip", ["-p", REFERENCE, "extension.vsixmanifest"], { encoding: "utf8" });
      const names = (t) => [...new Set([...t.matchAll(/<([A-Za-z]+)[\s>/]/g)].map((m) => m[1]))].sort();
      assert.deepStrictEqual(names(manifest), names(ref), "the same elements as one of vsce");
      const ids = (t) => [...t.matchAll(/<Property Id="([^"]+)"/g)].map((m) => m[1]).filter((i) => !i.includes(".Links."));
      assert.deepStrictEqual(ids(manifest), ids(ref), "the same properties in the same order, but for the links");
      const root = (t) => /<PackageManifest[^>]*>/.exec(t)[0];
      assert.strictEqual(root(manifest), root(ref));
    }
    assert.ok(manifest.includes("<License>extension/LICENSE.txt</License>"));
    assert.ok(manifest.includes('<Asset Type="Microsoft.VisualStudio.Services.Content.License" Path="extension/LICENSE.txt"'));
    assert.ok(manifest.includes("<Icon>extension/icons/zex.png</Icon>"));
    assert.ok(manifest.includes('<Asset Type="Microsoft.VisualStudio.Services.Content.Changelog" Path="extension/changelog.md"'));
    assert.ok(manifest.includes('<Asset Type="Microsoft.VisualStudio.Services.Icons.Default" Path="extension/icons/zex.png"'));
    // Every opened element is closed.
    const open = [...manifest.matchAll(/<([A-Za-z]+)[^>]*?(\/?)>/g)].filter((m) => !m[2]).map((m) => m[1]);
    const close = [...manifest.matchAll(/<\/([A-Za-z]+)>/g)].map((m) => m[1]);
    assert.deepStrictEqual(open.sort(), close.sort());
    const types = execFileSync("/usr/bin/unzip", ["-p", packed, "\\[Content_Types\\].xml"], { encoding: "utf8" });
    const exts = new Set([...types.matchAll(/Extension="([^"]+)"/g)].map((m) => m[1]));
    // Like vsce, the content types do not list their own file.
    for (const f of unzipList(packed).slice(2)) assert.ok(exts.has(path.extname(f)), `no content type for ${f}`);
    assert.ok(exts.has(".vsixmanifest"));
    assert.ok(types.includes('<Default Extension=".svg" ContentType="image/svg+xml"/>'), types);
    assert.ok(types.includes('<Default Extension=".png" ContentType="image/png"/>'), types);
    for (const f of ICONS) {
      const inPack = execFileSync("/usr/bin/unzip", ["-p", packed, `extension/${f}`]);
      assert.ok(inPack.equals(fs.readFileSync(path.join(ROOT, f))), `extension/${f}`);
    }
    const inside = execFileSync("/usr/bin/unzip", ["-p", packed, "extension/package.json"], { encoding: "utf8" });
    assert.strictEqual(inside, fs.readFileSync(path.join(ROOT, "package.json"), "utf8"));
  });

  s.test("the extension in the .vsix loads and starts (in a folder that is not trusted)", async () => {
    const dir = fs.mkdtempSync(path.join(process.env.ZEX_TEST_TMP || os.tmpdir(), "zex-unpacked-"));
    try {
      execFileSync("/usr/bin/unzip", ["-q", packed, "-d", dir]);
      const vscode = fake.install();
      vscode.workspace.isTrusted = false;
      const main = path.join(dir, "extension", "extension.js");
      const ext = require(main);
      await ext.activate(vscode._context());
      assert.deepStrictEqual(vscode._registry.map((r) => r.kind), ["completion"]);
      const items = vscode._provider("completion").provideCompletionItems(new fake.TextDocument("/w/a.zex", "import std."), new vscode.Position(0, 11));
      assert.ok(items.some((i) => i.label === "std.io"));
      await ext.deactivate();
      for (const k of Object.keys(require.cache)) if (k.startsWith(dir)) delete require.cache[k];
    } finally {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });

  return s;
};
