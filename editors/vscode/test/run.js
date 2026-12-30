#!/usr/bin/env node
// Runs all tests of the extension: `node editors/vscode/test/run.js`.
//   --update        rewrite the token snapshots
//   --only <word>   run only the suites whose name contains the word
// Some tests need a real `zex`: ZEX_BIN, or target/debug/zex in the repository.
// The tests need no network, no npm and no VS Code window.

"use strict";

const args = process.argv.slice(2);
const update = args.includes("--update");
const only = args.includes("--only") ? args[args.indexOf("--only") + 1] : null;

const SUITES = [
  ["grammar", () => require("./grammar.test")(update)],
  ["package", () => require("./package.test")()],
  ["rpc", () => require("./rpc.test")()],
  ["client", () => require("./client.test")()],
  ["static", () => require("./static.test")()],
  ["zex", () => require("./zex.test")()],
];

(async () => {
  let pass = 0;
  let fail = 0;
  let skip = 0;
  const failed = [];
  const report = {
    pass(name, ms) {
      pass++;
      console.log(`ok    ${name} (${ms} ms)`);
    },
    fail(name, e) {
      fail++;
      failed.push(name);
      console.log(`FAIL  ${name}\n      ${String((e && e.stack) || e).split("\n").join("\n      ")}`);
    },
    skip(name, why) {
      skip++;
      console.log(`skip  ${name}: ${why}`);
    },
  };
  for (const [name, make] of SUITES) {
    if (only && !name.includes(only)) continue;
    let suite;
    try {
      suite = await make();
    } catch (e) {
      report.fail(`${name}: load`, e);
      continue;
    }
    if (suite.version) console.log(`--    ${name}: ${suite.version}`);
    await suite.run(report);
    if (suite.after) await suite.after();
  }
  console.log(`\n${pass} passed, ${fail} failed, ${skip} skipped`);
  if (failed.length) console.log(`failed:\n  ${failed.join("\n  ")}`);
  process.exit(fail ? 1 : 0);
})();
