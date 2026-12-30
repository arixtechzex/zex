// Suggestions that work without `zex`: keywords, built-in types, functions and
// annotations, and the standard library modules after `import`.
// While `zex lsp` runs, it suggests names, types and modules itself, so this file adds
// only what the server leaves out: keywords and annotations.

"use strict";

const vscode = require("vscode");
const stdlib = require("../data/stdlib.json");

// The reserved words. `fn` and `let` are left out: the compiler knows them only to
// suggest `fc` and `fix` instead.
const KEYWORDS = [
  "as", "break", "const", "continue", "defer", "else", "fail", "false", "fc", "fix", "if", "import", "in",
  "interface", "loop", "match", "mut", "none", "own", "pub", "return", "self", "true", "try",
  "type", "var", "where", "extern", "shared", "spawn", "static", "unsafe", "weak", "with", "yield",
];
// The built-in types, and `Self`.
const TYPES = [
  "int", "i8", "i16", "i32", "i64", "u8", "u16", "u32", "u64", "usize", "isize", "f32", "f64", "bool",
  "char", "str", "bytes", "void", "never", "Duration", "Size", "List", "Map", "Set", "Range", "Seq", "Self",
];
// The functions that need no import.
const FUNCTIONS = {
  print: "print(x): prints x.to_str() and a new line to stdout",
  eprint: "eprint(x): the same, to stderr",
  panic: "panic(msg): never, stops with an error of the program",
  assert: "assert(cond), assert(cond, msg): panics if cond is false",
  assert_eq: "assert_eq(a, b): panics if a != b, and shows both",
  error: "error(msg): makes an Error",
};
// The built-in annotations, written with `@`.
const ANNOTATIONS = [
  "if", "repr", "packed", "align", "bits", "pad", "link", "export", "thread_local", "entry", "interrupt",
  "panic", "inline", "noinline", "cold", "deprecated", "must_use", "allow", "skip", "bench",
];

/** Whether the cursor is in a line comment or a string, where nothing is suggested. */
function inCommentOrString(prefix) {
  let quote = false;
  for (let i = 0; i < prefix.length; i++) {
    const ch = prefix[i];
    if (quote) {
      if (ch === "\\") i++;
      else if (ch === '"') quote = false;
      continue;
    }
    if (ch === '"') quote = true;
    else if (ch === "/" && prefix[i + 1] === "/") return true;
  }
  return quote;
}

function items(prefix, serverRunning, pos) {
  const K = vscode.CompletionItemKind;
  const imp = /^\s*(?:pub\s+)?import\s+([\p{L}\p{N}_.]*)$/u.exec(prefix);
  if (imp) {
    if (serverRunning) return [];
    const typed = imp[1];
    const range = new vscode.Range(pos.line, pos.character - typed.length, pos.line, pos.character);
    return stdlib.modules.map((m) => {
      const it = new vscode.CompletionItem(m.name, K.Module);
      it.detail = m.detail;
      it.range = range;
      it.filterText = m.name;
      return it;
    });
  }
  // `zex lsp` suggests nothing after `@`, so these are offered while it runs too.
  if (/@[\p{L}\p{N}_]*$/u.test(prefix)) {
    return ANNOTATIONS.map((a) => {
      const it = new vscode.CompletionItem(a, K.Function);
      it.detail = "built-in annotation";
      return it;
    });
  }
  // After a `.` comes a member, and only the server knows those.
  if (/\.\s*[\p{L}\p{N}_]*$/u.test(prefix)) return [];
  const out = KEYWORDS.map((k) => {
    const it = new vscode.CompletionItem(k, K.Keyword);
    it.sortText = `~${k}`;
    return it;
  });
  if (serverRunning) return out;
  for (const t of TYPES) {
    const it = new vscode.CompletionItem(t, t === "Self" ? K.Struct : /^[a-z]/.test(t) ? K.TypeParameter : K.Class);
    it.detail = "built-in type";
    out.push(it);
  }
  for (const [f, doc] of Object.entries(FUNCTIONS)) {
    const it = new vscode.CompletionItem(f, K.Function);
    it.detail = doc;
    out.push(it);
  }
  return out;
}

/** `serverRunning()` tells whether `zex lsp` provides the other suggestions. */
function provider(serverRunning) {
  return {
    provideCompletionItems(doc, pos) {
      const prefix = doc.lineAt(pos.line).text.slice(0, pos.character);
      if (inCommentOrString(prefix)) return undefined;
      return items(prefix, serverRunning(), pos);
    },
  };
}

module.exports = { provider, items, inCommentOrString, KEYWORDS, TYPES, FUNCTIONS, ANNOTATIONS };
