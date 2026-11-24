#!/usr/bin/env node
// 生成 site/assets/icons.svg，供页面用 <use href="assets/icons.svg#id"> 引用。
// 界面图标取自 Tabler（描边统一为 1.75），服务商和平台 logo 取自 Simple Icons，
// 智谱的 logo 用桌面端自带的那一份。改了图标清单后重新运行：node site/tools/icons.mjs
import { createRequire } from "node:module";
import { readFile, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

const site = fileURLToPath(new URL("../", import.meta.url));
const requireDesktop = createRequire(join(site, "../apps/desktop/package.json"));
const tabler = requireDesktop("@iconify/json/json/tabler.json").icons;
const simpleIcons = requireDesktop("@iconify/json/json/simple-icons.json").icons;

// id -> Tabler 图标名
const uiIcons = {
  "i-arrow": "arrow-right",
  "i-api": "world",
  "i-chevron": "chevron-down",
  "i-client": "terminal-2",
  "i-download": "download",
  "i-lock": "lock",
  "i-relay": "route",
  "i-tool": "tool",
};

const logos = ["openai", "anthropic", "googlegemini", "deepseek", "qwen", "kimi", "zhipu", "minimax", "mistralai", "ollama", "x", "openrouter", "apple", "windows"];

const presentation = /\s(?:fill|stroke|stroke-width|stroke-linecap|stroke-linejoin)="[^"]*"/g;

function symbol(id, attributes, body) {
  return `  <symbol id="${id}" viewBox="0 0 24 24" ${attributes}>${body}</symbol>\n`;
}

async function logoBody(name) {
  if (name !== "zhipu") {
    const icon = simpleIcons[name];
    if (!icon) throw new Error(`Simple Icons 里没有 ${name}`);
    return icon.body;
  }
  const svg = await readFile(join(site, "../apps/desktop/src/shared/assets/provider-icons/zhipu.svg"), "utf8");
  const path = svg.match(/<path d="[^"]*"/);
  if (!path) throw new Error("zhipu.svg 里没有找到 path");
  return `${path[0]} />`;
}

const parts = [
  '<svg xmlns="http://www.w3.org/2000/svg">\n',
  "  <!-- 由 site/tools/icons.mjs 生成，不要手改：Tabler icons（MIT）与 Simple Icons（CC0） -->\n",
];
for (const [id, name] of Object.entries(uiIcons)) {
  parts.push(symbol(id, 'fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"', tabler[name].body.replace(presentation, "")));
}
for (const name of logos) {
  parts.push(symbol(`logo-${name}`, 'fill="currentColor"', await logoBody(name)));
}
parts.push("</svg>\n");

await writeFile(join(site, "assets/icons.svg"), parts.join(""));
console.log(`==> assets/icons.svg：${Object.keys(uiIcons).length} 个界面图标，${logos.length} 个 logo`);
