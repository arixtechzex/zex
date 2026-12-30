// The client of `zex lsp`. It starts the server, keeps it informed about open files,
// shows its diagnostics, restarts it a few times if it dies, and stops it cleanly.
// `features.js` registers the VS Code providers for the capabilities that the server
// announces.

"use strict";

const childProcess = require("child_process");
const os = require("os");
const vscode = require("vscode");
const { Connection, ResponseError, Cancelled, REQUEST_CANCELLED, CONTENT_MODIFIED, METHOD_NOT_FOUND } = require("./rpc");
const convert = require("./convert");
const features = require("./features");

/** At most this many restarts within RESTART_WINDOW (in ms). */
const MAX_RESTARTS = 4;
const RESTART_WINDOW = 3 * 60 * 1000;
const SHUTDOWN_WAIT = 2000;
const EXIT_WAIT = 1000;
/** How many bytes of the server's stderr are logged per start. */
const MAX_STDERR = 256 << 10;
const MAX_LINE = 4000;

/** The documents that `zex lsp` handles: Zex files and package manifests. */
function isOurs(doc) {
  if (!doc || !doc.uri || doc.uri.scheme !== "file") return false;
  return doc.languageId === "zex" || /(^|[\\/])zex\.toml$/.test(doc.uri.fsPath || doc.uri.path || "");
}

const SELECTOR = [
  { scheme: "file", language: "zex" },
  { scheme: "file", pattern: "**/zex.toml" },
];

class ZexClient {
  /**
   * `opts.command`: absolute path of `zex`.
   * `opts.output`: an OutputChannel.
   * `opts.version`: version of the extension, for `clientInfo`.
   * `opts.spawn`: replaces child_process.spawn in tests.
   * `opts.maxMessage`: largest message in bytes, for tests.
   * `opts.restartDelay`: ms before a restart, multiplied by the number of crashes.
   */
  constructor(opts) {
    this.opts = opts;
    this.output = opts.output;
    this.state = "stopped"; // starting, running, stopping, stopped, failed
    this.crashes = [];
    this.diagnostics = vscode.languages.createDiagnosticCollection("zex");
    this.subscriptions = [];
    this.registered = [];
    this.watchers = new Map();
    this.changedFiles = [];
    this.flushTimer = null;
    this.restartTimer = null;
    this.capabilities = null;
    this.opened = new Set();
    this.listeners = [];
    this.onState = opts.onState || (() => {});
  }

  log(text) {
    const s = String(text);
    this.output.appendLine(s.length > MAX_LINE ? `${s.slice(0, MAX_LINE)}…` : s);
  }

  get running() {
    return this.state === "running";
  }

  setState(s) {
    this.state = s;
    this.onState(s);
  }

