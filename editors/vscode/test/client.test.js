// Tests the client against a fake server (test/servers): document sync, features,
// cancellation, slow answers, bad frames, crashes, and a server that does not
// stop.

"use strict";

const childProcess = require("child_process");
const path = require("path");
const os = require("os");
const fs = require("fs");
const { Suite, assert, until } = require("./lib/harness");
const fake = require("./lib/fake-vscode");

const SERVER = path.join(__dirname, "servers/fake-server.js");

/** A client whose `zex` is the fake server in `mode`. */
function setup(mode, env = {}, opts = {}) {
  const vscode = fake.install();
  const { ZexClient, MAX_RESTARTS } = require("../src/client");
  const spawned = [];
  const client = new ZexClient({
    command: "/fake/zex",
    output: vscode.window.createOutputChannel("Zex"),
    version: "test",
    restartDelay: 0,
    spawn: (cmd, args, o) => {
      assert.strictEqual(cmd, "/fake/zex");
      assert.deepStrictEqual(args, ["lsp", "--stdio"]);
      assert.strictEqual(o.shell, false);
      const p = childProcess.spawn(process.execPath, [SERVER, mode], { ...o, env: { ...process.env, ...env } });
      spawned.push(p);
      return p;
    },
    ...opts,
  });
  return { vscode, client, spawned, MAX_RESTARTS };
}

const tmp = () => fs.mkdtempSync(path.join(process.env.ZEX_TEST_TMP || os.tmpdir(), "zex-vscode-"));

async function received(client) {
  return client.conn.request("test/received", null);
}

function gone(p) {
  return p.exitCode !== null || p.signalCode !== null;
}

