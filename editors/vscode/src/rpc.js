// JSON-RPC over a pair of streams, framed as in the Language Server Protocol:
// `Content-Length: N\r\n\r\n`, then N bytes of JSON in UTF-8.
//
// Input from the server is not trusted. A frame that is too large, a malformed header,
// or a body that is not a JSON object closes the connection: `handlers.close` is called
// once, and nothing more is read.

"use strict";

const MAX_HEADER = 8 << 10;
/** `zex lsp` sends at most 32 MiB in one message (zex_lsp/src/rpc.rs). */
const MAX_MESSAGE = 32 << 20;

const PARSE_ERROR = -32700;
const METHOD_NOT_FOUND = -32601;
const REQUEST_CANCELLED = -32800;
const CONTENT_MODIFIED = -32801;

class Cancelled extends Error {
  constructor() {
    super("cancelled");
    this.cancelled = true;
  }
}

class ResponseError extends Error {
  constructor(code, message, data) {
    super(message);
    this.code = code;
    this.data = data;
  }
}

/** Splits a byte stream into frames. `push` returns the complete bodies, or throws. */
class FrameReader {
  constructor(maxMessage = MAX_MESSAGE) {
    this.max = maxMessage;
    this.chunks = [];
    this.size = 0;
    this.want = -1;
  }

  push(chunk) {
    this.chunks.push(chunk);
    this.size += chunk.length;
    const out = [];
    for (;;) {
      if (this.want < 0) {
        const head = this.take(Math.min(this.size, MAX_HEADER + 4), false);
        const end = head.indexOf("\r\n\r\n");
        if (end < 0) {
          if (this.size > MAX_HEADER) throw new Error(`a header longer than ${MAX_HEADER} bytes`);
          return out;
        }
        this.want = this.header(head.subarray(0, end).toString("latin1"));
        this.take(end + 4, true);
      }
      if (this.size < this.want) return out;
      out.push(this.take(this.want, true));
      this.want = -1;
    }
  }

  /** Parses a header and returns its content length. */
  header(text) {
    let length = null;
    for (const line of text.split("\r\n")) {
      const colon = line.indexOf(":");
      if (colon <= 0) throw new Error(`a header line without a name: ${JSON.stringify(line.slice(0, 80))}`);
      const name = line.slice(0, colon).trim().toLowerCase();
      const value = line.slice(colon + 1).trim();
      if (name === "content-length") {
        if (length !== null) throw new Error("two `Content-Length` headers");
        if (!/^[0-9]{1,10}$/.test(value)) throw new Error(`a bad \`Content-Length\`: ${JSON.stringify(value.slice(0, 40))}`);
        length = Number(value);
      } else if (name === "content-type") {
        const charset = /charset\s*=\s*"?([^";\s]+)/i.exec(value);
        if (charset && !/^utf-?8$/i.test(charset[1])) throw new Error(`a charset that is not UTF-8: ${charset[1]}`);
      }
    }
    if (length === null) throw new Error("a header without `Content-Length`");
    if (length > this.max) throw new Error(`a message of ${length} bytes, more than ${this.max}`);
    return length;
  }

  /** The first `n` bytes. They are removed from the buffer if `remove` is set. */
  take(n, remove) {
    if (this.chunks.length > 1) {
      const all = Buffer.concat(this.chunks, this.size);
      this.chunks = [all];
    }
    const all = this.chunks[0] || Buffer.alloc(0);
    const part = all.subarray(0, n);
    if (remove) {
      const rest = all.subarray(n);
      this.chunks = rest.length ? [rest] : [];
      this.size = rest.length;
    }
    return part;
  }
}

function frame(message) {
  const body = Buffer.from(JSON.stringify(message), "utf8");
  return Buffer.concat([Buffer.from(`Content-Length: ${body.length}\r\n\r\n`, "ascii"), body]);
}

/**
 * One connection. `handlers.request(method, params)` answers requests from
 * the server (with a value, a promise, or a thrown ResponseError);
 * `handlers.notification(method, params)` receives its notifications;
 * `handlers.close(reason, bad)` is called once when the connection ends.
 */
