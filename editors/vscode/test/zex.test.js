// Tests the client with a real `zex lsp`, through the providers that it registers in the
// fake `vscode` of lib/fake-vscode.js, and checks every snippet with `zex check`.
//
// ZEX_BIN is the `zex` to test; the default is target/debug/zex in the repository.
// ZEX_LSP_BIN can name another one for `zex lsp`. If that one is an old version that
// knows only the spelling `fn`, `let` and `-> T`, the test programs are translated for
// it (`spell`).
// If ZEX_LIM is set, every `zex` that a test runs goes through that Perl script, which
// limits time and memory: `<seconds> <command…>`.

"use strict";

const childProcess = require("child_process");
const fs = require("fs");
const os = require("os");
const path = require("path");
const { Suite, assert, until } = require("./lib/harness");
const fake = require("./lib/fake-vscode");

const ZEX = process.env.ZEX_BIN || path.join(__dirname, "../../../target/debug/zex");
const ZEX_LSP = process.env.ZEX_LSP_BIN || ZEX;
const LIM = process.env.ZEX_LIM;
const hasLim = Boolean(LIM);

/** The command and arguments to run `zex`, with limits if ZEX_LIM is set. */
function capped(seconds, args, zex = ZEX) {
  return hasLim ? ["/usr/bin/perl", [LIM, String(seconds), zex, ...args]] : [zex, args];
}

function run(seconds, args, { zex, ...opts } = {}) {
  const [cmd, argv] = capped(seconds, args, zex);
  const r = childProcess.spawnSync(cmd, argv, { encoding: "utf8", ...opts });
  return { code: r.status, out: (r.stdout || "") + (r.stderr || "") };
}

const MAIN = `type Point {
    x: int
    y: int

    fc norm(self): int { self.x * self.x + self.y * self.y }
}

fc add(a: int, b: int): int {
    a + b
}

fc main() {
    fix p = Point(x: 3, y: 4)
    fix total = add(p.x, 2)
    print(total + p.norm())
}
`;

const BAD = `fc main() {
    fix x: int = "text"
    print(y)
}
`;

const UGLY = `fc  add( a:int,b : int ):int{ a+b }
fc main(){print(add(1,2))}
`;

/** Translates a test program to the old spelling: `fn`, `let` and `-> T`. */
function before(text) {
  return text.replace(/\bfc\b/g, "fn").replace(/\bfix\b/g, "let").replace(/\): ?(\w+)(?=[ \n{]|$)/g, ") -> $1");
}

/** The text of a snippet with the default value for every placeholder. */
function fill(body) {
  let text = body.join("\n").replace(/\t/g, "    ");
  for (let i = 0; i < 20; i++) {
    const next = text.replace(/\$\{\d+:([^${}]*)\}/g, "$1").replace(/\$\{\d+\|([^,|]*)[^}]*\|\}/g, "$1");
    if (next === text) break;
    text = next;
  }
  return text.replace(/\$\d+/g, "");
}

/** Prints what the server returned, for the test report. */
const note = (what, lines) => console.log(`      | ${what}:\n${[].concat(lines).map((l) => `      |   ${String(l).split("\n").join("\n      |   ")}`).join("\n")}`);