module.exports = function () {
  const s = new Suite("client");
  const live = [];
  s.after = async () => {
    for (const c of live) await c.dispose().catch(() => {});
  };
  const use = (x) => (live.push(x.client), x);

  s.test("joins every feature that the server names, and no other", async () => {
    const { vscode, client } = use(setup("good"));
    await client.start();
    assert.strictEqual(client.state, "running");
    const kinds = vscode._registry.map((r) => r.kind).sort();
    assert.deepStrictEqual(kinds, ["completion", "definition", "documentSymbol", "formatting", "hover", "inlayHint", "references", "rename", "signatureHelp"]);
    const comp = vscode._registry.find((r) => r.kind === "completion");
    assert.deepStrictEqual(comp.rest, ["."]);
    const sig = vscode._registry.find((r) => r.kind === "signatureHelp");
    assert.deepStrictEqual(sig.rest[0].triggerCharacters, ["(", ","]);
    const { names } = require("../src/features");
    assert.deepStrictEqual(names(client.capabilities), ["completion", "hover", "signatureHelp", "definition", "references", "documentSymbol", "formatting", "rename+prepare", "inlayHint", "diagnostics"]);
    await client.stop();
    assert.deepStrictEqual(vscode._registry, [], "the providers go when it stops");
  });

  s.test("a server with only hover and full sync gets only hover, and whole texts", async () => {
    const caps = { textDocumentSync: 1, hoverProvider: true };
    const { vscode, client } = use(setup("good", { FAKE_CAPS: JSON.stringify(caps) }));
    await client.start();
    assert.deepStrictEqual(vscode._registry.map((r) => r.kind), ["hover"]);
    const doc = vscode._open(new fake.TextDocument("/w/a.zex", "fc main() {}\n"));
    vscode._edit(doc, new vscode.Range(0, 3, 0, 7), "start");
    const got = await received(client);
    const change = got.find((m) => m.method === "textDocument/didChange");
    assert.deepStrictEqual(change.params.contentChanges, [{ text: "fc start() {}\n" }]);
    await client.stop();
  });

  s.test("open, incremental changes, save, close; only Zex files and zex.toml on the disk", async () => {
    const { vscode, client } = use(setup("good"));
    const before = vscode._open(new fake.TextDocument("/w/before.zex", "fix a = 1\n"));
    await client.start();
    const doc = vscode._open(new fake.TextDocument("/w/é b.zex", "fc main() {\n    x\n}\n"));
    vscode._open(new fake.TextDocument("/w/notes.txt", "x", "plaintext"));
    vscode._open(new fake.TextDocument("/w/pkg/zex.toml", "[package]\n", "toml"));
    vscode._open(new fake.TextDocument("/w/other.toml", "[x]\n", "toml"));
    const untitled = new fake.TextDocument("/w/u.zex", "x");
    untitled.uri = vscode.Uri.parse("untitled:Untitled-1");
    vscode._open(untitled);
    vscode._edit(doc, new vscode.Range(1, 4, 1, 5), "print(1)");
    vscode._edit(doc, new vscode.Range(1, 4, 1, 4), "ẽ");
    vscode._events.save.fire(doc);
    vscode._close(doc);
    vscode._close(before);
    const got = (await received(client)).filter((m) => m.method && m.method.startsWith("textDocument/"));
    const short = got.map((m) => `${m.method.slice(13)} ${decodeURIComponent(m.params.textDocument.uri.replace(/^file:\/\//, ""))}`);
    assert.deepStrictEqual(short, [
      "didOpen /w/before.zex",
      "didOpen /w/é b.zex",
      "didOpen /w/pkg/zex.toml",
      "didChange /w/é b.zex",
      "didChange /w/é b.zex",
      "didSave /w/é b.zex",
      "didClose /w/é b.zex",
      "didClose /w/before.zex",
    ]);
    assert.strictEqual(got[1].params.textDocument.text, "fc main() {\n    x\n}\n");
    assert.strictEqual(got[1].params.textDocument.languageId, "zex");
    assert.strictEqual(got[2].params.textDocument.languageId, "toml");
    assert.deepStrictEqual(got[3].params.contentChanges, [
      { range: { start: { line: 1, character: 4 }, end: { line: 1, character: 5 } }, rangeLength: 1, text: "print(1)" },
    ]);
    assert.strictEqual(got[4].params.textDocument.version, 3);
    await client.stop();
  });

  s.test("diagnostics are shown, follow the version, and go when it stops", async () => {
    const { vscode, client } = use(setup("good"));
    await client.start();
    const doc = vscode._open(new fake.TextDocument("/w/d.zex", "x\n"));
    const key = doc.uri.toString();
    await until(() => vscode._diagnostics.get(key), "diagnostics");
    const d = vscode._diagnostics.get(key)[0];
    assert.strictEqual(d.message, "seen version 1");
    assert.strictEqual(d.code, "E0001");
    assert.strictEqual(d.severity, vscode.DiagnosticSeverity.Error);
    vscode._edit(doc, new vscode.Range(0, 0, 0, 1), "y");
    await until(() => vscode._diagnostics.get(key)[0].message === "seen version 2", "the new diagnostics");
    await client.stop();
    assert.strictEqual(vscode._diagnostics.size, 0);
  });

  s.test("watches what the server asks to, and answers what it cannot do with an error", async () => {
    const { vscode, client } = use(setup("good"));
    await client.start();
    await until(() => vscode._watchers.length, "a watcher");
    assert.strictEqual(vscode._watchers[0].glob, "**/*.zex");
    vscode._watchers[0].create.fire(vscode.Uri.file("/w/new.zex"));
    vscode._watchers[0].del.fire(vscode.Uri.file("/w/old.zex"));
    const got = await until(async () => {
      const r = await received(client);
      return r.find((m) => m.method === "workspace/didChangeWatchedFiles") && r;
    }, "the changes");
    const ch = got.find((m) => m.method === "workspace/didChangeWatchedFiles").params.changes;
    assert.deepStrictEqual(ch.map((c) => c.type), [1, 3]);
    assert.deepStrictEqual(got.find((m) => m.answer === "watch"), { answer: "watch", result: null });
    assert.strictEqual(got.find((m) => m.answer === 99).error.code, -32601);
    await client.stop();
    assert.ok(vscode._watchers[0].disposed);
  });

  s.test("hover, completion, formatting, references, prepareRename go through VS Code's providers", async () => {
    const { vscode, client } = use(setup("good"));
    await client.start();
    const doc = vscode._open(new fake.TextDocument("/w/f.zex", "fc f(): int { 1 }\n    p\n"));
    const tok = new fake.CancellationTokenSource().token;
    const pos = new vscode.Position(0, 3);
    const h = await vscode._provider("hover").provideHover(doc, pos, tok);
    assert.strictEqual(h.contents[0].isTrusted, false, "links of the server do not run commands");
    assert.ok(h.contents[0].value.includes("fc f(): int"));
    assert.deepStrictEqual([h.range.start.character, h.range.end.character], [3, 4]);
    const c = await vscode._provider("completion").provideCompletionItems(doc, new vscode.Position(1, 5), tok, { triggerKind: 1, triggerCharacter: "." });
    assert.deepStrictEqual(c.items.map((i) => i.label), ["len", "push", "old"], "an item without a text label is left out");
    assert.strictEqual(c.items[0].command, undefined, "commands from the server are not taken");
    assert.strictEqual(c.items[0].kind, vscode.CompletionItemKind.Method);
    assert.ok(c.items[1].insertText instanceof vscode.SnippetString);
    assert.strictEqual(c.items[1].range.start.character, 4);
    assert.deepStrictEqual(c.items[2].tags, [vscode.CompletionItemTag.Deprecated]);
    const edits = await vscode._provider("formatting").provideDocumentFormattingEdits(doc, { tabSize: 4, insertSpaces: true }, tok);
    assert.strictEqual(edits.length, 1, "an edit of the wrong shape is left out");
    const refs = await vscode._provider("references").provideReferences(doc, pos, { includeDeclaration: true }, tok);
    assert.strictEqual(refs, undefined, "ContentModified gives nothing, quietly");
    await assert.rejects(vscode._provider("rename").prepareRename(doc, pos, tok), /cannot be renamed/);
    await client.stop();
  });

  s.test("a slow answer is waited for", async () => {
    const { vscode, client } = use(setup("good", { FAKE_DELAY: "400" }));
    await client.start();
    const doc = vscode._open(new fake.TextDocument("/w/s.zex", "x\n"));
    const t0 = Date.now();
    const r = await vscode._provider("definition").provideDefinition(doc, new vscode.Position(0, 0), new fake.CancellationTokenSource().token);
    assert.ok(Date.now() - t0 >= 350);
    assert.strictEqual(r.length, 1);
    await client.stop();
  });

  s.test("cancelling a slow request returns at once and tells the server", async () => {
    const { vscode, client } = use(setup("good", { FAKE_DELAY: "10000" }));
    await client.start();
    const doc = vscode._open(new fake.TextDocument("/w/s.zex", "x\n"));
    const src = new fake.CancellationTokenSource();
    const t0 = Date.now();
    const p = vscode._provider("definition").provideDefinition(doc, new vscode.Position(0, 0), src.token);
    setTimeout(() => src.cancel(), 100);
    assert.strictEqual(await p, undefined);
    assert.ok(Date.now() - t0 < 1000, `took ${Date.now() - t0} ms`);
    const ids = await until(async () => {
      const c = await client.conn.request("test/cancelled", null);
      return c.length && c;
    }, "the cancel to arrive");
    assert.strictEqual(ids.length, 1);
    // The server answers the cancelled request with an error; the client must go on working.
    const h = await vscode._provider("hover").provideHover(doc, new vscode.Position(0, 0), new fake.CancellationTokenSource().token);
    assert.ok(h);
    await client.stop();
  });

  for (const mode of ["badheader", "huge", "nojson", "nonobject", "noend"]) {
    s.test(`a server that sends ${mode}: cut off, started again a few times, then left stopped`, async () => {
      const rss0 = process.memoryUsage().rss;
      const { vscode, client, spawned, MAX_RESTARTS } = use(setup(mode));
      const t0 = Date.now();
      await client.start().catch(() => {});
      await until(() => client.state === "failed", "the client to give up", 15000);
      assert.strictEqual(spawned.length, MAX_RESTARTS + 1);
      await until(() => spawned.every(gone), "every server to be gone");
      assert.ok(vscode._messages.some((m) => m.level === "error" && /not started again/.test(m.text)));
      assert.ok(vscode._output.some((l) => /a bad frame|not JSON|not a JSON object/.test(l)), vscode._output.join("\n"));
      const grew = (process.memoryUsage().rss - rss0) >> 20;
      assert.ok(grew < 200, `memory grew by ${grew} MB`);
      assert.ok(Date.now() - t0 < 15000);
      assert.deepStrictEqual(vscode._registry, []);
    });
  }

  s.test("a server that dies in the middle: requests give nothing, it is started again", async () => {
    const { vscode, client, spawned } = use(setup("die"));
    await client.start();
    const doc = vscode._open(new fake.TextDocument("/w/x.zex", "x\n"));
    const h = await vscode._provider("hover").provideHover(doc, new vscode.Position(0, 0), new fake.CancellationTokenSource().token);
    assert.strictEqual(h, undefined);
    await until(() => spawned.length === 2 && client.state === "running", "a new server");
    // The new server must be told about the open file.
    const got = await received(client);
    assert.ok(got.some((m) => m.method === "textDocument/didOpen" && m.params.textDocument.uri.endsWith("/w/x.zex")));
    await client.stop();
  });

  s.test("a server that dies before it answers initialize: start fails, a few tries, then failed", async () => {
    const { client, spawned, MAX_RESTARTS } = use(setup("dieinit"));
    await assert.rejects(client.start());
    await until(() => client.state === "failed", "failed", 15000);
    assert.strictEqual(spawned.length, MAX_RESTARTS + 1);
  });

  s.test("restart starts it again after it gave up", async () => {
    const { client } = use(setup("good"));
    await client.start();
    client.crashes = [1, 2, 3, 4, 5].map(() => Date.now());
    await client.restart();
    assert.strictEqual(client.state, "running");
    assert.deepStrictEqual(client.crashes, []);
    await client.stop();
  });

  s.test("stop: shutdown, exit, and the process is gone with code 0", async () => {
    const { client, spawned } = use(setup("good"));
    await client.start();
    const p = spawned[0];
    await client.stop();
    assert.ok(gone(p));
    assert.strictEqual(p.exitCode, 0);
    assert.strictEqual(client.state, "stopped");
  });

  s.test("a server that does not stop is killed", async () => {
    const { client, spawned } = use(setup("hang"));
    await client.start();
    const t0 = Date.now();
    await client.stop();
    assert.ok(gone(spawned[0]), "killed");
    assert.strictEqual(spawned[0].signalCode, "SIGKILL");
    assert.ok(Date.now() - t0 < 5000);
  });

  s.test("a command that is not there", async () => {
    const vscode = fake.install();
    const { ZexClient } = require("../src/client");
    const dir = tmp();
    try {
      const client = new ZexClient({ command: path.join(dir, "no-zex"), output: vscode.window.createOutputChannel("Zex") });
      await assert.rejects(client.start());
      await until(() => client.state === "failed", "failed");
    } finally {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });

  return s;
};
