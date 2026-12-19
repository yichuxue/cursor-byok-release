import { expect, open, test, type App } from "nsh/test";

function centered(app: App, row: string, labels: string[]) {
  const bounds = app.layout(row)!;
  const middle = bounds.y + bounds.height / 2;
  for (const label of labels) {
    const cell = app.layout(`${row} >> text:${label}`)!;
    expect(cell).toMatchObject({ hidden: false, clipped: false });
    expect(Math.abs(cell.y + cell.height / 2 - middle)).toBeLessThanOrEqual(2);
  }
}

test("channel and model rows center both headings and values at minimum width", async () => {
  const app = await open("./src/fixtures/Desktop.tsx", { platform: "macos", width: 820, height: 558, locale: "en-US" });
  await app.press("nav-models");
  centered(app, "channels-header", ["Channel", "Service host", "Protocol", "Models", "Actions"]);
  centered(app, "channels-row-north", ["North", "north.invalid", "OpenAI Chat", "1"]);
  centered(app, "models-header-north", ["Display name", "Model ID", "Actions"]);
  centered(app, "models-row-alpha", ["Alpha", "alpha-1", "Default model"]);
  expect(app.layout("models-header-north >> text:Actions")!.x).toBe(app.layout("models-pricing-alpha")!.x);
});

test("compact search hints preserve the full accessible name and room for the default badge", async () => {
  for (const [locale, hint, label, badge] of [
    ["zh-CN", "模型或渠道", "搜索模型或渠道", "默认模型"],
    ["en-US", "Model or channel", "Search models or channels", "Default model"],
    ["pt-BR", "Modelo ou canal", "Buscar modelos ou canais", "Modelo padrão"],
  ]) {
    const app = await open("./src/fixtures/Desktop.tsx", { platform: "macos", width: 820, height: 558, locale });
    await app.press("nav-models");
    expect(app.layout(`text:${hint}`)).toMatchObject({ hidden: false, clipped: false });
    expect(app.accessibility("models-search")?.name).toBe(label);
    expect(app.layout("models-search")!.width).toBeGreaterThanOrEqual(120);
    expect(app.layout(`models-default-alpha >> text:${badge}`)).toMatchObject({ hidden: false, clipped: false });
    expect(app.layout("models-default-alpha")!.width).toBeGreaterThanOrEqual(144);
    await app.press("models-clear-default-alpha");
    expect(app.layout("models-search")!.width).toBeGreaterThanOrEqual(120);
    expect(app.layout("models-no-default")).toMatchObject({ hidden: false, clipped: false });
  }
});
