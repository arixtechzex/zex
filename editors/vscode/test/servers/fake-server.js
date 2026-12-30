// A language server that misbehaves on request: `node fake-server.js <mode>`.
//   good        answers like a small server; FAKE_CAPS (JSON) replaces its capabilities
//   badheader   after `initialized`, sends a header whose length is not a number
//   huge        after `initialized`, sends a header that announces 2 GB
//   nojson      after `initialized`, sends a body that is not JSON
//   noend       after `initialized`, sends a header that never ends
//   nonobject   after `initialized`, sends a body that is a JSON array
//   die         exits with code 3 on a hover request
//   dieinit     exits with code 3 before it answers `initialize`
//   hang        never answers `shutdown` and ignores `exit`
// The requests `test/received` and `test/cancelled` return what it has received.

"use strict";

const mode = process.argv[2] || "good";
const received = [];
const cancelled = [];
const waiting = new Map();

function send(msg) {
  const body = Buffer.from(JSON.stringify(msg), "utf8");
  process.stdout.write(`Content-Length: ${body.length}\r\n\r\n`);
  process.stdout.write(body);
}

const CAPS = process.env.FAKE_CAPS
  ? JSON.parse(process.env.FAKE_CAPS)
  : {
      positionEncoding: "utf-16",
      textDocumentSync: { openClose: true, change: 2, save: true },
      hoverProvider: true,
      completionProvider: { triggerCharacters: ["."] },
      signatureHelpProvider: { triggerCharacters: ["(", ","] },
      definitionProvider: true,
      referencesProvider: true,
      documentSymbolProvider: true,
      documentFormattingProvider: true,
      renameProvider: { prepareProvider: true },
      inlayHintProvider: true,
    };

const R = (l1, c1, l2, c2) => ({ start: { line: l1, character: c1 }, end: { line: l2, character: c2 } });

function answer(id, method, params) {
  switch (method) {
    case "initialize":
      if (mode === "dieinit") process.exit(3);
      return send({ jsonrpc: "2.0", id, result: { capabilities: CAPS, serverInfo: { name: "fake", version: mode } } });
    case "shutdown":
      if (mode === "hang") return undefined;
      return send({ jsonrpc: "2.0", id, result: null });
    case "textDocument/hover":
      if (mode === "die") process.exit(3);
      return send({ jsonrpc: "2.0", id, result: { contents: { kind: "markdown", value: "```zex\nfc f(): int\n```\n[run](command:workbench.action.quit)" }, range: R(0, 3, 0, 4) } });
    case "textDocument/completion":
      return send({
        jsonrpc: "2.0",
        id,
        result: {
          isIncomplete: false,
          items: [
            { label: "len", kind: 2, detail: "fc len(self): int", sortText: "0", command: { command: "workbench.action.quit", title: "x" } },
            { label: "push", kind: 2, insertTextFormat: 2, textEdit: { range: R(1, 4, 1, 5), newText: "push(${1:v})" } },
            { label: 42 },
            { label: "old", tags: [1], documentation: { kind: "markdown", value: "*old*" } },
          ],
        },
      });
    case "textDocument/definition": {
      // Answered after FAKE_DELAY ms, unless it is cancelled first.
      const t = setTimeout(() => {
        waiting.delete(id);
        send({ jsonrpc: "2.0", id, result: [{ uri: params.textDocument.uri, range: R(0, 0, 0, 1) }] });
      }, Number(process.env.FAKE_DELAY || 0));
      waiting.set(id, t);
      return undefined;
    }
    case "textDocument/references":
      return send({ jsonrpc: "2.0", id, error: { code: -32801, message: "content modified" } });
    case "textDocument/prepareRename":
      return send({ jsonrpc: "2.0", id, result: null });
    case "textDocument/formatting":
      return send({ jsonrpc: "2.0", id, result: [{ range: R(0, 0, 0, 0), newText: "// formatted\n" }, { range: "bad", newText: 1 }] });
    case "test/received":
      return send({ jsonrpc: "2.0", id, result: received });
    case "test/cancelled":
      return send({ jsonrpc: "2.0", id, result: cancelled });
    default:
      return send({ jsonrpc: "2.0", id, error: { code: -32601, message: `no ${method}` } });
  }
}

function misbehave() {
  switch (mode) {
    case "badheader":
      return process.stdout.write("Content-Length: abc\r\n\r\n{}");
    case "huge":
      process.stdout.write("Content-Length: 2000000000\r\n\r\n");
      return process.stdout.write(Buffer.alloc(1 << 16, 32));
    case "nojson":
      return process.stdout.write("Content-Length: 8\r\n\r\nnot json");
    case "nonobject":
      return process.stdout.write("Content-Length: 2\r\n\r\n[]");
    case "noend":
      return process.stdout.write(`X-Long: ${"a".repeat(20000)}`);
    default:
      return undefined;
  }
}

function handle(msg) {
  if (msg.method && msg.id !== undefined) return answer(msg.id, msg.method, msg.params);
  if (msg.method) {
    received.push({ method: msg.method, params: msg.params });
    if (msg.method === "initialized") {
      misbehave();
      if (mode === "good") {
        send({ jsonrpc: "2.0", id: "watch", method: "client/registerCapability", params: { registrations: [{ id: "files", method: "workspace/didChangeWatchedFiles", registerOptions: { watchers: [{ globPattern: "**/*.zex" }] } }] } });
        send({ jsonrpc: "2.0", id: 99, method: "workspace/unknownThing", params: {} });
      }
    }
    if (msg.method === "$/cancelRequest") {
      cancelled.push(msg.params.id);
      const t = waiting.get(msg.params.id);
      if (t) {
        clearTimeout(t);
        waiting.delete(msg.params.id);
        send({ jsonrpc: "2.0", id: msg.params.id, error: { code: -32800, message: "cancelled" } });
      }
    }
    if (msg.method === "textDocument/didOpen" || msg.method === "textDocument/didChange") {
      const uri = msg.params.textDocument.uri;
      send({
        jsonrpc: "2.0",
        method: "textDocument/publishDiagnostics",
        params: { uri, diagnostics: [{ range: R(0, 0, 0, 2), severity: 1, code: "E0001", source: "zex", message: `seen version ${msg.params.textDocument.version}` }] },
      });
    }
    if (msg.method === "exit" && mode !== "hang") process.exit(0);
    return undefined;
  }
  // A response to one of our own requests.
  received.push({ answer: msg.id, result: msg.result, error: msg.error });
  return undefined;
}

let buf = Buffer.alloc(0);
process.stdin.on("data", (chunk) => {
  buf = Buffer.concat([buf, chunk]);
  for (;;) {
    const end = buf.indexOf("\r\n\r\n");
    if (end < 0) return;
    const m = /Content-Length: (\d+)/i.exec(buf.subarray(0, end).toString());
    const n = Number(m[1]);
    if (buf.length < end + 4 + n) return;
    const body = buf.subarray(end + 4, end + 4 + n).toString("utf8");
    buf = buf.subarray(end + 4 + n);
    handle(JSON.parse(body));
  }
});
process.stdin.on("end", () => {
  if (mode !== "hang") process.exit(0);
});
if (mode === "hang") setInterval(() => {}, 1000);
