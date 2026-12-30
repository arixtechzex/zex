// A small test runner. `suite.test(name, fn)` adds a test; each has a time limit.

"use strict";

const assert = require("assert");

class Suite {
  constructor(name) {
    this.name = name;
    this.list = [];
  }
  test(name, fn, opts = {}) {
    this.list.push({ name, fn, timeout: opts.timeout || 20000, skip: opts.skip });
  }
  async run(report) {
    for (const t of this.list) {
      const full = `${this.name}: ${t.name}`;
      if (t.skip) {
        report.skip(full, t.skip);
        continue;
      }
      const started = Date.now();
      let timer;
      try {
        await Promise.race([
          Promise.resolve().then(() => t.fn()),
          new Promise((_, no) => {
            timer = setTimeout(() => no(new Error(`timed out after ${t.timeout} ms`)), t.timeout);
          }),
        ]);
        report.pass(full, Date.now() - started);
      } catch (e) {
        report.fail(full, e);
      } finally {
        clearTimeout(timer);
      }
    }
  }
}

/** Polls `f` until it returns something truthy. */
async function until(f, what, ms = 10000) {
  const end = Date.now() + ms;
  for (;;) {
    const v = await f();
    if (v) return v;
    if (Date.now() > end) throw new Error(`waited ${ms} ms for ${what}`);
    await new Promise((r) => setTimeout(r, 20));
  }
}

module.exports = { Suite, assert, until };