const indent = (t) => t.split("\n").map((l) => `    ${l}`).join("\n");
/** Wraps each snippet in a program that `zex check` accepts. */
const AROUND = {
  main: (t) => t,
  "anonymous fc": (t) => `fc main() {\n    fix f = ${t}\n    print(f(1))\n}`,
  "else if": (t) => `fc main() {\n    fix ready = true\n    if false {\n        print(0)\n    } ${t.split("\n").join("\n    ")}\n}`,
};
const STATEMENTS = ["match", "loop", "loop in", "loop while", "if", "if else", "fix", "fix else", "list", "map", "var", "defer"];
/** Puts the condition in parentheses, which are allowed but never needed. */
const CONDITIONS = ["match", "loop while", "if", "if else", "else if"];
const inParens = (t) => t.replace(/^((?:else )?(?:if|loop|match)) ([^{]+) \{/, "$1 ($2) {");
function around(name, t) {
  if (AROUND[name]) return AROUND[name](t);
  if (STATEMENTS.includes(name)) {
    return `fc main() {\n    fix value = 0\n    fix items = [1, 2, 3]\n    var n = 3\n    fix ready = true\n${indent(t)}\n    print(value + n)\n    print(items.len())\n    print(ready)\n}`;
  }
  return `${t}\n\nfc main() {}`;
}

module.exports = function () {
  const s = new Suite("zex");
  if (!fs.existsSync(ZEX)) {
    s.test("a real zex", () => {}, { skip: `no ${ZEX}; set ZEX_BIN` });
    return s;
  }
  // Open the folder through a symbolic link on every system. On macOS the temporary
  // folder is behind a link anyway.
  const top = fs.mkdtempSync(path.join(process.env.ZEX_TEST_TMP || os.tmpdir(), "zex-lsp-"));
  const dir = path.join(top, "link");
  fs.mkdirSync(path.join(top, "real"));
  fs.symlinkSync("real", dir);
  // Keep the tests away from the user's own ZEX_HOME.
  if (!process.env.ZEX_HOME) process.env.ZEX_HOME = path.join(dir, "home");
  const probe = path.join(dir, "probe.zex");
  fs.writeFileSync(probe, "fc main() {}\n");
  const knows = (zex) => run(60, ["check", probe], { zex, cwd: dir }).code === 0;
  const isNew = knows(ZEX);
  const lspIsNew = ZEX_LSP === ZEX ? isNew : knows(ZEX_LSP);
  const hasLsp = /^ *zex lsp\b/m.test(run(20, ["--help"], { zex: ZEX_LSP }).out);
  const spell = (text) => (lspIsNew ? text : before(text));
  s.version = `${run(20, ["--version"]).out.trim()} at ${ZEX}${hasLim ? ", under ZEX_LIM" : ""}; zex lsp: ${hasLsp ? `${ZEX_LSP}, ${lspIsNew ? "this spelling" : "the spelling from before"}` : "none"}`;
  const vscode = fake.install();
  const { ZexClient } = require("../src/client");
  const spawned = [];
  const client = new ZexClient({
    command: ZEX_LSP,
    output: vscode.window.createOutputChannel("Zex"),
    version: "test",
    spawn: (cmd, args, o) => {
      const [c, a] = capped(600, args, ZEX_LSP);
      const p = childProcess.spawn(c, a, o);
      spawned.push(p);
      return p;
    },
  });
  vscode.workspace.workspaceFolders = [{ uri: vscode.Uri.file(dir), name: "w", index: 0 }];
  s.after = async () => {
    await client.dispose().catch(() => {});
    fs.rmSync(top, { recursive: true, force: true });
  };
  const write = (name, text) => {
    fs.writeFileSync(path.join(dir, name), text);
    return new fake.TextDocument(path.join(dir, name), text);
  };
  const main = write("main.zex", spell(MAIN));
  const bad = write("bad.zex", spell(BAD));
  const ugly = write("ugly.zex", spell(UGLY));
  const tok = () => new fake.CancellationTokenSource().token;
  const P = (l, c) => new vscode.Position(l, c);
  const diags = (doc) => vscode._diagnostics.get(doc.uri.toString());
  const isError = (d) => d.severity === vscode.DiagnosticSeverity.Error;
  /** Asks again until the server has checked the file and returns a result. */
  const ask = (f, what) => until(async () => (await f()) || null, what, 60000);

  const lsp = (name, f, opts = {}) => s.test(name, f, hasLsp ? opts : { skip: `${ZEX_LSP} has no \`zex lsp\`; set ZEX_LSP_BIN` });
  lsp("starts, and joins what the server says it can do", async () => {
    await client.start();
    const { names } = require("../src/features");
    const got = names(client.capabilities);
    s.features = got;
    assert.deepStrictEqual(got, ["completion", "hover", "signatureHelp", "definition", "references", "documentSymbol", "formatting", "rename+prepare", "inlayHint", "diagnostics"]);
    assert.deepStrictEqual(client.capabilities.textDocumentSync, { openClose: true, change: 2, save: true });
    assert.strictEqual(client.capabilities.positionEncoding, "utf-16");
  }, { timeout: 30000 });

  lsp("a file without errors gets no error", async () => {
    vscode._open(main);
    await until(() => diags(main), "diagnostics of main.zex", 60000);
    assert.deepStrictEqual(diags(main).filter(isError).map((d) => d.message), []);
  }, { timeout: 70000 });

  lsp("a file with errors gets them, where they are", async () => {
    vscode._open(bad);
    const list = await until(() => diags(bad) && diags(bad).length && diags(bad), "diagnostics of bad.zex", 60000);
    s.badDiagnostics = list.map((d) => `${d.range.start.line + 1}:${d.range.start.character + 1} ${d.code || ""} ${d.message}`);
    note("diagnostics of bad.zex", s.badDiagnostics);
    const errors = list.filter(isError);
    assert.ok(errors.length >= 2, s.badDiagnostics.join("\n"));
    assert.ok(errors.some((d) => d.range.start.line === 1), "the line of `fix x: int = \"text\"`");
    assert.ok(errors.some((d) => d.range.start.line === 2), "the line of `print(y)`");
  }, { timeout: 70000 });

  lsp("hover over a call shows the function", async () => {
    const h = await ask(() => vscode._provider("hover").provideHover(main, P(13, 17), tok()), "hover");
    const text = h.contents.map((c) => c.value).join("\n");
    s.hover = text;
    note("hover over add", text);
    assert.ok(text.includes(spell("fc add(a: int, b: int): int")), text);
    assert.strictEqual(h.contents[0].isTrusted, false);
  }, { timeout: 70000 });

  lsp("definition and references of a function", async () => {
    const defs = await ask(() => vscode._provider("definition").provideDefinition(main, P(13, 17), tok()), "definition");
    // The path must be the one the editor uses. The resolved path would open the file twice.
    assert.strictEqual(defs[0].uri.fsPath, main.uri.fsPath);
    assert.strictEqual(defs[0].range.start.line, 7);
    const refs = await ask(() => vscode._provider("references").provideReferences(main, P(7, 4), { includeDeclaration: true }, tok()), "references");
    assert.deepStrictEqual(refs.map((r) => r.range.start.line).sort((a, b) => a - b), [7, 13]);
    assert.deepStrictEqual([...new Set(refs.map((r) => r.uri.fsPath))], [main.uri.fsPath]);
  }, { timeout: 70000 });

  lsp("symbols and inlay hints", async () => {
    const syms = await ask(() => vscode._provider("documentSymbol").provideDocumentSymbols(main, tok()), "symbols");
    assert.deepStrictEqual(syms.map((x) => x.name), ["Point", "add", "main"]);
    assert.ok(syms[0].children.some((c) => c.name === "norm"));
    const hints = await ask(() => vscode._provider("inlayHint").provideInlayHints(main, new vscode.Range(0, 0, 16, 0), tok()), "hints");
    s.hints = hints.map((h) => `${h.position.line + 1}:${h.position.character + 1} ${h.label}`);
    note("inlay hints", s.hints);
    assert.ok(hints.some((h) => h.position.line === 12 && /Point/.test(h.label)), s.hints.join("\n"));
  }, { timeout: 70000 });

  lsp("after an edit, completion in the middle of an expression", async () => {
    // `add(p.x, 2)` becomes `add(p., 2)`, with the cursor after the dot.
    vscode._edit(main, new vscode.Range(13, 22, 13, 23), "");
    assert.strictEqual(main.lineAt(13).text, spell("    fix total = add(p., 2)"));
    const list = await ask(async () => {
      const c = await vscode._provider("completion").provideCompletionItems(main, P(13, 22), tok(), { triggerKind: 1, triggerCharacter: "." });
      return c && c.items.length && c;
    }, "completion after p.");
    const names = list.items.map((i) => (typeof i.label === "string" ? i.label : i.label.label));
    s.completion = names;
    note("completion after `p.`", names.join(", "));
    for (const n of ["x", "y", "norm"]) assert.ok(names.includes(n), `${n} in ${names.join(", ")}`);
    // Completion of a name: `ad` in place of `add`.
    vscode._edit(main, new vscode.Range(13, 20, 13, 22), "p.x");
    vscode._edit(main, new vscode.Range(13, 16, 13, 19), "ad");
    assert.strictEqual(main.lineAt(13).text, spell("    fix total = ad(p.x, 2)"));
    const more = await ask(async () => {
      const c = await vscode._provider("completion").provideCompletionItems(main, P(13, 18), tok(), { triggerKind: 0 });
      return c && c.items.length && c;
    }, "completion of ad");
    assert.ok(more.items.some((i) => i.label === "add"), more.items.map((i) => i.label).join(", "));
    vscode._edit(main, new vscode.Range(13, 16, 13, 18), "add");
    assert.strictEqual(main.getText(), spell(MAIN));
  }, { timeout: 130000 });

  lsp("built-in types, functions and std modules come from the server too", async () => {
    const doc = write("names.zex", spell("import std.i\n\nfc main() {\n    fix a: i = 1\n    pri\n}\n"));
    vscode._open(doc);
    const labelsAt = async (l, c, what) => {
      const list = await ask(async () => {
        const r = await vscode._provider("completion").provideCompletionItems(doc, P(l, c), tok(), { triggerKind: 0 });
        return r && r.items.length && r;
      }, what);
      return list.items.map((i) => (typeof i.label === "string" ? i.label : i.label.label));
    };
    const types = await labelsAt(3, 12, "types");
    const fns = await labelsAt(4, 7, "functions");
    const mods = await labelsAt(0, 12, "modules");
    note("completion of a type / a value / after import std.", [types.slice(0, 40).join(", "), fns.slice(0, 40).join(", "), mods.join(", ")]);
    for (const t of ["int", "i64", "str", "List", "Duration"]) assert.ok(types.includes(t), `${t} in ${types.join(", ")}`);
    for (const f of ["print", "assert_eq", "panic"]) assert.ok(fns.includes(f), `${f} in ${fns.join(", ")}`);
    // The static module list must match what zex lsp suggests, also for std.http and the like.
    const ours = require("../data/stdlib.json").modules.map((m) => m.name);
    const below = (p) => [...new Set(ours.filter((n) => n.startsWith(`${p}.`)).map((n) => n.slice(p.length + 1).split(".")[0]))].sort();
    assert.deepStrictEqual(below("std"), [...mods].sort());
    let line = "import std.i";
    for (const p of below("std").map((n) => `std.${n}`).filter((n) => below(n).length)) {
      vscode._edit(doc, new vscode.Range(0, 0, 0, line.length), (line = `import ${p}.`));
      assert.deepStrictEqual(below(p), (await labelsAt(0, line.length, p)).sort(), p);
    }
    // The server suggests nothing after `@`, so only the static list helps there.
    vscode._edit(doc, new vscode.Range(4, 4, 4, 7), "@in");
    const at = await vscode._provider("completion").provideCompletionItems(doc, P(4, 7), tok(), { triggerKind: 0 });
    note("the server after `@in`", at ? at.items.map((i) => i.label).join(", ") || "(nothing)" : "(nothing)");
    vscode._close(doc);
  }, { timeout: 130000 });

  lsp("signature help inside a call", async () => {
    const h = await ask(() => vscode._provider("signatureHelp").provideSignatureHelp(main, P(13, 25), tok(), { triggerKind: 2, triggerCharacter: ",", isRetrigger: false }), "signature help");
    note("signature help", `${h.signatures[0].label}, parameter ${h.activeParameter}`);
    assert.ok(/add\(a: int, b: int\)/.test(h.signatures[0].label), h.signatures[0].label);
    assert.strictEqual(h.activeParameter, 1);
  }, { timeout: 70000 });

  lsp("an error typed in shows, and goes when it is fixed", async () => {
    vscode._edit(main, new vscode.Range(14, 10, 14, 15), "totl");
    await until(() => (diags(main) || []).some(isError), "the error of `totl`", 60000);
    const e = diags(main).find(isError);
    note("the error typed in", `${e.range.start.line + 1}:${e.range.start.character + 1} ${e.code || ""} ${e.message}`);
    assert.strictEqual(e.range.start.line, 14);
    vscode._edit(main, new vscode.Range(14, 10, 14, 14), "total");
    assert.strictEqual(main.getText(), spell(MAIN));
    await until(() => !(diags(main) || []).some(isError), "no error", 60000);
  }, { timeout: 130000 });

  lsp("rename a local", async () => {
    const r = await ask(() => vscode._provider("rename").prepareRename(main, P(13, 9), tok()), "prepareRename");
    const range = r.range || r;
    assert.deepStrictEqual([range.start.line, range.start.character, range.end.character], [13, 8, 13]);
    const edit = await ask(() => vscode._provider("rename").provideRenameEdits(main, P(13, 9), "sum", tok()), "rename");
    const all = edit.entries().flatMap(([, es]) => es);
    assert.deepStrictEqual(all.map((e) => [e.range.start.line, e.newText]).sort(), [[13, "sum"], [14, "sum"]]);
  }, { timeout: 70000 });

  lsp("formatting gives what zex fmt gives", async () => {
    vscode._open(ugly);
    const edits = await vscode._provider("formatting").provideDocumentFormattingEdits(ugly, { tabSize: 4, insertSpaces: true }, tok());
    assert.ok(edits && edits.length, "no edits");
    let text = ugly.getText();
    for (const e of [...edits].sort((a, b) => ugly.offsetAt(b.range.start) - ugly.offsetAt(a.range.start))) {
      text = text.slice(0, ugly.offsetAt(e.range.start)) + e.newText + text.slice(ugly.offsetAt(e.range.end));
    }
    const fmt = run(30, ["fmt", "--stdin"], { input: spell(UGLY), zex: ZEX_LSP });
    assert.strictEqual(fmt.code, 0, fmt.out);
    assert.strictEqual(text, fmt.out);
    s.formatted = text;
  }, { timeout: 40000 });

  lsp("stops cleanly: the server exits with 0", async () => {
    await client.stop();
    const p = spawned[0];
    await until(() => p.exitCode !== null || p.signalCode !== null, "the exit");
    assert.strictEqual(p.exitCode, 0);
    assert.strictEqual(vscode._diagnostics.size, 0);
    assert.strictEqual(spawned.length, 1, "it never had to be started again");
  }, { timeout: 20000 });

  const snippets = JSON.parse(fs.readFileSync(path.join(__dirname, "../snippets/zex.json"), "utf8"));
  s.test("the zex that checks the snippets knows `fc`", () => {
    assert.ok(isNew, `${ZEX} has the spelling from before: set ZEX_BIN`);
  });
  if (!isNew) return s;
  const check = (file, text) => {
    fs.writeFileSync(file, `${text}\n`);
    const r = run(60, ["check", file], { cwd: dir });
    if (process.env.ZEX_TEST_VERBOSE) note(path.basename(file), [text, r.out.trim() || "(zex check said nothing)"]);
    assert.strictEqual(r.code, 0, `${text}\n---\n${r.out}`);
    assert.ok(!/error\[/.test(r.out), r.out);
    return r.out;
  };
  const codes = (out) => out.match(/\b[EW]\d{4}\b/g) || [];
  const written = [];
  for (const [name, sn] of Object.entries(snippets)) {
    s.test(`snippet ${sn.prefix} passes zex check`, () => {
      const t = fill(sn.body);
      const file = path.join(dir, `snippet_${sn.prefix}.zex`);
      const out = check(file, around(name, t));
      written.push(file);
      if (!CONDITIONS.includes(name)) return;
      const p = inParens(t);
      assert.notStrictEqual(p, t);
      const with_ = check(path.join(dir, `parens_${sn.prefix}.zex`), around(name, p));
      assert.deepStrictEqual(codes(with_), codes(out), "parentheses round the condition change nothing");
    }, { timeout: 130000 });
  }

  s.test("the snippets are in the spelling that zex fmt --migrate writes", () => {
    assert.strictEqual(written.length, Object.keys(snippets).length);
    const r = run(60, ["fmt", "--migrate", "--check", ...written], { cwd: dir });
    assert.strictEqual(r.code, 0, r.out);
  }, { timeout: 70000 });

  s.test("the compiler refuses what the grammar marks as the spelling from before", () => {
    const file = path.join(dir, "old.zex");
    for (const [text, says] of [
      ["fn main() {}", "fc"],
      ["fc main() {\n    let a = 1\n    print(a)\n}", "fix"],
      ["fc main() {\n    match 1 {\n        _ => print(1)\n    }\n}", "->"],
    ]) {
      fs.writeFileSync(file, `${text}\n`);
      const r = run(60, ["check", file], { cwd: dir });
      assert.notStrictEqual(r.code, 0, text);
      assert.ok(r.out.includes(says), r.out);
    }
  }, { timeout: 190000 });

  return s;
};

module.exports.fill = fill;
module.exports.before = before;
