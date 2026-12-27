import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import vm from "node:vm";

const [html, mainJs] = ["site/index.html", "site/main.js"].map((f) => readFileSync(new URL(`../../${f}`, import.meta.url), "utf8"));

function makeEl() {
  const cls = new Set();
  return { style: {}, setAttribute() {}, remove() {}, classList: { add: (c) => cls.add(c), has: (c) => cls.has(c), toggle: (c, on) => (on ? cls.add(c) : cls.delete(c)) } };
}

function runMain({ reduced = false, hasObserver = true, failAt = 0 } = {}) {
  const rootEl = makeEl(), header = makeEl(), reveals = [makeEl(), makeEl()], observers = [], prepended = [];
  let calls = 0;
  const ctx = {
    document: { documentElement: rootEl, body: { prepend: (n) => prepended.push(n) }, createElement: makeEl, querySelectorAll: (s) => (s === ".reveal" ? reveals : []), querySelector: (s) => (s === ".site-header" ? header : null) },
    navigator: { platform: "" }, fetch: async () => ({ ok: false }), matchMedia: () => ({ matches: reduced }),
  };
  if (hasObserver) {
    ctx.IntersectionObserver = class {
      constructor(cb) { Object.assign(this, { cb, observed: [], unobserved: [], disconnected: false }); observers.push(this); }
      observe(el) { if (++calls === failAt) throw new Error("fail"); this.observed.push([el, rootEl.classList.has("js")]); }
      unobserve(el) { this.unobserved.push(el); }
      disconnect() { this.disconnected = true; }
    };
  }
  ctx.window = ctx;
  vm.runInNewContext(mainJs, ctx);
  return { rootEl, header, reveals, prepended, observers };
}

test("inline scripts alone leave .js unset when main.js is blocked", () => {
  const rootEl = makeEl(), ctx = { document: { documentElement: rootEl } }; ctx.window = ctx;
  for (const [, code] of html.matchAll(/<script(?![^>]*\bsrc=)[^>]*>([\s\S]*?)<\/script>/gi)) vm.runInNewContext(code, ctx);
  assert.match(html, /<script src="main\.js" defer><\/script>/);
  assert.doesNotMatch(html, /<html\b[^>]*\bclass=["'][^"']*\bjs\b/i);
  assert.equal(rootEl.classList.has("js"), false);
});

test("normal init enables .js after observing reveals and wires scroll header", () => {
  const { rootEl, header, reveals, prepended, observers: [revealObs, headerObs] } = runMain();
  assert.equal(rootEl.classList.has("js"), true);
  assert.deepEqual(revealObs.observed, [[reveals[0], false], [reveals[1], false]]);
  revealObs.cb([{ target: reveals[0], isIntersecting: false }, { target: reveals[1], isIntersecting: true }]);
  assert.deepEqual([reveals[0].classList.has("is-in"), reveals[1].classList.has("is-in"), revealObs.unobserved], [false, true, [reveals[1]]]);
  assert.equal(headerObs.observed[0][0], prepended[0]);
  headerObs.cb([{ isIntersecting: false }]); assert.equal(header.classList.has("is-scrolled"), true);
  headerObs.cb([{ isIntersecting: true }]); assert.equal(header.classList.has("is-scrolled"), false);
});

test("reduced-motion, missing observer, and failed observer keep .js unset", () => {
  for (const [opts, observerCount] of [[{ reduced: true }, 1], [{ hasObserver: false }, 0], [{ failAt: 2 }, 2]]) {
    const { rootEl, header, reveals, observers } = runMain(opts);
    assert.equal(rootEl.classList.has("js"), false);
    assert.ok(reveals.every((el) => el.classList.has("is-in")));
    assert.equal(observers.length, observerCount);
    if (opts.reduced) { observers[0].cb([{ isIntersecting: false }]); assert.equal(header.classList.has("is-scrolled"), true); }
    if (opts.failAt) assert.equal(observers[0].disconnected, true);
  }
});
