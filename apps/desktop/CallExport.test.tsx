import { expect, open, test } from "nsh/test";

function desktop(storage?: Record<string, string>, locale = "en-US", width = 1120, height = 760) {
  return open("./src/fixtures/Desktop.tsx", { platform: "macos", locale, width, height, storage });
}

test("call export captures the filters and includes every history page", async () => {
  const app = await desktop({ "fixture.history": "55" });
  await app.press("nav-calls");
  await app.press("calls-pagination >> text:2");
  await app.press("calls-export");
  expect(JSON.parse(app.storage()["fixture.exportQuery"])).toMatchObject({ page: 2, pageSize: 20, status: "all", search: "", routes: [] });
  expect(JSON.parse(app.storage()["fixture.exportIds"])).toHaveLength(55);
  expect(app.texts()).toContain("Saved 55 calls and 3 attempts to cursor-byok-calls.json.");
  expect(app.shows("calls-export-reasons")).toBe(false);
  await app.press("calls-export-dismiss");
  expect(app.shows("calls-export-status")).toBe(false);
  await app.press("calls-filter-error");
  await app.type("calls-search", "thread-b");
  await app.wait(200);
  await app.press("calls-export");
  expect(JSON.parse(app.storage()["fixture.exportQuery"])).toMatchObject({ page: 1, status: "error", search: "thread-b" });
  expect(JSON.parse(app.storage()["fixture.exportIds"])).toEqual(["two"]);
});

test("call export preserves the exact overview scope and translated source filter", async () => {
  const app = await desktop(undefined, "zh-CN");
  await app.press("overview-view-calls");
  const query = JSON.parse(app.storage()["fixture.callQuery"]);
  await app.type("calls-search", "Cursor 推理");
  await app.wait(200);
  await app.press("calls-export");
  expect(JSON.parse(app.storage()["fixture.exportQuery"])).toMatchObject({ scope: query.scope, search: "cursor 推理", routes: ["cursor_agents_window", "cursor_inference"] });
  expect(JSON.parse(app.storage()["fixture.exportIds"])).toEqual(["one"]);
  expect(JSON.parse(app.storage()["fixture.exportDialog"])).toEqual({ title: "导出调用元数据", saveLabel: "保存导出" });
});

test("call export errors stay redacted and a later export can succeed", async () => {
  const app = await desktop({ "fixture.exportFailure": "yes" });
  await app.press("nav-calls");
  await app.press("calls-export");
  expect(app.texts()).toContain("Export failed. The destination file is unchanged. Check the save location and try again.");
  expect(app.shows("calls-export-reasons")).toBe(false);
  expect(app.texts().join(" ")).not.toContain("PRIVATE_EXPORT_ERROR");
  expect(app.enabled("calls-export")).toBe(true);
  await app.press("calls-export");
  expect(app.texts()).toContain("Saved 3 calls and 3 attempts to cursor-byok-calls.json.");
});

test("call export remains cancelable after changing pages and reopening the window", async () => {
  const app = await desktop({ "fixture.slowExport": "yes" }, "en-US");
  await app.press("nav-calls");
  await app.press("calls-export");
  expect(app.enabled("calls-export")).toBe(false);
  expect(app.shows("calls-export-cancel")).toBe(true);
  await app.press("nav-models");
  await app.window("main").pressClose();
  await app.reopen();
  await app.press("nav-calls");
  await app.press("calls-export-cancel");
  expect(app.storage()["fixture.cancelExport"]).toBe("done");
  expect(app.texts()).toContain("Export canceled. The destination file is unchanged.");
  expect(app.enabled("calls-export")).toBe(true);
  expect(app.storage()["fixture.tests"]).toBeUndefined();
});

test("a failed cancellation remains retryable and never displays internal errors", async () => {
  const app = await desktop({ "fixture.slowExport": "yes", "fixture.cancelExportFailure": "yes" });
  await app.press("nav-calls");
  await app.press("calls-export");
  await app.press("calls-export-cancel");
  expect(app.texts()).toContain("Could not cancel the export. Try canceling again.");
  expect(app.accessibility("calls-export-status")?.role).toBe("alert");
  expect(app.texts().join(" ")).not.toContain("PRIVATE_CANCEL_ERROR");
  expect(app.enabled("calls-export-cancel")).toBe(true);
  await app.press("calls-export-cancel");
  expect(app.texts()).toContain("Export canceled. The destination file is unchanged.");
});

test("an export failure clears an earlier cancellation error", async () => {
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", locale: "en-US", width: 1120, height: 760, clock: {},
    storage: { "fixture.slowExport": "yes", "fixture.cancelExportFailure": "yes", "fixture.exportFailureAfterCancel": "yes" },
  });
  await app.press("nav-calls");
  await app.press("calls-export");
  await app.press("calls-export-cancel");
  expect(app.texts()).toContain("Could not cancel the export. Try canceling again.");
  await app.wait(1600);
  expect(app.texts()).toContain("Export failed. The destination file is unchanged. Check the save location and try again.");
  expect(app.texts()).not.toContain("Could not cancel the export. Try canceling again.");
  expect(app.shows("calls-export-cancel")).toBe(false);
  expect(app.enabled("calls-export")).toBe(true);
  expect(app.accessibility("calls-export-status")?.role).toBe("alert");
});

