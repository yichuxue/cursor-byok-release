#!/usr/bin/env node
// 截取桌面端演示构建的界面图。介绍页（site/assets/）和教程（apps/docs/public/images/docs/）
// 用的图都由它生成，直接写成 WebP。
// 用法：node support/screenshots.mjs
// 需要本机装有 Google Chrome；路径不同时用环境变量 CHROME 指定。
import { spawn } from "node:child_process";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { extname, join } from "node:path";
import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL("../", import.meta.url));
const desktop = join(root, "apps/desktop");
const appVersion = JSON.parse(await readFile(join(desktop, "package.json"), "utf8")).version;
const chrome = process.env.CHROME ?? "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";
const width = 1120;
const debugPort = 9333 + Math.floor(Math.random() * 400);
const siteOnly = process.argv.includes("--site-only");

const MIME = {
  ".css": "text/css",
  ".html": "text/html; charset=utf-8",
  ".js": "text/javascript",
  ".json": "application/json",
  ".png": "image/png",
  ".svg": "image/svg+xml",
  ".ttf": "font/ttf",
  ".woff2": "font/woff2",
};

// 界面上要点到的控件，按演示构建的 locale 分。
const labels = {
  "zh-CN": { addModel: "添加模型", cursor: "Cursor 模型", history: "调用明细", settings: "系统设置", cursorTab: "Cursor 与增强", tabSettings: "TAB 设置" },
  "en-US": { addModel: "Add model", cursor: "Cursor Models", history: "Call Details", settings: "System settings", cursorTab: "Cursor & Automation", tabSettings: "TAB settings" },
};

// 演示数据的接口缺这几个端点：前三个缺失时数据加载会整体失败。价格与服务端的默认值一致。
const missingEndpoints = {
  "/__byok-api__/api/plugins": [],
  "/__byok-api__/api/settings/commit": { model_id: "", prompt: "", prompt_locale: "zh-CN", default_prompt: "" },
  "/__byok-api__/api/plugins/runtime": { state: "uninitialized", version: "", target: null, phase: null, downloaded_bytes: 0, total_bytes: null, error: null },
  "/__byok-api__/api/settings/pricing": { input_per_million: 5, output_per_million: 25, cache_read_per_million: 0.5, cache_write_per_million: 6.25 },
};

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

function buildDemo(directory) {
  const vite = join(desktop, "node_modules/vite/bin/vite.js");
  return new Promise((resolve, reject) => {
    const build = spawn(process.execPath, [vite, "build", "--config", "vite.demo.config.ts", "--outDir", directory, "--emptyOutDir"], { cwd: desktop, stdio: "ignore" });
    build.on("exit", (code) => (code === 0 ? resolve() : reject(new Error(`演示构建失败，退出码 ${code}`))));
  });
}

function serve(directory) {
  const server = createServer(async (request, response) => {
    const file = join(directory, decodeURIComponent(new URL(request.url, "http://localhost").pathname));
    if (!file.startsWith(directory)) {
      response.writeHead(403).end();
      return;
    }
    let body;
    try {
      body = await readFile(file);
    } catch {
      response.writeHead(404).end();
      return;
    }
    response.writeHead(200, { "content-type": MIME[extname(file)] ?? "application/octet-stream" }).end(body);
  });
  return new Promise((resolve) => server.listen(0, "127.0.0.1", () => resolve(server)));
}

