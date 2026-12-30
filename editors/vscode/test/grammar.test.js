// Tests the grammar with the libraries that VS Code itself uses (vscode-textmate and
// vscode-oniguruma, from the VS Code app), against the listed cases and the token
// snapshots of the samples. `--update` rewrites the snapshots.

"use strict";

const fs = require("fs");
const path = require("path");
const { Suite, assert } = require("./lib/harness");
const tm = require("./lib/textmate");
const { cases } = require("./grammar/cases");

const ROOT = path.join(__dirname, "..");
const GRAMMAR = path.join(ROOT, "syntaxes/zex.tmLanguage.json");
const SAMPLES = path.join(__dirname, "grammar/samples");
const SNAPS = path.join(__dirname, "grammar/snapshots");

function flat(lines) {
  const all = [];
  lines.forEach((toks, i) => toks.forEach(([text, scopes]) => all.push({ line: i + 1, text, scopes })));
  return all;
}

function has(tok, prefix) {
  return tok.scopes.some((s) => s.split(" ").some((p) => p === prefix || p.startsWith(prefix + ".")) || s.startsWith(prefix));
}

function find(all, key) {
  const [text, nth] = key.split(/#(?=\d+$)/);
  const n = Number(nth || 1);
  const hits = all.filter((t) => t.text.trim() === text);
  return hits[n - 1];
}

function show(all) {
  return all.filter((t) => t.text.trim()).map((t) => `  ${t.line} ${JSON.stringify(t.text)} ${t.scopes.join(" ")}`).join("\n");
}

function snapshot(lines) {
  const out = [];
  lines.forEach((toks, i) => {
    let col = 0;
    for (const [text, scopes] of toks) {
      if (text.trim()) out.push(`${i + 1}:${col} ${JSON.stringify(text)} ${scopes.join(" ")}`);
      col += text.length;
    }
  });
  return out.join("\n") + "\n";
}

module.exports = async function (update) {
  const s = new Suite("grammar");
  let g;
  let textmate;
  try {
    const loaded = await tm.load();
    textmate = loaded.textmate;
    g = await tm.grammar(GRAMMAR);
    s.version = loaded.version;
  } catch (e) {
    s.test("load vscode-textmate from the VS Code app", () => {
      throw e;
    });
    return s;
  }
  const run = (src) => tm.tokenize(g, src, textmate);

  s.test("the grammar is JSON with the scope name of package.json", () => {
    const pkg = JSON.parse(fs.readFileSync(path.join(ROOT, "package.json")));
    const gr = JSON.parse(fs.readFileSync(GRAMMAR));
    assert.strictEqual(gr.scopeName, pkg.contributes.grammars[0].scopeName);
  });

  for (const c of cases) {
    s.test(c.name, () => {
      const lines = run(c.src);
      const all = flat(lines);
      if (c.all) {
        const [text, re] = c.all;
        const t = find(all, text);
        assert.ok(t, `no token ${text}\n${show(all)}`);
        assert.ok(t.scopes.some((x) => re.test(x)), `${text}: ${t.scopes.join(" ")}`);
      }
      for (const [key, want] of c.expect || []) {
        const t = find(all, key);
        assert.ok(t, `no token ${JSON.stringify(key)} in\n${show(all)}`);
        if (want === "") {
          assert.deepStrictEqual(t.scopes, [], `${key} should have no scope\n${show(all)}`);
        } else if (want.startsWith("!")) {
          assert.ok(!has(t, want.slice(1)), `${key} should not be ${want.slice(1)}: ${t.scopes.join(" ")}\n${show(all)}`);
        } else {
          assert.ok(has(t, want), `${key} should be ${want}: ${t.scopes.join(" ")}\n${show(all)}`);
        }
      }
      if (c.none) {
        const bad = all.filter((t) => has(t, c.none));
        assert.deepStrictEqual(bad.map((t) => t.text), [], `nothing should be ${c.none}\n${show(all)}`);
      }
      if (c.closed) {
        const last = lines[lines.length - 1];
        const open = last.flatMap(([, sc]) => sc).filter((x) => /string|comment/.test(x));
        assert.deepStrictEqual(open, [], "the last line should be outside of strings and comments");
      }
    });
  }

  // A hostile file must not hang the editor. The patterns for type arguments look
  // ahead, so they must not backtrack over what they have already matched.
  const N = 3000;
  for (const [what, line] of [
    ["opened comparisons", "a<".repeat(N)],
    ["opened maps", `f<${"{a:".repeat(N)}`],
    ["a map with many colons", `f<{${"a:".repeat(N)}=`],
    ["opened parentheses", `f<${"(".repeat(N)}`],
    ["arguments that never close", `f<${"a:b,".repeat(N)}=`],
    ["calls with opened arguments", "f<(g ".repeat(N)],
  ]) {
    s.test(`a hostile line takes little time: ${what}`, () => {
      const t0 = process.cpuUsage().user;
      run(line);
      const ms = (process.cpuUsage().user - t0) / 1000;
      assert.ok(ms < 5000, `${line.length} characters took ${Math.round(ms)} ms`);
    });
  }

  const samples = fs.readdirSync(SAMPLES).filter((f) => f.endsWith(".zex")).sort();
  for (const f of samples) {
    s.test(`sample ${f}`, () => {
      const src = fs.readFileSync(path.join(SAMPLES, f), "utf8");
      const lines = run(src);
      const all = flat(lines);
      // The samples are valid code: no token is invalid, and the file ends outside
      // every string, comment and interpolation.
      const bad = all.filter((t) => has(t, "invalid"));
      assert.deepStrictEqual(bad.map((t) => `${t.line} ${t.text}`), [], "invalid tokens");
      let stack = textmate.INITIAL;
      for (const line of src.split(/\r?\n/)) stack = g.tokenizeLine(line, stack).ruleStack;
      assert.ok(stack.depth <= 1, `the file ends inside a region (depth ${stack.depth})`);
      const snap = snapshot(lines);
      const file = path.join(SNAPS, f.replace(/\.zex$/, ".snap"));
      if (update || !fs.existsSync(file)) {
        fs.mkdirSync(SNAPS, { recursive: true });
        fs.writeFileSync(file, snap);
        if (!update) throw new Error(`no snapshot yet; wrote ${path.relative(ROOT, file)}, check it and run again`);
        return;
      }
      const want = fs.readFileSync(file, "utf8").split("\n");
      const got = snap.split("\n");
      for (let i = 0; i < Math.max(want.length, got.length); i++) {
        if (want[i] !== got[i]) {
          throw new Error(`differs from ${path.relative(ROOT, file)} at token ${i + 1}:\n  want ${want[i]}\n  got  ${got[i]}`);
        }
      }
    });
  }
  return s;
};
