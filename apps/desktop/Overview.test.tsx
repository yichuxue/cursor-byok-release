import { expect, open, test, type App } from "nsh/test";

const LOCALES = ["zh-CN", "en-US"] as const;
const DATE_LABEL = /^\d{2}\/\d{2}$/;
const CLOCK_LABEL = /^\d{2}:\d{2}$/;

interface CalendarBoundary {
  time: number;
  endDate: string;
  week: readonly string[];
  absent: readonly string[];
}

const CALENDAR_BOUNDARIES: readonly CalendarBoundary[] = [
  {
    // 30-day April rolling into May
    time: Date.UTC(2026, 4, 3, 10, 45, 30),
    endDate: "05/03",
    week: ["04/26", "04/27", "04/28", "04/29", "04/30", "05/01", "05/02", "05/03"],
    absent: ["04/31"],
  },
  {
    // Year boundary near UTC midnight (negative-offset local time is still 01/02)
    time: Date.UTC(2027, 0, 3, 0, 30, 30),
    endDate: "01/03",
    week: ["12/27", "12/28", "12/29", "12/30", "12/31", "01/01", "01/02", "01/03"],
    absent: ["12/32", "01/04"],
  },
  {
    // Leap day as UTC end date near UTC midnight (positive-offset local time is already 03/01)
    time: Date.UTC(2024, 1, 29, 23, 30, 30),
    endDate: "02/29",
    week: ["02/22", "02/23", "02/24", "02/25", "02/26", "02/27", "02/28", "02/29"],
    absent: ["03/01"],
  },
  {
    // Leap day rolling into March
    time: Date.UTC(2024, 2, 3, 0, 30, 30),
    endDate: "03/03",
    week: ["02/25", "02/26", "02/27", "02/28", "02/29", "03/01", "03/02", "03/03"],
    absent: ["02/30", "03/04"],
  },
  {
    // Non-leap February rolling directly from 02/28 to 03/01
    time: Date.UTC(2025, 2, 3, 0, 30, 30),
    endDate: "03/03",
    week: ["02/24", "02/25", "02/26", "02/27", "02/28", "03/01", "03/02", "03/03"],
    absent: ["02/29"],
  },
];

function overview(locale: string, time = Date.UTC(2026, 11, 19, 10, 45, 30)) {
  return open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 820, height: 558, locale, clock: { time },
  });
}

function utcDateLabel(ms: number) {
  return new Date(ms).toISOString().slice(5, 10).replace("-", "/");
}

function matchingLabels(app: App, pattern: RegExp) {
  return app.texts().filter(text => pattern.test(text));
}

function checkLabels(app: App, pattern: RegExp) {
  const plot = app.layout("overview-trend")!;
  const labels = matchingLabels(app, pattern);
  const entries = labels.map(text => ({ text, box: app.layout(`id:overview-trend >> text:${text}`)! }));
  expect(entries.length).toBeGreaterThan(2);
  entries.sort((left, right) => left.box.x - right.box.x);
  for (const [index, { box }] of entries.entries()) {
    expect(box).toMatchObject({ hidden: false, clipped: false });
    expect(box.x).toBeGreaterThanOrEqual(plot.x - 1);
    expect(box.x + box.width).toBeLessThanOrEqual(plot.x + plot.width + 1);
    expect(box.y + box.height).toBeLessThanOrEqual(app.layout("overview-composition")!.y);
    if (index) expect(box.x - entries[index - 1].box.x - entries[index - 1].box.width).toBeGreaterThanOrEqual(6);
  }
  return entries.map(entry => entry.text);
}