  /** Starts the server. Resolves once `initialize` is answered and the client is set up. */
  async start() {
    if (this.state === "starting" || this.state === "running") return;
    clearTimeout(this.restartTimer);
    this.setState("starting");
    const spawn = this.opts.spawn || childProcess.spawn;
    let proc;
    try {
      proc = spawn(this.opts.command, ["lsp", "--stdio"], {
        cwd: os.homedir(),
        stdio: ["pipe", "pipe", "pipe"],
        shell: false,
        windowsHide: true,
      });
    } catch (e) {
      this.log(`zex lsp: could not start ${this.opts.command}: ${e.message}`);
      this.setState("failed");
      throw e;
    }
    this.proc = proc;
    const exited = new Promise((resolve) => {
      proc.once("exit", (code, signal) => resolve({ code, signal }));
      proc.once("error", (e) => resolve({ error: e }));
    });
    this.exited = exited;
    let stderr = 0;
    proc.stderr.on("data", (chunk) => {
      if (stderr >= MAX_STDERR) return;
      stderr += chunk.length;
      const text = chunk.toString("utf8").replace(/\s+$/, "");
      if (text) this.log(text);
      if (stderr >= MAX_STDERR) this.log("zex lsp: (the rest of what it writes to stderr is not shown)");
    });
    const conn = new Connection(proc.stdout, proc.stdin, {
      request: (m, p) => this.serverRequest(m, p),
      notification: (m, p) => this.serverNotification(m, p),
      close: (reason, bad) => this.connectionClosed(conn, reason, bad),
    }, { maxMessage: this.opts.maxMessage });
    this.conn = conn;
    exited.then((how) => this.processExited(proc, conn, how));

    const folders = (vscode.workspace.workspaceFolders || []).map((f) => ({ uri: f.uri.toString(), name: f.name }));
    let result;
    try {
      result = await conn.request("initialize", {
        processId: process.pid,
        clientInfo: { name: "zex-vscode", version: this.opts.version || "0" },
        locale: vscode.env && vscode.env.language,
        rootUri: folders.length ? folders[0].uri : null,
        workspaceFolders: folders.length ? folders : null,
        capabilities: CLIENT_CAPABILITIES,
      });
    } catch (e) {
      if (this.conn === conn) {
        this.log(`zex lsp: initialize failed: ${e.message}`);
        this.kill(proc);
      }
      throw e;
    }
    if (this.conn !== conn || conn.closed) throw new Error("zex lsp stopped while starting");
    const caps = convert.isObj(result) && convert.isObj(result.capabilities) ? result.capabilities : {};
    const encoding = caps.positionEncoding || "utf-16";
    if (encoding !== "utf-16") {
      this.log(`zex lsp: it counts positions in ${encoding}, which this client does not; stopping it`);
      await this.stop();
      this.setState("failed");
      throw new Error(`position encoding ${encoding}`);
    }
    this.capabilities = caps;
    const info = convert.isObj(result.serverInfo) ? result.serverInfo : {};
    this.log(`zex lsp: started ${this.opts.command} (${info.name || "?"} ${info.version || ""}), pid ${proc.pid}`);
    conn.notify("initialized", {});
    this.setState("running");
    this.syncKind = syncKind(caps.textDocumentSync);
    this.saveNotes = syncSave(caps.textDocumentSync);
    this.listen();
    this.registered = features.register(this, caps, SELECTOR);
    for (const doc of vscode.workspace.textDocuments) this.didOpen(doc);
  }

  listen() {
    const ws = vscode.workspace;
    this.listeners.push(
      ws.onDidOpenTextDocument((d) => this.didOpen(d)),
      ws.onDidChangeTextDocument((e) => this.didChange(e)),
      ws.onDidCloseTextDocument((d) => this.didClose(d)),
      ws.onDidSaveTextDocument((d) => this.didSave(d)),
    );
  }

  unlisten() {
    for (const l of this.listeners.splice(0)) l.dispose();
    for (const r of this.registered.splice(0)) r.dispose();
    for (const w of this.watchers.values()) w.forEach((x) => x.dispose());
    this.watchers.clear();
    clearTimeout(this.flushTimer);
    this.changedFiles = [];
    this.opened.clear();
  }

  didOpen(doc) {
    if (!this.running || !isOurs(doc) || this.syncKind === 0) return;
    const uri = doc.uri.toString();
    if (this.opened.has(uri)) return;
    this.opened.add(uri);
    this.conn.notify("textDocument/didOpen", {
      textDocument: { uri, languageId: doc.languageId === "zex" ? "zex" : "toml", version: doc.version, text: doc.getText() },
    });
  }

  didChange(e) {
    if (!this.running || !this.opened.has(e.document.uri.toString())) return;
    if (!e.contentChanges.length) return;
    this.conn.notify("textDocument/didChange", {
      textDocument: { uri: e.document.uri.toString(), version: e.document.version },
      contentChanges: convert.changes(e, this.syncKind),
    });
  }

  didClose(doc) {
    const uri = doc.uri.toString();
    if (!this.running || !this.opened.delete(uri)) return;
    this.conn.notify("textDocument/didClose", { textDocument: { uri } });
    this.diagnostics.delete(doc.uri);
  }

  didSave(doc) {
    if (!this.running || !this.saveNotes || !this.opened.has(doc.uri.toString())) return;
    this.conn.notify("textDocument/didSave", { textDocument: { uri: doc.uri.toString() } });
  }

  /**
   * Sends a request for a feature. Resolves to the result, or to `undefined` if
   * the server is not running, the request was cancelled, or it failed. Failures
   * are logged.
   */
  async ask(method, params, token) {
    if (!this.running) return undefined;
    try {
      return await this.conn.request(method, params, token);
    } catch (e) {
      if (e instanceof Cancelled) return undefined;
      if (e instanceof ResponseError && (e.code === REQUEST_CANCELLED || e.code === CONTENT_MODIFIED)) return undefined;
      this.log(`zex lsp: ${method}: ${e.message}`);
      return undefined;
    }
  }

