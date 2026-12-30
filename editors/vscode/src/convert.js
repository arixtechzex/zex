// Converts between protocol values and VS Code objects. Values from the server are
// checked as they are read, and those with the wrong shape are dropped or replaced
// by a default. Positions are in UTF-16 code units on both sides.

"use strict";

const vscode = require("vscode");

const isObj = (v) => v !== null && typeof v === "object" && !Array.isArray(v);
const isNat = (v) => Number.isInteger(v) && v >= 0;
const MAX_TEXT = 1 << 20;
const str = (v) => (typeof v === "string" ? (v.length > MAX_TEXT ? v.slice(0, MAX_TEXT) : v) : undefined);

// ---------------------------------------------------------------- to the server

function position(p) {
  return { line: p.line, character: p.character };
}

function range(r) {
  return { start: position(r.start), end: position(r.end) };
}

function docId(doc) {
  return { uri: doc.uri.toString() };
}

function atPosition(doc, pos) {
  return { textDocument: docId(doc), position: position(pos) };
}

/** The content changes for `didChange`: the full text for sync kind 1, else the edits. */
function changes(event, kind) {
  if (kind === 1) return [{ text: event.document.getText() }];
  return event.contentChanges.map((c) => ({
    range: range(c.range),
    rangeLength: c.rangeLength,
    text: c.text,
  }));
}

// ---------------------------------------------------------------- from the server

function toPosition(p) {
  if (!isObj(p) || !isNat(p.line) || !isNat(p.character)) return undefined;
  return new vscode.Position(p.line, p.character);
}

function toRange(r) {
  if (!isObj(r)) return undefined;
  const a = toPosition(r.start);
  const b = toPosition(r.end);
  return a && b ? new vscode.Range(a, b) : undefined;
}

function toUri(u) {
  if (typeof u !== "string" || u.length > 8192) return undefined;
  try {
    return vscode.Uri.parse(u, true);
  } catch (_) {
    return undefined;
  }
}

function toLocation(l) {
  if (!isObj(l)) return undefined;
  if (l.targetUri !== undefined) {
    const uri = toUri(l.targetUri);
    const r = toRange(l.targetRange);
    const sel = toRange(l.targetSelectionRange) || r;
    if (!uri || !r) return undefined;
    const link = { targetUri: uri, targetRange: r, targetSelectionRange: sel };
    const origin = toRange(l.originSelectionRange);
    if (origin) link.originSelectionRange = origin;
    return link;
  }
  const uri = toUri(l.uri);
  const r = toRange(l.range);
  return uri && r ? new vscode.Location(uri, r) : undefined;
}

function toLocations(v) {
  if (v === null || v === undefined) return undefined;
  const list = Array.isArray(v) ? v : [v];
  return list.map(toLocation).filter(Boolean);
}

/** Markdown or plain text from the server. It is not trusted, so command links do not run. */
function toMarkdown(v) {
  if (typeof v === "string") return plainMarkdown(v);
  if (!isObj(v)) return undefined;
  if (v.kind === "markdown" && typeof v.value === "string") {
    const md = new vscode.MarkdownString(str(v.value));
    md.isTrusted = false;
    md.supportHtml = false;
    return md;
  }
  if (v.kind === "plaintext" && typeof v.value === "string") return plainMarkdown(v.value);
  // A MarkedString: a code block with its language.
  if (typeof v.language === "string" && typeof v.value === "string") {
    const md = new vscode.MarkdownString();
    md.isTrusted = false;
    md.appendCodeblock(str(v.value), v.language);
    return md;
  }
  return undefined;
}

function plainMarkdown(text) {
  const md = new vscode.MarkdownString();
  md.isTrusted = false;
  md.appendText(str(text));
  return md;
}

function toDocumentation(v) {
  if (typeof v === "string") return str(v);
  return toMarkdown(v);
}

function toHover(v) {
  if (!isObj(v)) return undefined;
  const parts = Array.isArray(v.contents) ? v.contents : [v.contents];
  const contents = parts.map(toMarkdown).filter(Boolean);
  if (!contents.length) return undefined;
  return new vscode.Hover(contents, toRange(v.range));
}

function toTextEdit(e) {
  if (!isObj(e) || typeof e.newText !== "string") return undefined;
  const r = toRange(e.range);
  return r ? new vscode.TextEdit(r, str(e.newText)) : undefined;
}

function toTextEdits(v) {
  if (!Array.isArray(v)) return undefined;
  return v.map(toTextEdit).filter(Boolean);
}

