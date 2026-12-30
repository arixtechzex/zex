// A fake `vscode` module with just enough for the tests: the classes that the extension
// creates, and the parts of `languages`, `workspace`, `window` and `commands` that it
// calls. The calls are recorded. After `install()`, `require("vscode")` returns
// the fake.

"use strict";

const Module = require("module");
const path = require("path");
const { URL, pathToFileURL, fileURLToPath } = require("url");

class Disposable {
  constructor(f) {
    this.f = f;
  }
  dispose() {
    if (this.f) this.f();
    this.f = null;
  }
}

class EventEmitter {
  constructor() {
    this.list = [];
    this.event = (fn) => {
      this.list.push(fn);
      return new Disposable(() => {
        this.list = this.list.filter((x) => x !== fn);
      });
    };
  }
  fire(v) {
    for (const f of [...this.list]) f(v);
  }
}

class Position {
  constructor(line, character) {
    if (!Number.isInteger(line) || !Number.isInteger(character) || line < 0 || character < 0) throw new Error(`bad position ${line}:${character}`);
    this.line = line;
    this.character = character;
  }
  isBefore(o) {
    return this.line < o.line || (this.line === o.line && this.character < o.character);
  }
}

class Range {
  constructor(a, b, c, d) {
    if (a instanceof Position) {
      this.start = a;
      this.end = b;
    } else {
      this.start = new Position(a, b);
      this.end = new Position(c, d);
    }
  }
}

class Uri {
  constructor(scheme, p) {
    this.scheme = scheme;
    this.path = p;
    this.fsPath = scheme === "file" ? p : p;
  }
  static file(p) {
    return new Uri("file", path.resolve(p));
  }
  static parse(s) {
    const u = new URL(s);
    if (u.protocol === "file:") return new Uri("file", fileURLToPath(u));
    return new Uri(u.protocol.slice(0, -1), decodeURIComponent(u.pathname));
  }
  toString() {
    return this.scheme === "file" ? pathToFileURL(this.path).href : `${this.scheme}:${this.path}`;
  }
}

class Location {
  constructor(uri, range) {
    this.uri = uri;
    this.range = range;
  }
}

