// Loads `vscode-textmate` and `vscode-oniguruma` from the installed VS Code, so that
// the tests need no download. They are inside `node_modules.asar`, which plain
// Node cannot read, so this file has a small reader for it: a JSON header, then
// the files one after another. Nothing is written.

"use strict";

const fs = require("fs");
const path = require("path");
const Module = require("module");

const APP =
  process.env.ZEX_VSCODE_APP || "/Applications/Visual Studio Code.app";
const RES = path.join(APP, "Contents/Resources/app");

function readAsar(archive) {
  const fd = fs.openSync(archive, "r");
  try {
    const head = Buffer.alloc(16);
    fs.readSync(fd, head, 0, 16, 0);
    // Two pickles. The first holds the size of the second, which holds
    // its payload size, the length of the JSON string, and the string.
    const headerSize = head.readUInt32LE(4);
    const jsonSize = head.readUInt32LE(12);
    if (jsonSize > 64 << 20) throw new Error("asar header too large");
    const json = Buffer.alloc(jsonSize);
    fs.readSync(fd, json, 0, jsonSize, 16);
    const header = JSON.parse(json.toString("utf8"));
    const base = 8 + headerSize;
    return {
      read(file) {
        let node = header;
        for (const part of file.split("/")) {
          node = node.files && node.files[part];
          if (!node) throw new Error(`${file} is not in ${archive}`);
        }
        if (node.unpacked) {
          return fs.readFileSync(path.join(archive + ".unpacked", file));
        }
        const buf = Buffer.alloc(node.size);
        const fd2 = fs.openSync(archive, "r");
        try {
          fs.readSync(fd2, buf, 0, node.size, base + Number(node.offset));
        } finally {
          fs.closeSync(fd2);
        }
        return buf;
      },
    };
  } finally {
    fs.closeSync(fd);
  }
}

function loadModule(source, filename) {
  const m = new Module(filename, null);
  m.filename = filename;
  m.paths = [];
  m._compile(source, filename);
  return m.exports;
}

let cached;

/** Returns `{ textmate, oniguruma, version }`. Throws if VS Code is not found. */
async function load() {
  if (cached) return cached;
  const asar = path.join(RES, "node_modules.asar");
  if (!fs.existsSync(asar)) {
    throw new Error(`no ${asar}: set ZEX_VSCODE_APP to the VS Code app`);
  }
  const a = readAsar(asar);
  const version = JSON.parse(fs.readFileSync(path.join(RES, "package.json"))).version;
  const oniguruma = loadModule(
    a.read("vscode-oniguruma/release/main.js").toString("utf8"),
    path.join(asar, "vscode-oniguruma/release/main.js"),
  );
  const textmate = loadModule(
    a.read("vscode-textmate/release/main.js").toString("utf8"),
    path.join(asar, "vscode-textmate/release/main.js"),
  );
  const wasm = a.read("vscode-oniguruma/release/onig.wasm");
  await oniguruma.loadWASM(wasm.buffer.slice(wasm.byteOffset, wasm.byteOffset + wasm.byteLength));
  const tm = (pkg) => JSON.parse(a.read(`${pkg}/package.json`)).version;
  cached = {
    textmate,
    oniguruma,
    version: `VS Code ${version}, vscode-textmate ${tm("vscode-textmate")}, vscode-oniguruma ${tm("vscode-oniguruma")}`,
  };
  return cached;
}

/** Loads the grammar `source.zex` from a file, ready to tokenize. */
async function grammar(file) {
  const { textmate, oniguruma } = await load();
  const registry = new textmate.Registry({
    onigLib: Promise.resolve({
      createOnigScanner: (p) => new oniguruma.OnigScanner(p),
      createOnigString: (s) => new oniguruma.OnigString(s),
    }),
    loadGrammar: async (scope) => {
      if (scope !== "source.zex") return null;
      return textmate.parseRawGrammar(fs.readFileSync(file, "utf8"), file);
    },
  });
  return registry.loadGrammar("source.zex");
}

/** The tokens of each line as `[text, scopes]`, without the root scope. */
function tokenize(g, text, textmate) {
  let stack = textmate.INITIAL;
  const out = [];
  for (const line of text.split(/\r?\n/)) {
    const r = g.tokenizeLine(line, stack, 5000);
    if (r.stoppedEarly) throw new Error(`tokenizing stopped early on: ${line}`);
    const toks = r.tokens.map((t) => [
      line.slice(t.startIndex, t.endIndex),
      t.scopes.slice(1),
    ]);
    out.push(toks);
    stack = r.ruleStack;
  }
  return out;
}

module.exports = { load, grammar, tokenize, readAsar };
