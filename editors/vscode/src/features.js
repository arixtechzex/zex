// Registers VS Code providers for the capabilities that `zex lsp` announces in its
// `initialize` answer. A capability that is not announced gets no provider.

"use strict";

const vscode = require("vscode");
const c = require("./convert");

const on = (v) => v === true || c.isObj(v);
const chars = (v) => (Array.isArray(v) ? v.filter((x) => typeof x === "string" && x.length === 1) : []);

/** The names of the features that these capabilities turn on, for the log. */
function names(caps) {
  const out = [];
  if (on(caps.completionProvider)) out.push("completion");
  if (on(caps.hoverProvider)) out.push("hover");
  if (on(caps.signatureHelpProvider)) out.push("signatureHelp");
  if (on(caps.definitionProvider)) out.push("definition");
  if (on(caps.referencesProvider)) out.push("references");
  if (on(caps.documentSymbolProvider)) out.push("documentSymbol");
  if (on(caps.documentFormattingProvider)) out.push("formatting");
  if (on(caps.renameProvider)) out.push(c.isObj(caps.renameProvider) && caps.renameProvider.prepareProvider ? "rename+prepare" : "rename");
  if (on(caps.inlayHintProvider)) out.push("inlayHint");
  // Diagnostics need no capability: the server pushes them.
  out.push("diagnostics");
  return out;
}

function register(client, caps, selector) {
  const L = vscode.languages;
  const out = [];
  const zexOnly = selector.filter((s) => s.language === "zex");

  if (on(caps.completionProvider)) {
    const triggers = chars(caps.completionProvider.triggerCharacters);
    out.push(
      L.registerCompletionItemProvider(
        zexOnly,
        {
          async provideCompletionItems(doc, pos, token, ctx) {
            const params = c.atPosition(doc, pos);
            if (ctx) {
              params.context = { triggerKind: (ctx.triggerKind || 0) + 1 };
              if (ctx.triggerCharacter) params.context.triggerCharacter = ctx.triggerCharacter;
            }
            return c.toCompletion(await client.ask("textDocument/completion", params, token));
          },
        },
        ...triggers,
      ),
    );
  }

  if (on(caps.hoverProvider)) {
    out.push(
      L.registerHoverProvider(zexOnly, {
        async provideHover(doc, pos, token) {
          return c.toHover(await client.ask("textDocument/hover", c.atPosition(doc, pos), token));
        },
      }),
    );
  }

  if (on(caps.signatureHelpProvider)) {
    const sh = caps.signatureHelpProvider;
    out.push(
      L.registerSignatureHelpProvider(
        zexOnly,
        {
          async provideSignatureHelp(doc, pos, token, ctx) {
            const params = c.atPosition(doc, pos);
            if (ctx) {
              params.context = { triggerKind: ctx.triggerKind, isRetrigger: !!ctx.isRetrigger };
              if (ctx.triggerCharacter) params.context.triggerCharacter = ctx.triggerCharacter;
            }
            return c.toSignatureHelp(await client.ask("textDocument/signatureHelp", params, token));
          },
        },
        { triggerCharacters: chars(sh.triggerCharacters), retriggerCharacters: chars(sh.retriggerCharacters) },
      ),
    );
  }

  if (on(caps.definitionProvider)) {
    out.push(
      L.registerDefinitionProvider(zexOnly, {
        async provideDefinition(doc, pos, token) {
          return c.toLocations(await client.ask("textDocument/definition", c.atPosition(doc, pos), token));
        },
      }),
    );
  }

  if (on(caps.referencesProvider)) {
    out.push(
      L.registerReferenceProvider(zexOnly, {
        async provideReferences(doc, pos, ctx, token) {
          const params = c.atPosition(doc, pos);
          params.context = { includeDeclaration: !!(ctx && ctx.includeDeclaration) };
          return c.toLocations(await client.ask("textDocument/references", params, token));
        },
      }),
    );
  }

  if (on(caps.documentSymbolProvider)) {
    out.push(
      L.registerDocumentSymbolProvider(zexOnly, {
        async provideDocumentSymbols(doc, token) {
          return c.toDocumentSymbols(await client.ask("textDocument/documentSymbol", { textDocument: c.docId(doc) }, token), doc.uri);
        },
      }),
    );
  }

  if (on(caps.documentFormattingProvider)) {
    out.push(
      L.registerDocumentFormattingEditProvider(zexOnly, {
        async provideDocumentFormattingEdits(doc, options, token) {
          const params = {
            textDocument: c.docId(doc),
            options: { tabSize: options.tabSize, insertSpaces: options.insertSpaces },
          };
          return c.toTextEdits(await client.ask("textDocument/formatting", params, token));
        },
      }),
    );
  }

  if (on(caps.renameProvider)) {
    const prepare = c.isObj(caps.renameProvider) && caps.renameProvider.prepareProvider === true;
    const provider = {
      async provideRenameEdits(doc, pos, newName, token) {
        const params = c.atPosition(doc, pos);
        params.newName = newName;
        return c.toWorkspaceEdit(await client.ask("textDocument/rename", params, token));
      },
    };
    if (prepare) {
      provider.prepareRename = async (doc, pos, token) => {
        const r = await client.ask("textDocument/prepareRename", c.atPosition(doc, pos), token);
        if (token && token.isCancellationRequested) return undefined;
        return c.toPrepareRename(r, doc, pos);
      };
    }
    out.push(L.registerRenameProvider(zexOnly, provider));
  }

  if (on(caps.inlayHintProvider)) {
    out.push(
      L.registerInlayHintsProvider(zexOnly, {
        async provideInlayHints(doc, range, token) {
          const params = { textDocument: c.docId(doc), range: c.range(range) };
          return c.toInlayHints(await client.ask("textDocument/inlayHint", params, token));
        },
      }),
    );
  }

  return out;
}

module.exports = { register, names };