class MarkdownString {
  constructor(v = "") {
    this.value = v;
  }
  appendText(t) {
    this.value += t.replace(/[\\`*_{}[\]()#+\-.!<>]/g, "\\$&");
    return this;
  }
  appendCodeblock(code, lang) {
    this.value += `\n\`\`\`${lang}\n${code}\n\`\`\`\n`;
    return this;
  }
}

class Hover {
  constructor(contents, range) {
    this.contents = contents;
    this.range = range;
  }
}

class TextEdit {
  constructor(range, newText) {
    this.range = range;
    this.newText = newText;
  }
}

class WorkspaceEdit {
  constructor() {
    this.list = [];
  }
  replace(uri, range, newText) {
    this.list.push([uri, new TextEdit(range, newText)]);
  }
  entries() {
    const m = new Map();
    for (const [u, e] of this.list) {
      const k = u.toString();
      if (!m.has(k)) m.set(k, [u, []]);
      m.get(k)[1].push(e);
    }
    return [...m.values()];
  }
}

class SnippetString {
  constructor(v) {
    this.value = v;
  }
}

class CompletionItem {
  constructor(label, kind) {
    this.label = label;
    this.kind = kind;
  }
}

class CompletionList {
  constructor(items, isIncomplete) {
    this.items = items;
    this.isIncomplete = !!isIncomplete;
  }
}

class SignatureHelp {
  constructor() {
    this.signatures = [];
    this.activeSignature = 0;
    this.activeParameter = 0;
  }
}

class SignatureInformation {
  constructor(label, documentation) {
    this.label = label;
    this.documentation = documentation;
    this.parameters = [];
  }
}

class ParameterInformation {
  constructor(label, documentation) {
    this.label = label;
    this.documentation = documentation;
  }
}

class DocumentSymbol {
  constructor(name, detail, kind, range, selectionRange) {
    Object.assign(this, { name, detail, kind, range, selectionRange, children: [] });
  }
}

class SymbolInformation {
  constructor(name, kind, containerName, location) {
    Object.assign(this, { name, kind, containerName, location });
  }
}

class InlayHint {
  constructor(position, label, kind) {
    Object.assign(this, { position, label, kind });
  }
}

class InlayHintLabelPart {
  constructor(value) {
    this.value = value;
  }
}

class Diagnostic {
  constructor(range, message, severity) {
    Object.assign(this, { range, message, severity });
  }
}

class DiagnosticRelatedInformation {
  constructor(location, message) {
    Object.assign(this, { location, message });
  }
}

class CancellationTokenSource {
  constructor() {
    const e = new EventEmitter();
    this.emitter = e;
    this.token = { isCancellationRequested: false, onCancellationRequested: e.event };
  }
  cancel() {
    if (this.token.isCancellationRequested) return;
    this.token.isCancellationRequested = true;
    this.emitter.fire();
  }
}

const enumOf = (names, from = 0) => Object.fromEntries(names.map((n, i) => [n, i + from]));

const CompletionItemKind = enumOf(
  "Text Method Function Constructor Field Variable Class Interface Module Property Unit Value Enum Keyword Snippet Color File Reference Folder EnumMember Constant Struct Event Operator TypeParameter".split(" "),
);
const SymbolKind = enumOf(
  "File Module Namespace Package Class Method Property Field Constructor Enum Interface Function Variable Constant String Number Boolean Array Object Key Null EnumMember Struct Event Operator TypeParameter".split(" "),
);

/** A text document. Tests change its text with `_edit`. */
class TextDocument {
  constructor(file, text, languageId = "zex") {
    this.uri = Uri.file(file);
    this.fileName = this.uri.fsPath;
    this.languageId = languageId;
    this.version = 1;
    this.text = text;
  }
  getText(range) {
    if (!range) return this.text;
    return this.text.slice(this.offsetAt(range.start), this.offsetAt(range.end));
  }
  lines() {
    return this.text.split("\n");
  }
  get lineCount() {
    return this.lines().length;
  }
  lineAt(n) {
    const line = typeof n === "number" ? n : n.line;
    return { text: this.lines()[line], lineNumber: line };
  }
  offsetAt(p) {
    const ls = this.lines();
    let o = 0;
    for (let i = 0; i < p.line && i < ls.length; i++) o += ls[i].length + 1;
    return o + Math.min(p.character, (ls[p.line] || "").length);
  }
  positionAt(o) {
    const before = this.text.slice(0, o).split("\n");
    return new Position(before.length - 1, before[before.length - 1].length);
  }
  getWordRangeAtPosition(p) {
    const line = this.lines()[p.line] || "";
    const re = /[\p{L}\p{N}_]+/gu;
    let m;
    while ((m = re.exec(line))) {
      if (m.index <= p.character && p.character <= m.index + m[0].length) {
        return new Range(p.line, m.index, p.line, m.index + m[0].length);
      }
    }
    return undefined;
  }
}

function makeApi() {
  const registry = [];
  const messages = [];
  const commandsRun = [];
  const diagnostics = new Map();
  const watchers = [];
  const config = { path: undefined };
  const state = new Map();
  const ev = {
    open: new EventEmitter(),
    change: new EventEmitter(),
    close: new EventEmitter(),
    save: new EventEmitter(),
    trust: new EventEmitter(),
    config: new EventEmitter(),
  };
  const outputLines = [];
  const reg = (kind) => (selector, provider, ...rest) => {
    const entry = { kind, selector, provider, rest };
    registry.push(entry);
    return new Disposable(() => {
      const i = registry.indexOf(entry);
      if (i >= 0) registry.splice(i, 1);
    });
  };
  const show = (level) => async (text, ...buttons) => {
    messages.push({ level, text, buttons });
    return api._answer;
  };

  const api = {
    Disposable, EventEmitter, Position, Range, Uri, Location, MarkdownString, Hover, TextEdit, WorkspaceEdit,
    SnippetString, CompletionItem, CompletionList, SignatureHelp, SignatureInformation, ParameterInformation,
    DocumentSymbol, SymbolInformation, InlayHint, InlayHintLabelPart, Diagnostic, DiagnosticRelatedInformation,
    CancellationTokenSource, CompletionItemKind, SymbolKind,
    CompletionItemTag: { Deprecated: 1 },
    InlayHintKind: { Type: 1, Parameter: 2 },
    DiagnosticSeverity: { Error: 0, Warning: 1, Information: 2, Hint: 3 },
    DiagnosticTag: { Unnecessary: 1, Deprecated: 2 },
    env: { language: "en" },
    languages: {
      createDiagnosticCollection(name) {
        let disposed = false;
        const check = () => {
          if (disposed) throw new Error("DiagnosticCollection already disposed");
        };
        return {
          name,
          set(uri, list) {
            check();
            diagnostics.set(uri.toString(), list);
          },
          delete(uri) {
            check();
            diagnostics.delete(uri.toString());
          },
          clear() {
            check();
            diagnostics.clear();
          },
          dispose() {
            disposed = true;
          },
        };
      },
      registerCompletionItemProvider: reg("completion"),
      registerHoverProvider: reg("hover"),
      registerSignatureHelpProvider: reg("signatureHelp"),
      registerDefinitionProvider: reg("definition"),
      registerReferenceProvider: reg("references"),
      registerDocumentSymbolProvider: reg("documentSymbol"),
      registerDocumentFormattingEditProvider: reg("formatting"),
      registerRenameProvider: reg("rename"),
      registerInlayHintsProvider: reg("inlayHint"),
      registerCodeActionsProvider: reg("codeAction"),
    },
    workspace: {
      workspaceFolders: undefined,
      textDocuments: [],
      isTrusted: true,
      onDidOpenTextDocument: ev.open.event,
      onDidChangeTextDocument: ev.change.event,
      onDidCloseTextDocument: ev.close.event,
      onDidSaveTextDocument: ev.save.event,
      onDidGrantWorkspaceTrust: ev.trust.event,
      onDidChangeConfiguration: ev.config.event,
      createFileSystemWatcher(glob) {
        const w = { glob, create: new EventEmitter(), change: new EventEmitter(), del: new EventEmitter(), disposed: false };
        watchers.push(w);
        return {
          onDidCreate: w.create.event,
          onDidChange: w.change.event,
          onDidDelete: w.del.event,
          dispose() {
            w.disposed = true;
          },
        };
      },
      getConfiguration(section) {
        return {
          get(key, d) {
            const v = section === "zex" ? config[key] : undefined;
            return v === undefined ? d : v;
          },
          inspect(key) {
            if (section !== "zex" || key !== "path") return undefined;
            return { defaultValue: "zex", globalValue: config.path, workspaceValue: config.workspacePath };
          },
        };
      },
    },
    window: {
      createOutputChannel(name) {
        return {
          name,
          appendLine(l) {
            outputLines.push(l);
            if (process.env.ZEX_TEST_VERBOSE) console.log(`      [out] ${l}`);
          },
          append(l) {
            outputLines.push(l);
          },
          show() {},
          dispose() {},
        };
      },
      showErrorMessage: show("error"),
      showWarningMessage: show("warning"),
      showInformationMessage: show("info"),
    },
    commands: {
      registerCommand(name, fn) {
        api._commands.set(name, fn);
        return new Disposable(() => api._commands.delete(name));
      },
      async executeCommand(name, ...args) {
        commandsRun.push([name, ...args]);
        const f = api._commands.get(name);
        return f ? f(...args) : undefined;
      },
    },
    // Only for the tests.
    _registry: registry,
    _messages: messages,
    _commandsRun: commandsRun,
    _commands: new Map(),
    _diagnostics: diagnostics,
    _watchers: watchers,
    _config: config,
    _events: ev,
    _output: outputLines,
    _answer: undefined,
    _state: state,
    _context() {
      return {
        subscriptions: [],
        extension: { packageJSON: { version: "0.0.0-test" } },
        globalState: {
          get: (k) => state.get(k),
          update: async (k, v) => {
            if (v === undefined) state.delete(k);
            else state.set(k, v);
          },
        },
      };
    },
    _provider(kind) {
      const e = registry.filter((r) => r.kind === kind);
      return e.length ? e[e.length - 1].provider : undefined;
    },
    _open(doc) {
      api.workspace.textDocuments.push(doc);
      ev.open.fire(doc);
      return doc;
    },
    _close(doc) {
      api.workspace.textDocuments = api.workspace.textDocuments.filter((d) => d !== doc);
      ev.close.fire(doc);
    },
    /** Replaces `range` with `text` and notifies the listeners, as VS Code does. */
    _edit(doc, range, text) {
      const a = doc.offsetAt(range.start);
      const b = doc.offsetAt(range.end);
      doc.text = doc.text.slice(0, a) + text + doc.text.slice(b);
      doc.version++;
      ev.change.fire({ document: doc, contentChanges: [{ range, rangeOffset: a, rangeLength: b - a, text }], reason: undefined });
    },
  };
  return api;
}

let current = null;

/** Makes `require("vscode")` return a new fake and reloads the modules of the extension. */
function install() {
  current = makeApi();
  const root = path.join(__dirname, "../..");
  for (const k of Object.keys(require.cache)) {
    if (k.startsWith(root) && !k.includes(`${path.sep}test${path.sep}`)) delete require.cache[k];
  }
  if (!Module._zexHooked) {
    const orig = Module._resolveFilename;
    Module._resolveFilename = function (request, ...rest) {
      if (request === "vscode") return "vscode";
      return orig.call(this, request, ...rest);
    };
    Module._zexHooked = true;
  }
  require.cache.vscode = { id: "vscode", filename: "vscode", loaded: true, exports: current };
  return current;
}

module.exports = { install, TextDocument, Position, Range, CancellationTokenSource };
