import { expect, open, test } from "nsh/test";
import { truncationReasonKeys } from "./src/screens/CallExport";

function desktop(storage?: Record<string, string>, locale = "en-US") {
  return open("./src/fixtures/Desktop.tsx", {
    platform: "macos",
    width: 820,
    height: 558,
    locale,
    storage,
    clock: {},
  });
}

test("truncation warnings retain known order, deduplicate, and fall back without exposing raw reason codes", () => {
  expect(truncationReasonKeys([])).toEqual(["log.exportReasonUnknown"]);
  expect(truncationReasonKeys(["future_limit"])).toEqual(["log.exportReasonUnknown"]);
  expect(truncationReasonKeys(["record_bytes", "attempts_per_call", "record_bytes"])).toEqual([
    "log.exportReasonRecord",
    "log.exportReasonAttempts",
  ]);
  expect(truncationReasonKeys(["future_a", "calls", "future_b", "bytes", "calls"])).toEqual([
    "log.exportReasonCalls",
    "log.exportReasonBytes",
    "log.exportReasonUnknown",
  ]);
});

test("export warnings preserve known advice order and append one unknown warning when unrecognized reasons appear", async () => {
  for (const [locale, bytesAdvice, unknownAdvice] of [
    [
      "en-US",
      "The file would exceed 64 MiB. Narrow the filters and export in batches.",
      "The reason for truncation is unknown. Check the exported file.",
    ],
    [
      "zh-CN",
      "文件将超过 64 MiB。请缩小筛选范围分批导出。",
      "无法确定截断原因。请核对导出的文件。",
    ],
  ]) {
    const app = await desktop({ "fixture.exportReasons": JSON.stringify(["bytes", "PRIVATE_REASON", "bytes"]) }, locale);
    await app.press("nav-calls");
    await app.press("calls-export");
    expect(app.accessibility("calls-export-status")?.role).toBe("alert");
    expect(app.accessibility("calls-export-reasons")?.name).toBe(`${bytesAdvice}\n${unknownAdvice}`);
    expect(app.texts().join(" ")).not.toContain("PRIVATE_REASON");
    expect(app.texts().join(" ")).not.toContain("%{");
    expect(app.enabled("calls-export")).toBe(true);
  }
});