test("a late cancellation failure cannot replace the next export status", async () => {
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", locale: "en-US", width: 1120, height: 760, clock: {},
    storage: { "fixture.slowExport": "yes", "fixture.delayedCancelFailure": "yes" },
  });
  await app.press("nav-calls");
  await app.press("calls-export");
  await app.press("calls-export-cancel");
  expect(app.texts()).toContain("Export canceled. The destination file is unchanged.");
  await app.press("calls-export");
  await app.wait(900);
  expect(app.texts()).toContain("Choosing a location or exporting…");
  expect(app.texts()).not.toContain("Could not cancel the export. Try canceling again.");
  expect(app.enabled("calls-export-cancel")).toBe(true);
  await app.press("calls-export-cancel");
  expect(app.texts()).toContain("Export canceled. The destination file is unchanged.");
  expect(app.texts().join(" ")).not.toContain("PRIVATE_CANCEL_ERROR");
});

test("truncated exports report the call and attempt omissions in every language at minimum size", async () => {
  for (const [locale, partial, calls, attempts] of [
    ["zh-CN", "导出已截断。", "达到 100,000 次调用上限", "每次调用最多导出 100 次尝试"],
    ["en-US", "Export truncated.", "The export reached 100,000 calls", "Only 100 attempts per call are exported"],
    ["pt-BR", "Exportação truncada.", "Limite de 100.000 chamadas atingido", "São exportadas até 100 tentativas por chamada"],
  ]) {
    const app = await desktop({ "fixture.exportTruncated": "yes" }, locale, 820, 558);
    await app.press("nav-calls");
    expect(app.layout("calls-export")).toMatchObject({ hidden: false, clipped: false });
    await app.press("calls-export");
    expect(app.texts().join(" ")).toContain(partial);
    expect(app.accessibility("calls-export-status")?.name).toContain("3");
    expect(app.accessibility("calls-export-reasons")?.name).toContain(calls);
    expect(app.accessibility("calls-export-reasons")?.name).toContain(attempts);
    expect(app.layout("calls-export-status")).toMatchObject({ hidden: false, clipped: false });
    expect(app.layout("calls-export-reasons")).toMatchObject({ hidden: false, clipped: false });
    expect(app.layout("calls-export-dismiss")).toMatchObject({ hidden: false, clipped: false });
    expect(app.accessibility("calls-export-status")?.role).toBe("alert");
    expect(app.texts().join(" ")).not.toContain("%{");
    await app.press("calls-export-dismiss");
    expect(app.shows("calls-export-reasons")).toBe(false);
    expect(app.enabled("calls-export")).toBe(true);
  }
});

test("an oversized first record reports zero written calls and points to history in every language", async () => {
  for (const [locale, summary, advice] of [
    ["zh-CN", "匹配 3 次调用，cursor-byok-calls.json 中未写入调用记录", "调用明细"],
    ["en-US", "Of 3 matching calls, none were written to cursor-byok-calls.json", "request log"],
    ["pt-BR", "Das 3 chamadas encontradas, nenhuma foi salva em cursor-byok-calls.json", "histórico de solicitações"],
  ]) {
    const app = await desktop({ "fixture.exportReasons": JSON.stringify(["record_bytes"]) }, locale, 820, 558);
    await app.press("nav-calls");
    await app.press("calls-export");
    expect(JSON.parse(app.storage()["fixture.exportIds"])).toEqual([]);
    expect(app.accessibility("calls-export-status")?.name).toContain(summary);
    expect(app.accessibility("calls-export-status")?.role).toBe("alert");
    expect(app.accessibility("calls-export-reasons")?.name).toContain("256 KiB");
    expect(app.accessibility("calls-export-reasons")?.name).toContain(advice);
    expect(app.layout("calls-export-reasons")).toMatchObject({ hidden: false, clipped: false });
    expect(app.layout("calls-export-dismiss")).toMatchObject({ hidden: false, clipped: false });
    expect(app.texts().join(" ")).not.toContain("%{");
  }
});

test("export warnings explain only the matching limits and suppress raw or repeated reason codes", async () => {
  for (const { reasons, summary, advice } of [
    { reasons: ["bytes", "PRIVATE_REASON", "bytes"], summary: "Saved 2 of 3 calls and 2 attempts.",
      advice: "The file would exceed 64 MiB. Narrow the filters and export in batches." },
    { reasons: ["attempts_per_call"], summary: "Saved 3 of 3 calls and 3 attempts. Another 3 attempts",
      advice: "Only 100 attempts per call are exported. See the request log for the rest." },
    { reasons: ["PRIVATE_REASON", "__proto__"], summary: "Saved 2 of 3 calls and 2 attempts.",
      advice: "The reason for truncation is unknown. Check the exported file." },
  ]) {
    const app = await desktop({ "fixture.exportReasons": JSON.stringify(reasons) }, "en-US", 820, 558);
    await app.press("nav-calls");
    await app.press("calls-export");
    expect(app.accessibility("calls-export-status")?.name).toContain(summary);
    expect(app.accessibility("calls-export-reasons")?.name).toBe(advice);
    expect(app.texts().join(" ")).not.toContain("PRIVATE_REASON");
    expect(app.texts().join(" ")).not.toContain("__proto__");
    expect(app.enabled("calls-export")).toBe(true);
  }
});

test("the system save dialog can be canceled without leaving a failure state", async () => {
  const app = await desktop({ "fixture.exportDialogCancel": "yes", "fixture.exportTruncated": "yes" });
  await app.press("nav-calls");
  await app.press("calls-export");
  expect(app.texts()).toContain("Export canceled. The destination file is unchanged.");
  expect(app.shows("calls-export-reasons")).toBe(false);
  expect(app.storage()["fixture.exportIds"]).toBeUndefined();
  expect(app.enabled("calls-export")).toBe(true);
});