function toWorkspaceEdit(v) {
  if (!isObj(v)) return undefined;
  const edit = new vscode.WorkspaceEdit();
  if (Array.isArray(v.documentChanges)) {
    for (const c of v.documentChanges) {
      // Text edits only. Creating, renaming or deleting files is not supported.
      if (!isObj(c) || !isObj(c.textDocument) || !Array.isArray(c.edits)) continue;
      const uri = toUri(c.textDocument.uri);
      if (!uri) continue;
      for (const e of c.edits.map(toTextEdit).filter(Boolean)) edit.replace(uri, e.range, e.newText);
    }
  } else if (isObj(v.changes)) {
    for (const [u, edits] of Object.entries(v.changes)) {
      const uri = toUri(u);
      if (!uri || !Array.isArray(edits)) continue;
      for (const e of edits.map(toTextEdit).filter(Boolean)) edit.replace(uri, e.range, e.newText);
    }
  }
  return edit;
}

/** LSP CompletionItemKind (1..25) is one more than VS Code's. */
function toCompletionKind(k) {
  return Number.isInteger(k) && k >= 1 && k <= 25 ? k - 1 : undefined;
}

function toCompletionItem(v) {
  if (!isObj(v) || typeof v.label !== "string") return undefined;
  const label = isObj(v.labelDetails)
    ? { label: str(v.label), detail: str(v.labelDetails.detail), description: str(v.labelDetails.description) }
    : str(v.label);
  const item = new vscode.CompletionItem(label, toCompletionKind(v.kind));
  if (typeof v.detail === "string") item.detail = str(v.detail);
  const doc = toDocumentation(v.documentation);
  if (doc) item.documentation = doc;
  if (typeof v.sortText === "string") item.sortText = str(v.sortText);
  if (typeof v.filterText === "string") item.filterText = str(v.filterText);
  if (v.preselect === true) item.preselect = true;
  const snippet = v.insertTextFormat === 2;
  const text = (t) => (snippet ? new vscode.SnippetString(t) : t);
  if (typeof v.insertText === "string") item.insertText = text(str(v.insertText));
  if (isObj(v.textEdit) && typeof v.textEdit.newText === "string") {
    const te = v.textEdit;
    item.insertText = text(str(te.newText));
    if (te.range) {
      const r = toRange(te.range);
      if (r) item.range = r;
    } else {
      const inserting = toRange(te.insert);
      const replacing = toRange(te.replace);
      if (inserting && replacing) item.range = { inserting, replacing };
    }
  }
  const more = toTextEdits(v.additionalTextEdits);
  if (more && more.length) item.additionalTextEdits = more;
  if (Array.isArray(v.commitCharacters)) item.commitCharacters = v.commitCharacters.filter((c) => typeof c === "string");
  if (v.deprecated === true || (Array.isArray(v.tags) && v.tags.includes(1))) {
    item.tags = [vscode.CompletionItemTag.Deprecated];
  }
  // `command` is ignored: the server must not run commands in the editor.
  return item;
}

function toCompletion(v) {
  if (v === null || v === undefined) return undefined;
  const list = Array.isArray(v) ? v : isObj(v) && Array.isArray(v.items) ? v.items : [];
  const items = list.map(toCompletionItem).filter(Boolean);
  return new vscode.CompletionList(items, isObj(v) && v.isIncomplete === true);
}

function toSignatureHelp(v) {
  if (!isObj(v) || !Array.isArray(v.signatures)) return undefined;
  const help = new vscode.SignatureHelp();
  for (const s of v.signatures) {
    if (!isObj(s) || typeof s.label !== "string") continue;
    const sig = new vscode.SignatureInformation(str(s.label), toDocumentation(s.documentation));
    for (const p of Array.isArray(s.parameters) ? s.parameters : []) {
      if (!isObj(p)) continue;
      let label = p.label;
      if (Array.isArray(label)) {
        if (label.length !== 2 || !isNat(label[0]) || !isNat(label[1])) continue;
        label = [label[0], label[1]];
      } else if (typeof label !== "string") continue;
      sig.parameters.push(new vscode.ParameterInformation(label, toDocumentation(p.documentation)));
    }
    if (isNat(s.activeParameter)) sig.activeParameter = s.activeParameter;
    help.signatures.push(sig);
  }
  if (!help.signatures.length) return undefined;
  help.activeSignature = isNat(v.activeSignature) && v.activeSignature < help.signatures.length ? v.activeSignature : 0;
  help.activeParameter = isNat(v.activeParameter) ? v.activeParameter : 0;
  return help;
}

/** LSP SymbolKind (1..26) is one more than VS Code's. */
function toSymbolKind(k) {
  return Number.isInteger(k) && k >= 1 && k <= 26 ? k - 1 : vscode.SymbolKind.Variable;
}