class Connection {
  constructor(input, output, handlers, opts = {}) {
    this.output = output;
    this.handlers = handlers;
    this.reader = new FrameReader(opts.maxMessage || MAX_MESSAGE);
    this.next = 1;
    this.pending = new Map();
    this.closed = false;
    this.onData = (chunk) => this.data(chunk);
    this.onEnd = () => this.close("the server closed its output");
    input.on("data", this.onData);
    input.on("end", this.onEnd);
    input.on("error", (e) => this.close(`reading failed: ${e.message}`));
    output.on("error", (e) => this.close(`writing failed: ${e.message}`));
    this.input = input;
  }

  data(chunk) {
    if (this.closed) return;
    let bodies;
    try {
      bodies = this.reader.push(chunk);
    } catch (e) {
      this.close(`a bad frame from the server: ${e.message}`, true);
      return;
    }
    for (const body of bodies) {
      if (this.closed) return;
      let msg;
      try {
        msg = JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(body));
      } catch (e) {
        this.close(`a message that is not JSON in UTF-8: ${e.message}`, true);
        return;
      }
      if (msg === null || typeof msg !== "object" || Array.isArray(msg)) {
        this.close("a message that is not a JSON object", true);
        return;
      }
      this.dispatch(msg);
    }
  }

  dispatch(msg) {
    const hasId = Object.prototype.hasOwnProperty.call(msg, "id");
    if (typeof msg.method === "string") {
      if (hasId) this.answer(msg.id, msg.method, msg.params);
      else this.safe(() => this.handlers.notification(msg.method, msg.params));
      return;
    }
    if (!hasId) return;
    const p = this.pending.get(msg.id);
    if (!p) return;
    this.pending.delete(msg.id);
    p.done();
    if (msg.error && typeof msg.error === "object") {
      p.reject(new ResponseError(msg.error.code, String(msg.error.message || "an error"), msg.error.data));
    } else {
      p.resolve(msg.result === undefined ? null : msg.result);
    }
  }

  async answer(id, method, params) {
    let reply;
    try {
      const result = await this.handlers.request(method, params);
      reply = { jsonrpc: "2.0", id, result: result === undefined ? null : result };
    } catch (e) {
      const code = e instanceof ResponseError ? e.code : METHOD_NOT_FOUND;
      reply = { jsonrpc: "2.0", id, error: { code, message: e.message } };
    }
    this.write(reply);
  }

  safe(f) {
    try {
      const r = f();
      if (r && typeof r.catch === "function") r.catch(() => {});
    } catch (_) {
      // An error in a handler does not end the connection.
    }
  }

  write(message) {
    if (this.closed) return false;
    try {
      this.output.write(frame(message));
      return true;
    } catch (e) {
      this.close(`writing failed: ${e.message}`);
      return false;
    }
  }

  notify(method, params) {
    return this.write({ jsonrpc: "2.0", method, params });
  }

  /**
   * Sends a request. If the cancellation token fires, the server is told and
   * the promise rejects with `Cancelled`.
   */
  request(method, params, token) {
    if (this.closed) return Promise.reject(new Error("the connection is closed"));
    if (token && token.isCancellationRequested) return Promise.reject(new Cancelled());
    const id = this.next++;
    return new Promise((resolve, reject) => {
      let sub;
      const done = () => sub && sub.dispose();
      this.pending.set(id, { resolve, reject, done });
      if (token) {
        sub = token.onCancellationRequested(() => {
          if (!this.pending.has(id)) return;
          this.pending.delete(id);
          done();
          this.notify("$/cancelRequest", { id });
          reject(new Cancelled());
        });
      }
      this.write({ jsonrpc: "2.0", id, method, params });
    });
  }

  close(reason, bad = false) {
    if (this.closed) return;
    this.closed = true;
    this.input.removeListener("data", this.onData);
    this.input.removeListener("end", this.onEnd);
    for (const p of this.pending.values()) {
      p.done();
      p.reject(new Error(`the connection is closed: ${reason}`));
    }
    this.pending.clear();
    this.reader = null;
    this.safe(() => this.handlers.close(reason, bad));
  }
}

module.exports = {
  Connection,
  FrameReader,
  ResponseError,
  Cancelled,
  frame,
  MAX_MESSAGE,
  MAX_HEADER,
  PARSE_ERROR,
  METHOD_NOT_FOUND,
  REQUEST_CANCELLED,
  CONTENT_MODIFIED,
};
