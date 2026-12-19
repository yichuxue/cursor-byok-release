import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import http from "node:http";
import { createInterface } from "node:readline";
import { text } from "node:stream/consumers";
import test from "node:test";
import { fileURLToPath } from "node:url";

const script = fileURLToPath(new URL("../../support/appkit/supplier.mjs", import.meta.url));

function request(port, content, signal) {
  const catalog = content === undefined;
  return new Promise((resolve, reject) => {
    const client = http.request({
      hostname: "127.0.0.1", port, agent: false, signal,
      method: catalog ? "GET" : "POST",
      path: catalog ? "/v1/models" : "/v1/chat/completions",
      headers: catalog ? {} : { "content-type": "application/json" },
    }, resolve);
    client.on("error", reject);
    client.end(catalog ? undefined : JSON.stringify({
      model: "local-chat", stream: true, messages: [{ role: "user", content }], stream_options: { include_usage: true },
    }));
  });
}

test("AppKit preview serves only local samples and observes cancellation before shutdown", {
  skip: process.platform !== "darwin", timeout: 15_000,
}, async context => {
  const supplier = spawn(process.execPath, [script, "--preview"], { env: {}, stdio: ["ignore", "pipe", "pipe"] });
  const closed = once(supplier, "close");
  context.after(() => {
    if (supplier.exitCode === null && supplier.signalCode === null) supplier.kill("SIGKILL");
  });
  const errors = text(supplier.stderr);
  const lines = createInterface({ input: supplier.stdout, crlfDelay: Infinity });
  const output = [];
  lines.on("line", line => output.push(line));
  const reports = lines[Symbol.asyncIterator]();
  const { value: url } = await reports.next();
  assert.match(url, /^http:\/\/127\.0\.0\.1:[1-9]\d{0,4}$/);
  const port = Number(new URL(url).port);
  assert.ok(port > 0 && port <= 65535);

  const catalog = await request(port);
  assert.equal(catalog.statusCode, 200);
  assert.deepEqual(JSON.parse(await text(catalog)), { data: [{ id: "local-chat" }] });

  const complete = await request(port, "BYOK OK");
  assert.equal(complete.statusCode, 200);
  assert.equal(complete.headers["content-type"], "text/event-stream");
  const frames = (await text(complete)).split("\n\n");
  assert.deepEqual(frames.splice(-2), ["data: [DONE]", ""]);
  assert.deepEqual(frames.map(frame => {
    assert.ok(frame.startsWith("data: "));
    return JSON.parse(frame.slice(6));
  }), [
    { choices: [{ delta: { content: "o" } }] },
    { choices: [{ delta: { content: "k" } }] },
    { choices: [{ delta: {}, finish_reason: "stop" }] },
    { choices: [], usage: { prompt_tokens: 18, completion_tokens: 5, total_tokens: 23, prompt_tokens_details: { cached_tokens: 4 } } },
  ]);

  const controller = new AbortController();
  const pending = await request(port, "BYOK CANCEL", controller.signal);
  assert.equal(pending.statusCode, 200);
  assert.equal(pending.headers["content-type"], "text/event-stream");
  const stream = pending[Symbol.asyncIterator]();
  let first = "";
  while (!first.includes("\n\n")) {
    const { done, value } = await stream.next();
    assert.equal(done, false);
    first += value.toString("utf8");
  }
  assert.equal(first, 'data: {"choices":[{"delta":{"content":"begin"}}]}\n\n');
  controller.abort();
  await assert.rejects(stream.next(), { code: "ECONNRESET" });
  while (!output.includes("客户端已断开，停止本次输出。")) {
    assert.equal((await reports.next()).done, false);
  }

  const marker = "unexpected-preview-message";
  for (const [content, status] of [[marker, 400], [marker.repeat(1024), 413]]) {
    const rejected = await request(port, content);
    assert.equal(rejected.statusCode, status);
    assert.equal((await text(rejected)).length, 0);
  }
  assert.ok(supplier.kill("SIGTERM"));
  assert.deepEqual(await closed, [0, null]);
  assert.equal((await errors).length, 0);
  assert.ok(output.every(line => !line.includes(marker)));
  assert.deepEqual(JSON.parse(output.at(-1)), { catalog: 1, sends: 2, invalid: 2 });
});