function toDocumentSymbols(v, uri, depth = 0) {
  if (!Array.isArray(v) || depth > 64) return undefined;
  const out = [];
  for (const s of v) {
    if (!isObj(s) || typeof s.name !== "string") continue;
    if (s.location) {
      const loc = toLocation(s.location);
      if (loc) out.push(new vscode.SymbolInformation(str(s.name) || "?", toSymbolKind(s.kind), str(s.containerName) || "", loc));
      continue;
    }
    const r = toRange(s.range);
    const sel = toRange(s.selectionRange) || r;
    if (!r) continue;
    const d = new vscode.DocumentSymbol(str(s.name) || "?", str(s.detail) || "", toSymbolKind(s.kind), r, sel);
    d.children = toDocumentSymbols(s.children, uri, depth + 1) || [];
    out.push(d);
  }
  return out;
}

function toInlayHint(v) {
  if (!isObj(v)) return undefined;
  const pos = toPosition(v.position);
  if (!pos) return undefined;
  let label;
  if (typeof v.label === "string") label = str(v.label);
  else if (Array.isArray(v.label)) {
    label = v.label.filter((p) => isObj(p) && typeof p.value === "string").map((p) => {
      const part = new vscode.InlayHintLabelPart(str(p.value));
      if (typeof p.tooltip === "string" || isObj(p.tooltip)) part.tooltip = toDocumentation(p.tooltip);
      const loc = p.location && toLocation(p.location);
      if (loc && loc.uri) part.location = loc;
      return part;
    });
  } else return undefined;
  const kind = v.kind === 1 ? vscode.InlayHintKind.Type : v.kind === 2 ? vscode.InlayHintKind.Parameter : undefined;
  const hint = new vscode.InlayHint(pos, label, kind);
  if (v.paddingLeft === true) hint.paddingLeft = true;
  if (v.paddingRight === true) hint.paddingRight = true;
  if (v.tooltip !== undefined) hint.tooltip = toDocumentation(v.tooltip);
  const edits = toTextEdits(v.textEdits);
  if (edits && edits.length) hint.textEdits = edits;
  return hint;
}

function toInlayHints(v) {
  if (!Array.isArray(v)) return undefined;
  return v.map(toInlayHint).filter(Boolean);
}

const SEVERITY = { 1: "Error", 2: "Warning", 3: "Information", 4: "Hint" };

function toDiagnostic(v) {
  if (!isObj(v) || typeof v.message !== "string") return undefined;
  const r = toRange(v.range);
  if (!r) return undefined;
  const sev = vscode.DiagnosticSeverity[SEVERITY[v.severity] || "Error"];
  const d = new vscode.Diagnostic(r, str(v.message), sev);
  if (typeof v.source === "string") d.source = str(v.source);
  if (typeof v.code === "string" || Number.isInteger(v.code)) {
    const href = isObj(v.codeDescription) && toUri(v.codeDescription.href);
    // Web links only: a `command:` link would run something.
    d.code = href && /^https?$/.test(href.scheme) ? { value: v.code, target: href } : v.code;
  }
  if (Array.isArray(v.tags)) {
    const tags = [];
    if (v.tags.includes(1)) tags.push(vscode.DiagnosticTag.Unnecessary);
    if (v.tags.includes(2)) tags.push(vscode.DiagnosticTag.Deprecated);
    if (tags.length) d.tags = tags;
  }
  if (Array.isArray(v.relatedInformation)) {
    d.relatedInformation = v.relatedInformation
      .filter((i) => isObj(i) && typeof i.message === "string")
      .map((i) => {
        const loc = toLocation(i.location);
        return loc && loc.uri ? new vscode.DiagnosticRelatedInformation(loc, str(i.message)) : undefined;
      })
      .filter(Boolean);
  }
  return d;
}

/** The range from `prepareRename`. Throws if nothing at the position can be renamed. */
function toPrepareRename(v, doc, pos) {
  if (v === null || v === undefined) throw new Error("This cannot be renamed.");
  const r = toRange(v);
  if (r) return r;
  if (isObj(v) && toRange(v.range)) {
    return { range: toRange(v.range), placeholder: typeof v.placeholder === "string" ? str(v.placeholder) : doc.getText(toRange(v.range)) };
  }
  if (isObj(v) && v.defaultBehavior === true) {
    const word = doc.getWordRangeAtPosition(pos);
    if (word) return word;
  }
  throw new Error("This cannot be renamed.");
}

module.exports = {
  position,
  range,
  docId,
  atPosition,
  changes,
  toPosition,
  toRange,
  toUri,
  toLocations,
  toHover,
  toTextEdits,
  toWorkspaceEdit,
  toCompletion,
  toCompletionItem,
  toSignatureHelp,
  toDocumentSymbols,
  toInlayHints,
  toDiagnostic,
  toPrepareRename,
  isObj,
};