  serverRequest(method, params) {
    switch (method) {
      case "client/registerCapability":
        return this.registerCapability(params);
      case "client/unregisterCapability":
        return this.unregisterCapability(params);
      case "window/workDoneProgress/create":
        return null;
      case "workspace/configuration":
        return Array.isArray(params && params.items) ? params.items.map(() => null) : [];
      default:
        throw new ResponseError(METHOD_NOT_FOUND, `the client does not do ${method}`);
    }
  }

  serverNotification(method, params) {
    switch (method) {
      case "textDocument/publishDiagnostics":
        return this.publish(params);
      case "window/logMessage":
        if (convert.isObj(params) && typeof params.message === "string") this.log(params.message);
        return undefined;
      case "window/showMessage":
        return this.showMessage(params);
      default:
        return undefined;
    }
  }

  publish(params) {
    if (!convert.isObj(params)) return;
    const uri = convert.toUri(params.uri);
    if (!uri || !Array.isArray(params.diagnostics)) return;
    // Cap the number per file, so that a faulty server cannot fill the memory of
    // the editor.
    const list = params.diagnostics.slice(0, 1000).map(convert.toDiagnostic).filter(Boolean);
    this.diagnostics.set(uri, list);
  }

  showMessage(params) {
    if (!convert.isObj(params) || typeof params.message !== "string") return;
    const text = params.message.slice(0, 1000);
    const show =
      params.type === 1 ? vscode.window.showErrorMessage : params.type === 2 ? vscode.window.showWarningMessage : vscode.window.showInformationMessage;
    show(text);
  }

  registerCapability(params) {
    const list = convert.isObj(params) && Array.isArray(params.registrations) ? params.registrations : [];
    for (const r of list) {
      if (!convert.isObj(r) || r.method !== "workspace/didChangeWatchedFiles") continue;
      const watchers = convert.isObj(r.registerOptions) && Array.isArray(r.registerOptions.watchers) ? r.registerOptions.watchers : [];
      const made = [];
      for (const w of watchers.slice(0, 32)) {
        if (!convert.isObj(w) || typeof w.globPattern !== "string" || w.globPattern.length > 256) continue;
        const kind = Number.isInteger(w.kind) ? w.kind : 7;
        const fsw = vscode.workspace.createFileSystemWatcher(w.globPattern, !(kind & 1), !(kind & 2), !(kind & 4));
        fsw.onDidCreate((u) => this.fileChanged(u, 1));
        fsw.onDidChange((u) => this.fileChanged(u, 2));
        fsw.onDidDelete((u) => this.fileChanged(u, 3));
        made.push(fsw);
      }
      const id = String(r.id);
      if (this.watchers.has(id)) this.watchers.get(id).forEach((x) => x.dispose());
      this.watchers.set(id, made);
    }
    return null;
  }

  unregisterCapability(params) {
    const list = convert.isObj(params) && Array.isArray(params.unregisterations) ? params.unregisterations : [];
    for (const r of list) {
      const id = convert.isObj(r) ? String(r.id) : "";
      if (this.watchers.has(id)) {
        this.watchers.get(id).forEach((x) => x.dispose());
        this.watchers.delete(id);
      }
    }
    return null;
  }

  fileChanged(uri, type) {
    if (!this.running) return;
    if (this.changedFiles.length < 1000) this.changedFiles.push({ uri: uri.toString(), type });
    clearTimeout(this.flushTimer);
    this.flushTimer = setTimeout(() => {
      const changes = this.changedFiles.splice(0);
      if (changes.length && this.running) this.conn.notify("workspace/didChangeWatchedFiles", { changes });
    }, 100);
  }

  connectionClosed(conn, reason, bad) {
    if (this.conn !== conn) return;
    if (bad || this.state !== "stopping") this.log(`zex lsp: ${reason}`);
    // After a bad frame nothing more is read from the server, so stop it.
    if (bad) this.kill(this.proc);
  }