test("month and week axes keep both UTC dates, including weekends, when resized in every language", async () => {
  for (const locale of LOCALES) {
    const app = await overview(locale);
    const dates = () => {
      const labels = checkLabels(app, DATE_LABEL);
      const { startMs } = JSON.parse(app.storage()["fixture.overview"]);
      const first = utcDateLabel(startMs);
      expect(labels).toContain(first);
      expect(labels).toContain("12/19");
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
    expect(checkLabels(app, CLOCK_LABEL)).toHaveLength(11);
  }
});

test("cross-month, cross-year, and leap-day axes keep exact UTC dates without stale month labels", async () => {
  for (const locale of LOCALES) {
    for (const { time, endDate, week, absent } of CALENDAR_BOUNDARIES) {
      const app = await overview(locale, time);
      const monthLabels = checkLabels(app, DATE_LABEL);
      const { startMs } = JSON.parse(app.storage()["fixture.overview"]);
      expect(monthLabels[0]).toBe(utcDateLabel(startMs));
      expect(monthLabels[monthLabels.length - 1]).toBe(endDate);
      expect(matchingLabels(app, CLOCK_LABEL)).toEqual([]);
      for (const forbidden of absent) expect(monthLabels).not.toContain(forbidden);

      const monthOnly = monthLabels.filter(label => !week.includes(label));
      expect(monthOnly.length).toBeGreaterThan(0);

      await app.press("range-week");
      const weekLabels = checkLabels(app, DATE_LABEL);
      expect(weekLabels).toEqual([...week]);
      expect(matchingLabels(app, CLOCK_LABEL)).toEqual([]);
      for (const stale of monthOnly) expect(app.texts()).not.toContain(stale);
      for (const forbidden of absent) expect(weekLabels).not.toContain(forbidden);
    }
  }
});

test("switching across day, hour, and minute ranges clears stale trend axis labels in every language", async () => {
  const cases: readonly Pick<CalendarBoundary, "time" | "endDate" | "week">[] = [
    CALENDAR_BOUNDARIES[1],
    CALENDAR_BOUNDARIES[3],
  ];
  for (const locale of LOCALES) {
    for (const { time, endDate, week } of cases) {
      const app = await overview(locale, time);
      const monthLabels = checkLabels(app, DATE_LABEL);
      const { startMs } = JSON.parse(app.storage()["fixture.overview"]);
      expect(monthLabels[0]).toBe(utcDateLabel(startMs));
      expect(monthLabels[monthLabels.length - 1]).toBe(endDate);
      const monthOnly = monthLabels.filter(label => !week.includes(label));
      expect(monthOnly.length).toBeGreaterThan(0);

      await app.press("range-week");
      expect(checkLabels(app, DATE_LABEL)).toEqual([...week]);
      expect(matchingLabels(app, CLOCK_LABEL)).toEqual([]);
      for (const stale of monthOnly) expect(app.texts()).not.toContain(stale);

      await app.press("range-custom");
      await app.press("range-fourHours");
      expect(JSON.parse(app.storage()["fixture.overview"]).granularity).toBe("hour");
      const fourHourLabels = checkLabels(app, CLOCK_LABEL);
      expect(fourHourLabels).toHaveLength(5);
      expect(matchingLabels(app, DATE_LABEL)).toEqual([]);

      await app.press("range-tenMinutes");
      expect(JSON.parse(app.storage()["fixture.overview"]).granularity).toBe("minute");
      const tenMinuteLabels = checkLabels(app, CLOCK_LABEL);
      expect(tenMinuteLabels).toHaveLength(11);
      expect(matchingLabels(app, DATE_LABEL)).toEqual([]);
      for (const stale of fourHourLabels) expect(app.texts()).not.toContain(stale);

      await app.press("range-hour");
      const hourLabels = checkLabels(app, CLOCK_LABEL);
      expect(matchingLabels(app, DATE_LABEL)).toEqual([]);
      expect(hourLabels[0]).not.toBe(tenMinuteLabels[0]);
      expect(hourLabels[hourLabels.length - 1]).toBe(tenMinuteLabels[tenMinuteLabels.length - 1]);
      expect(tenMinuteLabels).not.toContain(hourLabels[0]);

      await app.press("range-tenMinutes");
      expect(checkLabels(app, CLOCK_LABEL)).toEqual(tenMinuteLabels);
      expect(app.texts()).not.toContain(hourLabels[0]);

      await app.press("range-month");
      expect(checkLabels(app, DATE_LABEL)).toEqual(monthLabels);
      expect(matchingLabels(app, CLOCK_LABEL)).toEqual([]);
    }
  }
});

test("success rate and cache cost share the value row without clipping the legend at minimum size", async () => {
  for (const [locale, success, cache, input, results] of [
    ["zh-CN", "成功率 50.0%", "缓存读写 $0.01", "输入（非缓存）", "成功 1 / 失败 1"],
    ["en-US", "50.0% success", "Cache $0.01", "Uncached input", "1 succeeded / 1 failed"],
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
