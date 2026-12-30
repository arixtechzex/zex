// Finds the `zex` to start. It looks only at the setting `zex.path`, which a workspace
// cannot set, and at the PATH of the editor. It never uses a file from the open
// folder or a relative path, because opening a folder must not run its programs.

"use strict";

const fs = require("fs");
const os = require("os");
const path = require("path");

function executable(file) {
  try {
    const st = fs.statSync(file);
    if (!st.isFile()) return false;
    if (process.platform === "win32") return true;
    fs.accessSync(file, fs.constants.X_OK);
    return true;
  } catch (_) {
    return false;
  }
}

/**
 * Returns `{ path }`, or `{ error }` with the reason why there is none.
 * `setting` is the value of `zex.path`; `envPath` is the PATH to search.
 */
function findZex(setting, envPath = process.env.PATH || "") {
  let want = typeof setting === "string" ? setting.trim() : "";
  if (!want) want = "zex";
  if (want === "~" || want.startsWith("~/")) want = path.join(os.homedir(), want.slice(1));
  if (path.isAbsolute(want)) {
    return executable(want) ? { path: want } : { error: `\`zex.path\` is ${want}, which is not a program that can run` };
  }
  if (want.includes("/") || want.includes("\\")) {
    return { error: `\`zex.path\` is ${want}: give a full path, or a name to look for on PATH` };
  }
  const names = process.platform === "win32" && !/\.exe$/i.test(want) ? [`${want}.exe`, want] : [want];
  for (const dir of envPath.split(path.delimiter)) {
    // Skip relative entries (".", ""): they depend on the working directory.
    if (!dir || !path.isAbsolute(dir)) continue;
    for (const n of names) {
      const file = path.join(dir, n);
      if (executable(file)) return { path: file };
    }
  }
  return { error: `there is no \`${want}\` on PATH` };
}

module.exports = { findZex };