  processExited(proc, conn, how) {
    if (this.proc !== proc) return;
    conn.close("the server exited");
    const wanted = this.state === "stopping" || this.state === "stopped";
    this.unlisten();
    if (!this.disposed) this.diagnostics.clear();
    this.proc = null;
    this.conn = null;
    if (wanted) {
      this.setState("stopped");
      return;
    }
    const what = how.error ? how.error.message : how.signal ? `signal ${how.signal}` : `code ${how.code}`;
    this.log(`zex lsp: stopped (${what})`);
    if (how.error && how.error.code === "ENOENT") {
      this.setState("failed");
      return;
    }
    const now = Date.now();
    this.crashes = this.crashes.filter((t) => now - t < RESTART_WINDOW);
    this.crashes.push(now);
    if (this.crashes.length > MAX_RESTARTS) {
      this.setState("failed");
      const text = `zex lsp stopped ${this.crashes.length} times in ${RESTART_WINDOW / 60000} minutes and is not started again. Colours and suggestions without it stay. "Zex: Restart the Language Server" starts it.`;
      this.log(text);
      vscode.window.showErrorMessage(text);
      return;
    }
    this.setState("stopped");
    const delay = (this.opts.restartDelay === undefined ? 500 : this.opts.restartDelay) * this.crashes.length;
    this.log(`zex lsp: starting it again in ${delay} ms`);
    this.restartTimer = setTimeout(() => {
      this.start().catch((e) => this.log(`zex lsp: could not start again: ${e.message}`));
    }, delay);
  }

  kill(proc) {
    if (!proc || proc.exitCode !== null || proc.signalCode) return;
    try {
      proc.stdin.destroy();
    } catch (_) {
      // Already closed.
    }
    try {
      proc.kill("SIGKILL");
    } catch (_) {
      // Already gone.
    }
  }

  /** Sends `shutdown` and `exit`, and kills the server if it does not exit in time. */
  async stop() {
    clearTimeout(this.restartTimer);
    const proc = this.proc;
    const conn = this.conn;
    if (!proc) {
      if (this.state !== "failed") this.setState("stopped");
      return;
    }
    this.setState("stopping");
    this.unlisten();
    if (conn && !conn.closed) {
      const late = new Promise((resolve) => setTimeout(resolve, SHUTDOWN_WAIT, "late"));
      await Promise.race([conn.request("shutdown", null).catch(() => {}), late]);
      conn.notify("exit", null);
      try {
        proc.stdin.end();
      } catch (_) {
        // Already closed.
      }
    }
    const gone = await Promise.race([this.exited.then(() => true), new Promise((r) => setTimeout(r, EXIT_WAIT, false))]);
    if (!gone) {
      this.log("zex lsp: it did not exit; killing it");
      this.kill(proc);
      await Promise.race([this.exited, new Promise((r) => setTimeout(r, EXIT_WAIT))]);
    }
    if (!this.disposed) this.diagnostics.clear();
    this.setState("stopped");
  }

  /** Restarts the server now and forgets earlier crashes. */
  async restart() {
    await this.stop();
    this.crashes = [];
    await this.start();
  }

  async dispose() {
    await this.stop();
    this.disposed = true;
    this.diagnostics.dispose();
  }
}

function syncKind(s) {
  if (Number.isInteger(s)) return s;
  if (convert.isObj(s) && Number.isInteger(s.change)) return s.change;
  if (convert.isObj(s) && s.openClose === true) return 0;
  return 0;
}

function syncSave(s) {
  return convert.isObj(s) && (s.save === true || convert.isObj(s.save));
}

const CLIENT_CAPABILITIES = {
  general: { positionEncodings: ["utf-16"] },
  workspace: {
    didChangeWatchedFiles: { dynamicRegistration: true },
    workspaceEdit: { documentChanges: true },
  },
  textDocument: {
    synchronization: { dynamicRegistration: false, didSave: true, willSave: false, willSaveWaitUntil: false },
    completion: {
      contextSupport: true,
      completionItem: {
        snippetSupport: true,
        documentationFormat: ["markdown", "plaintext"],
        deprecatedSupport: true,
        tagSupport: { valueSet: [1] },
        insertReplaceSupport: true,
        labelDetailsSupport: true,
      },
    },
    hover: { contentFormat: ["markdown", "plaintext"] },
    signatureHelp: {
      contextSupport: true,
      signatureInformation: {
        documentationFormat: ["markdown", "plaintext"],
        parameterInformation: { labelOffsetSupport: true },
        activeParameterSupport: true,
      },
    },
    definition: { linkSupport: true },
    references: {},
    documentSymbol: { hierarchicalDocumentSymbolSupport: true },
    formatting: {},
    rename: { prepareSupport: true },
    inlayHint: {},
    publishDiagnostics: { relatedInformation: true, versionSupport: true, tagSupport: { valueSet: [1, 2] } },
  },
  window: { showMessage: {} },
};

module.exports = { ZexClient, isOurs, SELECTOR, MAX_RESTARTS, RESTART_WINDOW };
