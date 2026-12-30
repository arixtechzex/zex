// Entry point of the Zex extension. Highlighting comes from the grammar alone. Without
// `zex`, or in an untrusted folder, only the snippets and the suggestions of
// `src/static.js` are available. With `zex` in a trusted folder, `src/client.js` runs
// `zex lsp` for everything else. The extension uses no npm packages.

"use strict";

const vscode = require("vscode");
const { ZexClient } = require("./src/client");
const { findZex } = require("./src/find");
const staticSuggestions = require("./src/static");
const features = require("./src/features");

const TOLD_MISSING = "zex.toldMissing";

let client = null;
let output = null;
let context = null;

function zexPathSetting() {
  // Only the user's own setting counts. A workspace value is ignored even if there is
  // one: the setting has `"scope": "machine"`.
  const i = vscode.workspace.getConfiguration("zex").inspect("path");
  if (!i) return "zex";
  return i.globalValue !== undefined ? i.globalValue : i.defaultValue;
}

async function tellMissing(why) {
  output.appendLine(`zex: no language server: ${why}`);
  if (context.globalState.get(TOLD_MISSING)) return;
  await context.globalState.update(TOLD_MISSING, true);
  const open = "Open Settings";
  const pick = await vscode.window.showInformationMessage(
    `Zex: ${why}. Colours and the suggestions of keywords, types and modules work without it; for the rest set "zex.path" in the user settings to the full path of zex.`,
    open,
  );
  if (pick === open) vscode.commands.executeCommand("workbench.action.openSettings", "zex.path");
}

async function stopClient() {
  const c = client;
  client = null;
  if (c) await c.dispose();
}

async function startClient() {
  await stopClient();
  if (!vscode.workspace.isTrusted) {
    output.appendLine("zex: this folder is not trusted, so zex lsp is not started; colours and suggestions without it work");
    return;
  }
  const found = findZex(zexPathSetting());
  if (!found.path) {
    await tellMissing(found.error);
    return;
  }
  if (context.globalState.get(TOLD_MISSING)) await context.globalState.update(TOLD_MISSING, undefined);
  const c = new ZexClient({
    command: found.path,
    output,
    version: context.extension && context.extension.packageJSON ? context.extension.packageJSON.version : "0",
  });
  client = c;
  try {
    await c.start();
    output.appendLine(`zex: joined to zex lsp: ${features.names(c.capabilities).join(", ")}`);
  } catch (e) {
    output.appendLine(`zex: zex lsp did not start: ${e.message}`);
  }
}

function activate(ctx) {
  context = ctx;
  output = vscode.window.createOutputChannel("Zex");
  ctx.subscriptions.push(output);
  ctx.subscriptions.push(
    vscode.languages.registerCompletionItemProvider(
      { language: "zex" },
      staticSuggestions.provider(() => !!(client && client.running)),
    ),
    vscode.commands.registerCommand("zex.restartServer", () => startClient()),
    vscode.commands.registerCommand("zex.showOutput", () => output.show(true)),
    vscode.workspace.onDidGrantWorkspaceTrust(() => startClient()),
    vscode.workspace.onDidChangeConfiguration((e) => {
      if (e.affectsConfiguration("zex.path")) startClient();
    }),
  );
  return startClient();
}

function deactivate() {
  return stopClient();
}

module.exports = { activate, deactivate, _client: () => client };
