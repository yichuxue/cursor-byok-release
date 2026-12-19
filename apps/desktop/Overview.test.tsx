import { expect, open, test, type App } from "nsh/test";

function overview(locale: string) {
  return open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale, clock: { time: Date.UTC(2026, 11, 19, 10, 45, 30) },
  });
}

function checkLabels(app: App, pattern: RegExp) {
  const plot = app.layout("overview-trend")!;
  const labels = app.texts().filter(text => pattern.test(text));
  const boxes = labels.map(text => app.layout(`id:overview-trend >> text:${text}`)!);
  expect(boxes.length).toBeGreaterThan(2);
  boxes.sort((left, right) => left.x - right.x);
  for (const [index, box] of boxes.entries()) {
    expect(box).toMatchObject({ hidden: false, clipped: false });
    expect(box.x).toBeGreaterThanOrEqual(plot.x - 1);
    expect(box.x + box.width).toBeLessThanOrEqual(plot.x + plot.width + 1);
    expect(box.y + box.height).toBeLessThanOrEqual(app.layout("overview-composition")!.y);
    if (index) expect(box.x - boxes[index - 1].x - boxes[index - 1].width).toBeGreaterThanOrEqual(6);
  }
  return labels;
}

test("month and week axes keep both UTC dates, including weekends, when resized in every language", async () => {
  for (const locale of ["zh-CN", "en-US", "pt-BR"]) {
    const app = await overview(locale);
    const dates = () => {
      const labels = checkLabels(app, /^\d{2}\/\d{2}$/);
      const { startMs } = JSON.parse(app.storage()["fixture.overview"]);
      const first = new Date(startMs).toISOString().slice(5, 10).split("-");
      expect(labels).toContain((locale === "pt-BR" ? first.reverse() : first).join("/"));
      expect(labels).toContain(locale === "pt-BR" ? "19/12" : "12/19");
      return labels;
    };
    const compact = dates();
    await app.setViewport(1280, 760);
    expect(dates().length).toBeGreaterThan(compact.length);
    await app.setViewport(820, 558);
    expect(dates()).toEqual(compact);
    await app.press("range-week");
    expect(dates()).toHaveLength(8);
    await app.press("range-tenMinutes");
    expect(checkLabels(app, /^\d{2}:\d{2}$/)).toHaveLength(11);
  }
});

test("success rate and cache cost share the value row without clipping the legend at minimum size", async () => {
  for (const [locale, success, cache, input, results] of [
    ["zh-CN", "成功率 50.0%", "缓存读写 $0.01", "输入（非缓存）", "成功 1 / 失败 1"],
    ["en-US", "50.0% success", "Cache $0.01", "Uncached input", "1 succeeded / 1 failed"],
    ["pt-BR", "50.0% de sucesso", "Cache $0.01", "Entrada sem cache", "Sucessos: 1 / Falhas: 1"],
  ]) {
    const app = await overview(locale);
    for (const [value, badge] of [["3", success], ["$0.18", cache]]) {
      const main = app.layout(`id:overview-metrics >> text:${value}`)!;
      const secondary = app.layout(`id:overview-metrics >> text:${badge}`)!;
      expect(secondary).toMatchObject({ hidden: false, clipped: false });
      expect(secondary.x).toBeGreaterThan(main.x + main.width);
      expect(secondary.y).toBeGreaterThanOrEqual(main.y);
      expect(secondary.y + secondary.height).toBeLessThanOrEqual(main.y + main.height);
    }
    expect(app.layout(`text:${input}`)).toMatchObject({ hidden: false, clipped: false });
    expect(app.layout(`id:overview-metrics >> text:${results}`)).toMatchObject({ hidden: false, clipped: false });
  }
});
