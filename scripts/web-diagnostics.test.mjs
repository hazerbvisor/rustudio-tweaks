// Exercise the inline logger in isolated page contexts with shared tab storage.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import vm from "node:vm";

const html = readFileSync(new URL("../web/index.html", import.meta.url), "utf8");
const script = new vm.Script(html.slice(html.indexOf("// Opt-in remote debug logger"), html.indexOf("// Pre-flight WebAssembly")));

function boot(tab, search = "?debug=test") {
  const sent = [];
  const storage = {
    getItem: k => tab.get(k) ?? null,
    setItem: (k,v) => tab.set(k,v),
    removeItem: k => tab.delete(k),
  };
  const document = Object.assign(new EventTarget(), {
    readyState: "complete", visibilityState: "visible",
    getElementById: () => null, querySelector: () => null,
  });
  const window = Object.assign(new EventTarget(), {
    document, location: {search}, sessionStorage: storage,
    navigator: {sendBeacon: (_, body) => { sent.push(body); return true; }},
    screen: {width: 926, height: 428}, innerWidth: 926, innerHeight: 428,
    performance, URLSearchParams, WebAssembly: {}, console: {error() {}, info() {}},
    setTimeout: () => 1, setInterval: () => 1, clearInterval, clearTimeout,
    GPUQueue: class {submit() {}}, GPUAdapter: class {async requestDevice() {return new EventTarget();}},
    GPUDevice: class {createTexture() { return {}; }},
  });
  window.window = window;
  script.runInNewContext(window);
  function fire(name, fields = {}) {
    window.dispatchEvent(Object.assign(new Event(name), fields));
  }
  return {window, fire, sent, logs: window.__rswGetDebugLogs};
}

test("same-tab restart recovers the last touch, GPU activity and session ID", () => {
  const tab = new Map();
  const {window, fire} = boot(tab);
  new window.GPUQueue().submit([]);
  new window.GPUDevice().createTexture({format:"rgba8unorm",size:[2048,2048]});
  fire("touchstart", {changedTouches:[{clientX:123,clientY:87}], touches:[{}]});
  const next = boot(tab);
  const report = next.sent.join("\n");
  assert.ok(report.includes("previous=" + window.__rswDebugApi.getSid()));
  assert.match(report, /end=no-pagehide.*submits=1.*gpuTexEstMB=16.*touchstart\(123,87\).*2048x2048/);
});

test("ordinary pagehide, switching tags and disabling logging avoid stale reports", () => {
  const tab = new Map();
  boot(tab).fire("pagehide");
  assert.equal(tab.size, 0);
  assert.doesNotMatch(boot(tab).logs(), /recovery/);
  const next = boot(tab, "?debug=another");
  assert.doesNotMatch(next.logs(), /recovery/);
  next.window.__rswDebugApi.setConfig(false);
  assert.equal(tab.size, 0);
  assert.equal(boot(tab,"?debug=0").sent.length, 0);
});

test("panic survives a follow-up trap and manual reload with secrets removed", () => {
  const tab = new Map();
  const {window,fire} = boot(tab);
  window.console.error("panicked at src/editor.rs:123:9\nhttps://example.test/path?token=private\nAuthorization: Bearer private");
  fire("error", {message:"unreachable", error:{stack:"wasm-function[432]"}});
  assert.match(window.__rswGetDebugLogs(), /wasm-function\[432\]/);
  assert.doesNotMatch([...tab.values()].join(), /private/);
  fire("pagehide");
  const {sent} = boot(tab);
  assert.match(sent.join(), /previous-error.*panic.*editor.rs:123/);
  assert.doesNotMatch(sent.join(), /private/);
});

test("WebGPU errors are logged even before a page restart", async () => {
  const {window,sent} = boot(new Map());
  const dev = await new window.GPUAdapter().requestDevice();
  dev.dispatchEvent(Object.assign(new Event("uncapturederror"), {error:new Error("GPU allocation failed")}));
  assert.match(sent.join(), /uncaptured.*GPU allocation failed/);
});

test("storage failure keeps live error reports working", () => {
  const tab = new Map();
  tab.set = () => { throw new Error("storage disabled"); };
  const {sent, fire} = boot(tab);
  fire("error", {message:"test trap"});
  assert.match(sent.join(), /checkpoint-unavailable/);
  assert.match(sent.join(), /onerror.*test trap/);
});

test("a backgrounded tab is identified separately from a visible abrupt exit", () => {
  const tab = new Map();
  const {window} = boot(tab);
  window.document.visibilityState = "hidden";
  window.document.dispatchEvent(new Event("visibilitychange"));
  assert.match(boot(tab).logs(), /recovery.*checkpoint=visibility.*visibility=hidden/);
});
