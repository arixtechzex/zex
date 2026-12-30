// Tests what works without `zex lsp`: the suggestions, the search for `zex`, and
// how the extension starts in an untrusted folder, without `zex`, and with
// one.

"use strict";

const fs = require("fs");
const os = require("os");
const path = require("path");
const { Suite, assert, until } = require("./lib/harness");
const fake = require("./lib/fake-vscode");

const SERVER = path.join(__dirname, "servers/fake-server.js");

function tmp() {
  const base = process.env.ZEX_TEST_TMP || os.tmpdir();
  fs.mkdirSync(base, { recursive: true });
  return fs.mkdtempSync(path.join(base, "zex-vscode-"));
}

/** Creates an executable `zex` that runs the fake server. */
function fakeZex(dir, mode = "good") {
  const file = path.join(dir, "zex");
  fs.writeFileSync(file, `#!/bin/sh\nexec '${process.execPath}' '${SERVER}' ${mode}\n`);
  fs.chmodSync(file, 0o755);
  return file;
}

function labels(list) {
  return (list || []).map((i) => (typeof i.label === "string" ? i.label : i.label.label));
}

module.exports = function () {
  const s = new Suite("static");
  const cleanup = [];
  s.after = async () => {
    for (const f of cleanup) await f();
  };

  s.test("keywords, types and functions; only keywords while the server runs", () => {
    const vscode = fake.install();
    const st = require("../src/static");
    const doc = new fake.TextDocument("/w/a.zex", "fc main() {\n    fi\n}\n");
    const pos = new vscode.Position(1, 6);
    const all = labels(st.provider(() => false).provideCompletionItems(doc, pos));
    for (const w of ["fc", "fix", "var", "match", "yield", "unsafe", "int", "u8", "Duration", "List", "Self", "print", "assert_eq"]) {
      assert.ok(all.includes(w), `${w} is missing`);
    }
    for (const w of ["fn", "let"]) assert.ok(!all.includes(w), `${w} is of the spelling from before`);
    assert.strictEqual(all.length, st.KEYWORDS.length + st.TYPES.length + Object.keys(st.FUNCTIONS).length);
    const withServer = labels(st.provider(() => true).provideCompletionItems(doc, pos));
    assert.deepStrictEqual(withServer.sort(), [...st.KEYWORDS].sort());
  });

  s.test("every keyword of LANGUAGE §1.3 is suggested", () => {
    fake.install();
    const st = require("../src/static");
    const { CORE, LATER } = require("./grammar/cases");
    assert.deepStrictEqual([...st.KEYWORDS].sort(), [...CORE, ...LATER].sort());
  });

  s.test("modules after import, with the range of what is typed", () => {
    const vscode = fake.install();
    const st = require("../src/static");
    const doc = new fake.TextDocument("/w/a.zex", "import std.i\n");
    const items = st.provider(() => false).provideCompletionItems(doc, new vscode.Position(0, 12));
    const names = labels(items);
    for (const m of ["std.io", "std.fs", "std.math", "std.time", "std.test"]) assert.ok(names.includes(m), m);
    assert.deepStrictEqual([items[0].range.start.character, items[0].range.end.character], [7, 12]);
    assert.deepStrictEqual(labels(st.provider(() => true).provideCompletionItems(doc, new vscode.Position(0, 12))), [], "the server does modules");
  });

  s.test("annotations after @; nothing after a dot, in a string or in a comment", () => {
    const vscode = fake.install();
    const st = require("../src/static");
    const p = st.provider(() => false);
    const at = (text) => labels(p.provideCompletionItems(new fake.TextDocument("/w/a.zex", text), new vscode.Position(0, text.length)));
    assert.ok(at("@in").includes("inline"));
    const withServer = labels(st.provider(() => true).provideCompletionItems(new fake.TextDocument("/w/a.zex", "@sk"), new vscode.Position(0, 3)));
    assert.ok(withServer.includes("skip"), "annotations also while the server runs");
    assert.ok(at("@in").includes("if"));
    assert.deepStrictEqual(at("fix n = xs.le"), []);
    assert.deepStrictEqual(at('fix s = "le'), []);
    assert.deepStrictEqual(at('fix s = "a\\" le'), []);
    assert.deepStrictEqual(at("x // le"), []);
    assert.ok(at('fix s = "a" + fi').includes("fix"));
  });

  s.test("data/stdlib.json is what lib/std has now", () => {
    const { generate, OUT } = require("../tools/gen-stdlib");
    assert.strictEqual(fs.readFileSync(OUT, "utf8"), generate(), "run node editors/vscode/tools/gen-stdlib.js");
  });

  s.test("finding zex: a full path, a name on PATH; never a relative path", () => {
    const { findZex } = require("../src/find");
    const dir = tmp();
    cleanup.push(() => fs.rmSync(dir, { recursive: true, force: true }));
    const z = fakeZex(dir);
    fs.writeFileSync(path.join(dir, "notexec"), "x");
    assert.deepStrictEqual(findZex(z), { path: z });
    assert.ok(findZex(path.join(dir, "notexec")).error);
    assert.ok(findZex(path.join(dir, "none")).error);
    assert.deepStrictEqual(findZex("zex", `/nonexistent${path.delimiter}${dir}`), { path: z });
    assert.deepStrictEqual(findZex("", dir), { path: z }, "empty is zex");
    assert.ok(/full path/.test(findZex("bin/zex", dir).error));
    assert.ok(/full path/.test(findZex("./zex", dir).error));
    // A relative entry of PATH depends on the working directory, so it is skipped.
    const cwd = process.cwd();
    try {
      process.chdir(dir);
      assert.ok(findZex("zex", `.${path.delimiter}`).error);
    } finally {
      process.chdir(cwd);
    }
    const home = os.homedir();
    assert.strictEqual(findZex("~/.zex-vscode-test-none").error.includes(home), true);
  });

  s.test("package.json says it works limited in folders that are not trusted", () => {
    const pkg = JSON.parse(fs.readFileSync(path.join(__dirname, "../package.json")));
    assert.strictEqual(pkg.capabilities.untrustedWorkspaces.supported, "limited");
    assert.strictEqual(pkg.contributes.configuration.properties["zex.path"].scope, "machine");
  });

  s.test("in a folder that is not trusted, zex lsp is not started; it is when trust is given", async () => {
    const vscode = fake.install();
    const dir = tmp();
    cleanup.push(() => fs.rmSync(dir, { recursive: true, force: true }));
    vscode._config.path = fakeZex(dir);
    vscode.workspace.isTrusted = false;
    const ext = require("../extension");
    const ctx = vscode._context();
    await ext.activate(ctx);
    assert.strictEqual(ext._client(), null);
    assert.deepStrictEqual(vscode._registry.map((r) => r.kind), ["completion"], "only the suggestions without zex");
    assert.ok(vscode._output.some((l) => /not trusted/.test(l)));
    vscode.workspace.isTrusted = true;
    vscode._events.trust.fire();
    await until(() => ext._client() && ext._client().running, "the server after trust");
    assert.ok(vscode._registry.some((r) => r.kind === "hover"));
    assert.ok(vscode._output.some((l) => /joined to zex lsp: completion, hover/.test(l)), vscode._output.join("\n"));
    await ext.deactivate();
    assert.strictEqual(ext._client(), null);
  });

  s.test("without zex: colours and suggestions stay, and one message says how to set zex.path", async () => {
    const vscode = fake.install();
    vscode._config.path = "/nonexistent/zex";
    vscode._answer = "Open Settings";
    const ext = require("../extension");
    const ctx = vscode._context();
    await ext.activate(ctx);
    await until(() => vscode._commandsRun.length, "the settings to open");
    assert.strictEqual(ext._client(), null);
    assert.strictEqual(vscode._messages.length, 1);
    assert.ok(/zex\.path/.test(vscode._messages[0].text));
    assert.deepStrictEqual(vscode._commandsRun[0], ["workbench.action.openSettings", "zex.path"]);
    // After a restart there is no second message.
    await vscode.commands.executeCommand("zex.restartServer");
    assert.strictEqual(vscode._messages.length, 1);
    await ext.deactivate();
  });

  s.test("a zex.path of the workspace is not read", async () => {
    const vscode = fake.install();
    const dir = tmp();
    cleanup.push(() => fs.rmSync(dir, { recursive: true, force: true }));
    vscode._config.workspacePath = fakeZex(dir);
    const savedPath = process.env.PATH;
    process.env.PATH = "/nonexistent";
    try {
      const ext = require("../extension");
      await ext.activate(vscode._context());
      assert.strictEqual(ext._client(), null);
      assert.ok(vscode._output.some((l) => /no `zex` on PATH/.test(l)), vscode._output.join("\n"));
      await ext.deactivate();
    } finally {
      process.env.PATH = savedPath;
    }
  });

  s.test("changing zex.path starts the new one", async () => {
    const vscode = fake.install();
    const dir = tmp();
    cleanup.push(() => fs.rmSync(dir, { recursive: true, force: true }));
    vscode._config.path = "/nonexistent/zex";
    const ext = require("../extension");
    await ext.activate(vscode._context());
    assert.strictEqual(ext._client(), null);
    vscode._config.path = fakeZex(dir);
    vscode._events.config.fire({ affectsConfiguration: (k) => k === "zex.path" });
    await until(() => ext._client() && ext._client().running, "the server");
    await ext.deactivate();
  });

  return s;
};
