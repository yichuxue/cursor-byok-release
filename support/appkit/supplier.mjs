import http from "node:http";
import { isDeepStrictEqual } from "node:util";

const model = "local-chat";
const prompt = "Output the numbers 1 through 120 separated by a single space. No commas, no newlines, no explanation.";
const preview = process.argv.length === 3 && process.argv[2] === "--preview" && !process.send;
const samples = new Map([[prompt, "probe"]]);
if (preview) {
  samples.set("BYOK OK", "complete");
  samples.set("BYOK CANCEL", "cancel");
}
const usage = { prompt_tokens: 18, completion_tokens: 5, total_tokens: 23, prompt_tokens_details: { cached_tokens: 4 } };
const counts = { catalog: 0, sends: 0, invalid: 0 };
const limit = 16 * 1024;

function sample(bytes) {
  try {
    const body = JSON.parse(bytes.toString("utf8"));
    const content = body?.messages?.[0]?.content;
    if (!samples.has(content)) return;
    const expected = { model, stream: true, messages: [{ role: "user", content }] };
    if (isDeepStrictEqual(body, expected) || isDeepStrictEqual(body, { ...expected, stream_options: { include_usage: true } })) {
      return samples.get(content);
    }
  } catch {
    return undefined;
  }
}

function reply(response, mode) {
  const delta = content => response.write(`data: ${JSON.stringify({ choices: [{ delta: { content } }] })}\n\n`);
  response.writeHead(200, { "content-type": "text/event-stream" });
  delta(mode === "cancel" ? "begin" : "o");
  function complete() {
    delta(mode === "cancel" ? " end" : "k");
    response.write('data: {"choices":[{"delta":{},"finish_reason":"stop"}]}\n\n');
    response.end(`data: ${JSON.stringify({ choices: [], usage })}\n\ndata: [DONE]\n\n`);
  }
  if (mode === "probe") return complete();
  const timer = setTimeout(complete, mode === "cancel" ? 30_000 : 450);
  response.once("close", () => {
    clearTimeout(timer);
    if (!response.writableFinished) console.log("客户端已断开，停止本次输出。");
  });
}

const server = http.createServer((request, response) => {
  let size = 0;
  const chunks = [];
  let settled = false;
  function reject(status) {
    if (settled) return;
    settled = true;
    counts.invalid++;
    response.writeHead(status, { connection: "close" }).end();
  }
  request.on("error", () => reject(400));
  const catalog = request.method === "GET" && request.url === "/v1/models";
  const chat = request.method === "POST" && request.url === "/v1/chat/completions";
  if (!catalog && !chat) return reject(404);
  request.on("data", chunk => {
    if (settled) return;
    size += chunk.length;
    if (size > limit) return reject(413);
    if (catalog) return reject(400);
    chunks.push(chunk);
  });
  request.on("end", () => {
    if (settled) return;
    const mode = chat ? sample(Buffer.concat(chunks)) : undefined;
    if (chat && !mode) return reject(400);
    settled = true;
    if (catalog) {
      counts.catalog++;
      response.writeHead(200, { "content-type": "application/json" });
      response.end(JSON.stringify({ data: [{ id: model }] }));
      return;
    }
    counts.sends++;
    if (preview) console.log(`已接收 ${counts.sends} 次推理请求。`);
    reply(response, mode);
  });
});

server.maxConnections = 8;
if (!preview && !process.send) throw new Error("Usage: node support/appkit/supplier.mjs --preview");
let closing = false;
function close() {
  if (closing) return;
  closing = true;
  server.close(() => {
    if (preview) console.log(JSON.stringify(counts));
    if (process.connected) process.send(counts, () => {
      if (process.connected) process.disconnect();
    });
  });
  server.closeAllConnections();
}
if (preview) {
  process.once("SIGINT", close);
  process.once("SIGTERM", close);
  setTimeout(close, 15 * 60_000).unref();
} else {
  process.on("disconnect", close);
  process.on("message", message => {
    if (message === "finish") close();
  });
}
server.listen(0, "127.0.0.1", () => {
  const url = `http://127.0.0.1:${server.address().port}`;
  if (preview) {
    console.log(url);
    console.log("使用 OpenAI Chat 和 local-chat。请填入无效测试值，切勿使用真实密钥。");
    console.log("只接受文本测试和两条固定提示词 BYOK OK、BYOK CANCEL。15 分钟后自动关闭，按 Ctrl+C 提前停止。");
  } else if (process.connected) process.send({ url });
});
