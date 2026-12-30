// Tests the JSON-RPC framing without starting a process.

"use strict";

const { PassThrough } = require("stream");
const { Suite, assert, until } = require("./lib/harness");
const rpc = require("../src/rpc");

const frame = (s) => Buffer.from(`Content-Length: ${Buffer.byteLength(s)}\r\n\r\n${s}`);

function pair(opts) {
  const fromServer = new PassThrough();
  const toServer = new PassThrough();
  const seen = { notes: [], requests: [], closed: null, bad: null, written: [] };
  toServer.on("data", (d) => seen.written.push(d.toString()));
  const conn = new rpc.Connection(fromServer, toServer, {
    request: (m, p) => {
      seen.requests.push([m, p]);
      if (m === "fail") throw new rpc.ResponseError(-32000, "no");
      return { ok: m };
    },
    notification: (m, p) => seen.notes.push([m, p]),
    close: (reason, bad) => {
      seen.closed = reason;
      seen.bad = bad;
    },
  }, opts);
  return { conn, fromServer, toServer, seen };
}

module.exports = function () {
  const s = new Suite("rpc");

  s.test("frames split anywhere, several in one chunk, UTF-8 split across chunks", () => {
    const r = new rpc.FrameReader();
    const all = Buffer.concat([frame('{"a":"đ"}'), frame('{"b":2}'), frame('{"c":"ế€"}')]);
    const out = [];
    for (let i = 0; i < all.length; i += 3) out.push(...r.push(all.subarray(i, i + 3)));
    assert.deepStrictEqual(out.map((b) => JSON.parse(b.toString())), [{ a: "đ" }, { b: 2 }, { c: "ế€" }]);
  });

  s.test("headers: any case, Content-Type with utf-8, other headers", () => {
    const r = new rpc.FrameReader();
    const out = r.push(Buffer.from('content-length: 2\r\nContent-Type: application/vscode-jsonrpc; charset=utf-8\r\nX-Other: 1\r\n\r\n{}'));
    assert.strictEqual(out.length, 1);
  });

  const bad = {
    "a length that is not a number": "Content-Length: abc\r\n\r\n{}",
    "a negative length": "Content-Length: -2\r\n\r\n{}",
    "two lengths": "Content-Length: 2\r\nContent-Length: 2\r\n\r\n{}",
    "no length": "Content-Type: x\r\n\r\n{}",
    "a line without a name": "Content-Length: 2\r\nnonsense\r\n\r\n{}",
    "another charset": "Content-Length: 2\r\nContent-Type: text/plain; charset=latin1\r\n\r\n{}",
    "a length over the cap": `Content-Length: ${rpc.MAX_MESSAGE + 1}\r\n\r\n`,
    "a length of 2 GB": "Content-Length: 2000000000\r\n\r\n",
    "a length of many digits": "Content-Length: 99999999999999999999\r\n\r\n",
  };
  for (const [what, text] of Object.entries(bad)) {
    s.test(`refused: ${what}`, () => {
      assert.throws(() => new rpc.FrameReader().push(Buffer.from(text)));
    });
  }

  s.test("refused: a header that never ends, before it takes much memory", () => {
    const r = new rpc.FrameReader();
    assert.throws(() => {
      for (let i = 0; i < 100; i++) r.push(Buffer.alloc(1000, 97));
    }, /header longer/);
    assert.ok(r.size < 20000, `kept ${r.size} bytes`);
  });

  s.test("a smaller cap for a connection", () => {
    const r = new rpc.FrameReader(10);
    assert.throws(() => r.push(frame('{"a":"0123456789"}')), /more than 10/);
  });

  s.test("requests, answers, notifications, requests of the server", async () => {
    const { conn, fromServer, seen } = pair();
    const p = conn.request("hover", { x: 1 });
    await until(() => seen.written.length, "the request");
    const sent = JSON.parse(seen.written[0].split("\r\n\r\n")[1]);
    assert.strictEqual(sent.method, "hover");
    fromServer.write(frame(JSON.stringify({ jsonrpc: "2.0", id: sent.id, result: { v: 1 } })));
    assert.deepStrictEqual(await p, { v: 1 });
    fromServer.write(frame('{"jsonrpc":"2.0","method":"note","params":[1]}'));
    fromServer.write(frame('{"jsonrpc":"2.0","id":"r1","method":"ask","params":{}}'));
    fromServer.write(frame('{"jsonrpc":"2.0","id":"r2","method":"fail","params":{}}'));
    await until(() => seen.written.length >= 3, "the answers");
    assert.deepStrictEqual(seen.notes, [["note", [1]]]);
    const answers = seen.written.slice(1).map((w) => JSON.parse(w.split("\r\n\r\n")[1]));
    const byId = (id) => answers.find((a) => a.id === id);
    assert.deepStrictEqual(byId("r1"), { jsonrpc: "2.0", id: "r1", result: { ok: "ask" } });
    assert.strictEqual(byId("r2").error.code, -32000);
    // A response with an unknown id is ignored.
    fromServer.write(frame('{"jsonrpc":"2.0","id":12345,"result":1}'));
    const e = conn.request("x", null);
    await until(() => seen.written.length >= 4, "x");
    const id = JSON.parse(seen.written[3].split("\r\n\r\n")[1]).id;
    fromServer.write(frame(JSON.stringify({ jsonrpc: "2.0", id, error: { code: -32601, message: "no" } })));
    await assert.rejects(e, (err) => err instanceof rpc.ResponseError && err.code === -32601);
    assert.strictEqual(seen.closed, null);
  });

  s.test("cancelling sends $/cancelRequest and rejects at once", async () => {
    const { conn, seen } = pair();
    let fire;
    const token = { isCancellationRequested: false, onCancellationRequested: (f) => ((fire = f), { dispose() {} }) };
    const p = conn.request("slow", null, token);
    token.isCancellationRequested = true;
    fire();
    await assert.rejects(p, (e) => e instanceof rpc.Cancelled);
    await until(() => seen.written.length >= 2, "the cancel");
    const cancel = JSON.parse(seen.written[1].split("\r\n\r\n")[1]);
    assert.strictEqual(cancel.method, "$/cancelRequest");
    assert.strictEqual(cancel.params.id, JSON.parse(seen.written[0].split("\r\n\r\n")[1]).id);
    // If the token is already cancelled, nothing is sent.
    await assert.rejects(conn.request("x", null, { isCancellationRequested: true }), (e) => e instanceof rpc.Cancelled);
    assert.strictEqual(seen.written.length, 2);
  });

  for (const [what, body] of [["not JSON", "not json"], ["an array", "[1]"], ["a number", "7"], ["bad UTF-8", Buffer.from([0x7b, 0xff, 0x7d])]]) {
    s.test(`a body that is ${what} closes the connection and fails what waits`, async () => {
      const { conn, fromServer, seen } = pair();
      const p = conn.request("x", null);
      const b = Buffer.isBuffer(body) ? body : Buffer.from(body);
      fromServer.write(Buffer.concat([Buffer.from(`Content-Length: ${b.length}\r\n\r\n`), b]));
      await assert.rejects(p, /closed/);
      assert.ok(seen.closed && seen.bad, `closed: ${seen.closed}`);
      // Nothing is read after that.
      fromServer.write(frame('{"jsonrpc":"2.0","method":"note"}'));
      await new Promise((r) => setTimeout(r, 20));
      assert.deepStrictEqual(seen.notes, []);
      assert.strictEqual(conn.write({}), false);
    });
  }

  s.test("the end of the stream closes, once", async () => {
    const { fromServer, seen } = pair();
    fromServer.end();
    await until(() => seen.closed, "close");
    assert.strictEqual(seen.bad, false);
  });

  return s;
};