async function connect() {
  const profile = join(tmpdir(), `cursor-byok-screenshots-chrome-${debugPort}`);
  const browser = spawn(chrome, [
    "--headless=new",
    `--remote-debugging-port=${debugPort}`,
    `--user-data-dir=${profile}`,
    "--hide-scrollbars",
    "--no-first-run",
    "--disable-extensions",
    "--force-device-scale-factor=2",
    "about:blank",
  ], { stdio: "ignore" });
  const exited = new Promise((resolve) => browser.once("exit", resolve));
  process.on("exit", () => browser.kill());

  let target;
  for (let attempt = 0; attempt < 100 && !target; attempt++) {
    try {
      target = (await (await fetch(`http://127.0.0.1:${debugPort}/json/list`)).json()).find((page) => page.type === "page");
    } catch {
      await sleep(100);
    }
  }
  if (!target) throw new Error(`连不上 Chrome（${chrome}），确认已安装，或用 CHROME 环境变量指定路径`);

  const socket = new WebSocket(target.webSocketDebuggerUrl);
  await new Promise((resolve, reject) => {
    socket.addEventListener("open", resolve, { once: true });
    socket.addEventListener("error", reject, { once: true });
  });
  const pending = new Map();
  let nextId = 0;
  socket.addEventListener("message", ({ data }) => {
    const message = JSON.parse(data);
    const waiter = pending.get(message.id);
    if (!waiter) return;
    pending.delete(message.id);
    if (message.error) waiter.reject(new Error(message.error.message));
    else waiter.resolve(message.result);
  });
  const send = (method, params = {}) => new Promise((resolve, reject) => {
    const id = ++nextId;
    pending.set(id, { resolve, reject });
    socket.send(JSON.stringify({ id, method, params }));
  });
  await send("Page.enable");
  return {
    viewport: (height, viewportWidth = width) => send("Emulation.setDeviceMetricsOverride", { width: viewportWidth, height, deviceScaleFactor: 2, mobile: false }),
    open: async (url) => {
      const loaded = new Promise((resolve) => {
        const listener = ({ data }) => {
          if (JSON.parse(data).method !== "Page.loadEventFired") return;
          socket.removeEventListener("message", listener);
          resolve();
        };
        socket.addEventListener("message", listener);
      });
      await send("Page.navigate", { url });
      await loaded;
      await sleep(2000);
    },
    evaluate: async (expression) => {
      const { result, exceptionDetails } = await send("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true });
      if (exceptionDetails) throw new Error(exceptionDetails.exception?.description ?? "页面脚本执行失败");
      return result.value;
    },
    // file 相对仓库根目录；clip 用 CSS 像素，scale 作用于截得的 2 倍图。
    capture: async (file, clip, scale, { format = "webp", quality = 82 } = {}) => {
      const { data } = await send("Page.captureScreenshot", { format, quality, clip: { ...clip, scale } });
      await writeFile(join(root, file), Buffer.from(data, "base64"));
      console.log(`==> ${file}`);
    },
    close: async () => {
      socket.close();
      browser.kill();
      // Chrome 退出前还在往配置目录里写文件。
      await Promise.race([exited, sleep(2000)]);
      await rm(profile, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
    },
  };
}

async function openPage(browser, url, locale, theme) {
  await browser.open(`${url}?locale=${locale}&theme=${theme}`);
  await browser.evaluate(`(async () => {
    const missing = ${JSON.stringify(missingEndpoints)};
    const demoFetch = window.fetch;
    window.fetch = async (input, init) => {
      const path = new URL(input instanceof Request ? input.url : input instanceof URL ? input.href : input, location.href).pathname;
      if (path in missing) return new Response(JSON.stringify(missing[path]), { status: 200, headers: { "content-type": "application/json" } });
      return demoFetch(input, init);
    };
    await document.fonts.ready;
    // 演示构建在浏览器中运行，底栏版本默认为 vdev，截图时显示当前发布版本号。
    for (const el of document.querySelectorAll("footer span")) {
      if (el.textContent.trim() === "vdev") el.textContent = ${JSON.stringify(`v${appVersion}`)};
    }
    return true;
  })()`);
  await sleep(1600);
}

async function clickButtonText(browser, label) {
  await browser.evaluate(`(() => {
    const control = [...document.querySelectorAll("button")].find(
      (el) => el.getAttribute("aria-label") === ${JSON.stringify(label)} || el.textContent.trim() === ${JSON.stringify(label)}
    );
    if (!control) throw new Error("找不到控件：" + ${JSON.stringify(label)});
    control.click();
    return true;
  })()`);
  await sleep(1200);
}

async function openFirstCallDetail(browser) {
  await browser.evaluate(`(() => {
    const row = document.querySelector("tbody tr, [role='row'][tabindex], table tr:nth-child(2)");
    if (row) row.click();
    return Boolean(row);
  })()`);
  await sleep(1200);
}

// 把标题为 label 的那张设置卡片滚到页头下方。
async function scrollToCard(browser, label) {
  await browser.evaluate(`(() => {
    const title = [...document.querySelectorAll("*")].find((el) => el.children.length === 0 && el.textContent.trim() === ${JSON.stringify(label)});
    if (!title) throw new Error("找不到卡片：" + ${JSON.stringify(label)});
    let container = title.parentElement;
    while (container && !(container.scrollHeight > container.clientHeight && /auto|scroll/.test(getComputedStyle(container).overflowY))) {
      container = container.parentElement;
    }
    if (container) {
      container.scrollTop += title.getBoundingClientRect().top - container.getBoundingClientRect().top - 96;
    } else {
      title.scrollIntoView({ block: "center" });
    }
    return true;
  })()`);
  await sleep(900);
}

async function openSection(browser, label) {
  await browser.evaluate(`(() => {
    const link = [...document.querySelectorAll("header nav a")].find((node) => node.querySelector("span")?.textContent.trim() === ${JSON.stringify(label)});
    if (!link) throw new Error("找不到导航项：" + ${JSON.stringify(label)});
    link.click();
    return true;
  })()`);
  await sleep(1400);
}

// 介绍页用的图：中文，深浅两套（1.3.0 顶部分段导航 + 底部状态栏布局）。
async function captureSite(browser, url) {
  const text = labels["zh-CN"];

  for (const [theme, name] of [["default-dark", "dark"], ["default-light", "light"]]) {
    // 数据概览：1120 × 680 整窗单屏（顶栏胶囊导航 + 4 KPI + 趋势图 + 365 天热力图 + 底栏）。
    await browser.viewport(680);
    await openPage(browser, url, "zh-CN", theme);
    await browser.capture(`site/assets/overview-${name}.webp`, { x: 0, y: 0, width, height: 680 }, 1);
    // 1 倍屏用的小一档，页面在 srcset 里按设备像素比挑。
    await browser.capture(`site/assets/overview-${name}-1120.webp`, { x: 0, y: 0, width, height: 680 }, 0.5);
    if (name === "dark") {
      // 链接预览图（1200 × 630）。
      await browser.viewport(588);
      await sleep(300);
      await browser.capture("site/assets/og.jpg", { x: 0, y: 0, width, height: 588 }, 1200 / (width * 2), { format: "jpeg", quality: 88 });
      await browser.viewport(700);
      await sleep(300);
    }

    // Cursor 模型配置：裁出接管控制条与前两行模型卡片；「设为默认」单取控制条与首排三卡。
    await browser.viewport(700);
    await openSection(browser, text.cursor);
    await browser.capture(`site/assets/models-${name}.webp`, { x: 20, y: 112, width: 1080, height: 456 }, 0.75);
    await browser.capture(`site/assets/default-cards-${name}.webp`, { x: 20, y: 112, width: 1080, height: 268 }, 0.6);

    // 调用明细：加宽到 1280，选中首条调用展示左右分栏检查器。
    await browser.viewport(720, 1280);
    await openSection(browser, text.history);
    await openFirstCallDetail(browser);
    await browser.capture(`site/assets/history-${name}.webp`, { x: 0, y: 44, width: 1280, height: 590 }, 0.65);
  }
}

// 教程用的图：中英文各一套，深色。
async function captureDocs(browser, url) {
  const directory = "apps/docs/public/images/docs";

  for (const [locale, name] of [["zh-CN", "zh"], ["en-US", "en"]]) {
    const text = labels[locale];
    await browser.viewport(700);

    // 模型配置页：整窗，以及前排默认卡片。
    await openPage(browser, url, locale, "default-dark");
    await openSection(browser, text.cursor);
    await browser.capture(`${directory}/cursor-config-${name}.webp`, { x: 0, y: 0, width, height: 700 }, 0.625);
    await browser.capture(`${directory}/default-model-${name}.webp`, { x: 20, y: 112, width: 1080, height: 280 }, 0.625);

    // 添加模型弹窗。
    await clickButtonText(browser, text.addModel);
    await browser.capture(`${directory}/model-edit-${name}.webp`, { x: 0, y: 0, width, height: 700 }, 0.625);

    // 系统设置页：切到「Cursor 与增强」标签并滚到 TAB 设置卡片。
    await openPage(browser, url, locale, "default-dark");
    await openSection(browser, text.settings);
    await clickButtonText(browser, text.cursorTab);
    await scrollToCard(browser, text.tabSettings);
    await browser.capture(`${directory}/tab-settings-${name}.webp`, { x: 0, y: 0, width, height: 700 }, 0.625);
  }
}

const scratch = await mkdtemp(join(tmpdir(), "cursor-byok-screenshots-"));
const server = await serve(scratch);
let browser;
try {
  await buildDemo(join(scratch, "product-demo"));
  const url = `http://127.0.0.1:${server.address().port}/product-demo/demo/index.html`;
  browser = await connect();
  await captureSite(browser, url);
  if (!siteOnly) await captureDocs(browser, url);
} finally {
  if (browser) await browser.close();
  server.close();
  await rm(scratch, { recursive: true, force: true });
}
