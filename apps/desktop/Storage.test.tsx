import { expect, open, test } from "nsh/test";

function desktop(storage?: Record<string, string>, locale = "en-US", width = 1120, height = 760) {
  return open("./src/fixtures/Desktop.tsx", { platform: "macos", locale, width, height, clock: {}, storage });
}

async function preview(options: { mode?: string; result?: string; days?: 0 | 30 | 90 | 365; all?: boolean } = {}) {
  const app = await desktop({
    "fixture.cleanupPreview": options.mode ?? "ready", "fixture.cleanupResult": options.result ?? "success",
  }, "en-US", 1120, 1420);
  await app.press("nav-settings");
  if (options.all) await app.press("storage-scope-all");
  if (options.days !== 0) await app.press(`storage-days-${options.days ?? 30}`);
  await app.press("storage-preview");
  return app;
}

test("storage impact is explicit and read only with independent summary counts", async () => {
  const app = await desktop();
  await app.press("nav-settings");
  expect(app.storage()["fixture.storageQuery"]).toBeUndefined();
  await app.press("storage-preview");
  expect(JSON.parse(app.storage()["fixture.storageQuery"])).toEqual({ scope: "details" });
  expect(app.texts()).toContain("Read-only preview complete. No data was deleted.");
  expect(app.texts()).toContain("3 matching calls · 2 matching traces");
  expect(app.accessibility("storage-affected-calls")?.name).toBe("0");
  expect(app.accessibility("storage-affected-attempts")?.name).toBe("0");
  expect(app.accessibility("storage-affected-traces")?.name).toBe("0");
  expect(app.accessibility("storage-affected-requests")?.name).toBe("2");
  expect(app.accessibility("storage-affected-responseChunks")?.name).toBe("4");
  expect(app.accessibility("storage-affected-artifacts")?.name).toBe("3");
  expect(app.accessibility("storage-affected-blobs")?.name).toBe("1");
  expect(app.accessibility("storage-logical-bytes")?.name).toBe("8,192 logical content bytes");
  expect(app.accessibility("storage-active")?.role).toBe("alert");
  expect(app.texts().join(" ")).toContain("This does not measure reclaimable disk space.");
  expect(app.storage()["fixture.tests"]).toBeUndefined();
  expect(app.storage()["fixture.exportQuery"]).toBeUndefined();
  expect(app.storage()["fixture.diagnosticDialog"]).toBeUndefined();
  expect(app.accessibility("settings-records")?.name).toBe("1,234 calls · 47 traces");
});

test("all statistics scope shows summary rows without deleting calls", async () => {
  const app = await desktop();
  await app.press("nav-settings");
  await app.press("storage-scope-all");
  expect(app.storage()["fixture.storageQuery"]).toBeUndefined();
  await app.press("storage-preview");
  expect(app.accessibility("storage-affected-calls")?.name).toBe("3");
  expect(app.accessibility("storage-affected-attempts")?.name).toBe("2");
  expect(app.accessibility("storage-affected-traces")?.name).toBe("2");
  await app.press("nav-calls");
  expect(app.texts()).toContain("alpha-1");
  expect(app.texts()).toContain("beta-2");
});

test("changing the cutoff invalidates the previous preview and a new snapshot keeps zero values", async () => {
  const app = await desktop();
  await app.press("nav-settings");
  await app.press("storage-preview");
  await app.press("storage-days-30");
  expect(app.shows("storage-preview-result")).toBe(false);
  expect(JSON.parse(app.storage()["fixture.storageQuery"])).toEqual({ scope: "details" });
  await app.press("storage-preview");
  const month = JSON.parse(app.storage()["fixture.storageQuery"]);
  expect(typeof month.beforeMs).toBe("number");
  expect(app.accessibility("storage-affected-requests")?.name).toBe("0");
  expect(app.accessibility("storage-logical-bytes")?.name).toBe("0 logical content bytes");
  expect(app.accessibility("storage-active")?.role).toBeUndefined();
  expect(app.texts().join(" ")).toContain(" UTC, excluding that instant.");
  await app.press("storage-days-90");
  await app.press("storage-preview");
  const quarter = JSON.parse(app.storage()["fixture.storageQuery"]);
  expect(month.beforeMs - quarter.beforeMs).toBe(60 * 86_400_000);
  await app.press("storage-days-0");
  await app.press("storage-preview");
  expect(JSON.parse(app.storage()["fixture.storageQuery"])).toEqual({ scope: "details" });
});

test("a pending storage preview preserves its selection across pages and window recreation", async () => {
  const app = await desktop({ "fixture.slowStorage": "yes" });
  await app.press("nav-settings");
  await app.press("storage-scope-all");
  await app.press("storage-days-365");
  await app.press("storage-preview");
  const query = app.storage()["fixture.storageQuery"];
  expect(app.enabled("storage-preview")).toBe(false);
  expect(app.enabled("storage-scope-details")).toBe(false);
  expect(app.enabled("storage-days-0")).toBe(false);
  await app.press("nav-models");
  await app.window("main").pressClose();
  await app.reopen();
  await app.press("nav-settings");
  expect(app.storage()["fixture.storageQuery"]).toBe(query);
  expect(app.accessibility("storage-scope-all")?.checked).toBe("true");
  expect(app.accessibility("storage-days-365")?.checked).toBe("true");
  await app.press("storage-cancel");
  expect(app.texts()).toContain("Preview canceled. Data is unchanged.");
  expect(app.storage()["fixture.cancelStorage"]).toBe("done");
  expect(app.enabled("storage-preview")).toBe(true);
});

test("storage failures are redacted and retryable without changing gateway state", async () => {
  const app = await desktop({ "fixture.storageFailure": "yes" });
  await app.press("nav-settings");
  await app.press("storage-preview");
  expect(app.texts().join(" ")).toContain("Could not read storage impact.");
  expect(app.texts().join(" ")).not.toContain("PRIVATE_STORAGE_ERROR");
  expect(app.accessibility("storage-status")?.role).toBe("alert");
  expect(app.enabled("cursor-toggle")).toBe(true);
  await app.press("storage-preview");
  expect(app.texts()).toContain("Read-only preview complete. No data was deleted.");
});

test("canceling storage preview preserves concurrent diagnostics and call export", async () => {
  const app = await desktop({ "fixture.slowStorage": "yes", "fixture.slowDiagnostics": "yes", "fixture.slowExport": "yes" });
  await app.press("nav-calls");
  await app.press("calls-export");
  await app.press("nav-settings");
  await app.press("diagnostics-save");
  await app.press("storage-preview");
  await app.press("storage-cancel");
  expect(app.texts()).toContain("Choosing a location or generating diagnostics…");
  expect(app.storage()["fixture.cancelDiagnostics"]).toBeUndefined();
  expect(app.storage()["fixture.cancelExport"]).toBeUndefined();
  await app.press("diagnostics-cancel");
  await app.press("nav-calls");
  expect(app.texts()).toContain("Choosing a location or exporting…");
  await app.press("calls-export-cancel");
});

test("storage cancellation errors can be retried and do not expose native errors", async () => {
  const app = await desktop({ "fixture.slowStorage": "yes", "fixture.cancelStorageFailure": "yes" });
  await app.press("nav-settings");
  await app.press("storage-preview");
  await app.press("storage-cancel");
  expect(app.texts()).toContain("Could not cancel the preview. Try canceling again.");
  expect(app.texts().join(" ")).not.toContain("PRIVATE_STORAGE_CANCEL_ERROR");
  expect(app.enabled("storage-cancel")).toBe(true);
  await app.press("storage-cancel");
  expect(app.texts()).toContain("Preview canceled. Data is unchanged.");
});

test("a terminal storage failure supersedes an earlier cancellation failure", async () => {
  const app = await desktop({ "fixture.slowStorage": "yes", "fixture.cancelStorageFailure": "yes", "fixture.storageFailureAfterCancel": "yes" });
  await app.press("nav-settings");
  await app.press("storage-preview");
  await app.press("storage-cancel");
  await app.wait(1600);
  expect(app.texts().join(" ")).toContain("Could not read storage impact.");
  expect(app.texts()).not.toContain("Could not cancel the preview. Try canceling again.");
  expect(app.enabled("storage-preview")).toBe(true);
});

test("late cancellation errors cannot alter a newer storage preview", async () => {
  const app = await desktop({ "fixture.slowStorage": "yes", "fixture.delayedStorageCancelFailure": "yes" });
  await app.press("nav-settings");
  await app.press("storage-preview");
  await app.press("storage-cancel");
  await app.press("storage-preview");
  await app.wait(900);
  expect(app.texts()).toContain("Reading storage impact…");
  expect(app.texts()).not.toContain("Could not cancel the preview. Try canceling again.");
  expect(app.enabled("storage-cancel")).toBe(true);
  await app.press("storage-cancel");
});

test("storage preview explains retained attachments and shared data at minimum size", async () => {
  for (const [locale, label, retained] of [
    ["zh-CN", "预览影响", "保留 1 项 · 旧版附件及共享、关联或另有用途的数据"],
    ["en-US", "Preview impact", "Items kept (1) · Legacy attachments and data shared, linked or used elsewhere"],
    ["pt-BR", "Ver impacto", "Itens mantidos (1) · Anexos de versões anteriores e dados compartilhados, vinculados ou com outros usos"],
  ]) {
    const app = await desktop(undefined, locale, 820, 558);
    await app.press("nav-settings");
    const previewOffset = app.layout("storage-preview")!.y - app.layout("settings-scroll")!.y - 24;
    if (previewOffset > 0) await app.scroll("settings-scroll", previewOffset);
    expect(app.accessibility("storage-preview")?.name).toBe(label);
    expect(app.layout("storage-preview")).toMatchObject({ hidden: false, clipped: false });
    await app.press("storage-preview");
    expect(app.texts().join(" ")).not.toContain("%{");
    expect(app.texts().join(" ")).not.toContain("storage.preview");
    expect(app.shows("storage-preview-result")).toBe(true);
    const offset = app.layout("storage-preview-result")!.y - app.layout("settings-scroll")!.y;
    if (offset > 1) await app.scroll("settings-scroll", offset);
    expect(app.layout(`text:${retained}`)).toMatchObject({ hidden: false, clipped: false });
  }
});

test("cleanup explains why entire history, empty ranges, active records and missing approvals are blocked", async () => {
  for (const [mode, reason] of [
    ["ready", "Entire history is for preview only. To clean up records, select a cutoff of 30, 90 or 365 days ago."],
    ["empty", "No records to clean up in this range."],
    ["active", "This range includes active records."],
    ["activeAttempt", "This range includes active records."],
    ["activeTrace", "This range includes active records."],
    ["missing", "The preview expired or the data changed."],
    ["blank", "The preview expired or the data changed."],
  ]) {
    const app = await preview({ mode, days: mode === "ready" ? 0 : 30 });
    expect(app.accessibility("storage-blocked")?.name).toContain(reason);
    expect(app.shows("storage-prepare")).toBe(false);
    expect(app.shows("storage-confirm")).toBe(false);
    expect(app.storage()["fixture.cleanupRequests"]).toBeUndefined();
  }
});

test("a different cutoff from the one requested cannot be approved", async () => {
  const app = await preview({ mode: "mismatch" });
  expect(app.accessibility("storage-status")?.role).toBe("alert");
  expect(app.shows("storage-preview-result")).toBe(false);
  expect(app.shows("storage-prepare")).toBe(false);
  expect(app.storage()["fixture.cleanupRequests"]).toBeUndefined();
});

test("cleanup requires a second action for the exact scope, cutoff and affected rows, including zero-byte records", async () => {
  const app = await preview({ mode: "zeroBytes", days: 90 });
  const query = JSON.parse(app.storage()["fixture.storageQuery"]);
  const cutoff = new Date(query.beforeMs).toISOString().replace("T", " ").replace("Z", " UTC");
  expect(app.shows("storage-confirm")).toBe(false);
  await app.press("storage-prepare");
  await app.keyboard.press("enter");
  expect(app.storage()["fixture.cleanupRequests"]).toBeUndefined();
  expect(app.accessibility("storage-result-scope")?.name).toBe("Detailed content only");
  expect(app.accessibility("storage-cutoff")?.name).toContain(cutoff);
  expect(app.accessibility("storage-affected-calls")?.name).toBe("0");
  expect(app.accessibility("storage-affected-requests")?.name).toBe("2");
  expect(app.accessibility("storage-logical-bytes")?.name).toBe("0 logical content bytes");
  expect(app.accessibility("storage-warning")?.role).toBe("alert");
  expect(app.texts().join(" ")).toContain("You cannot undo it. Settings and Cursor conversations stay unchanged. Cleanup may not free disk space.");
  await app.press("storage-back");
  expect(app.shows("storage-confirm")).toBe(false);
  await app.press("storage-prepare");
  await app.press("storage-scope-all");
  expect(app.shows("storage-preview-result")).toBe(false);
  await app.press("storage-preview");
  await app.press("storage-prepare");
  expect(app.accessibility("storage-result-scope")?.name).toBe("All statistics records");
  expect(app.accessibility("storage-affected-calls")?.name).toBe("3");
  await app.press("storage-days-365");
  expect(app.shows("storage-confirm")).toBe(false);
  expect(app.storage()["fixture.cleanupRequests"]).toBeUndefined();
  await app.press("storage-preview");
  await app.press("storage-prepare");
  await app.press("storage-confirm");
  expect(JSON.parse(app.storage()["fixture.cleanupRequests"])).toEqual([3]);
  expect(app.texts().join(" ")).not.toContain("cleanup-3");
  expect(JSON.stringify(app.storage())).not.toContain("cleanup-3");
});

test("changing pages or closing the window discards a pending confirmation", async () => {
  const app = await preview();
  await app.press("storage-prepare");
  await app.press("nav-calls");
  await app.press("nav-settings");
  expect(app.shows("storage-confirm")).toBe(false);
  await app.press("storage-prepare");
  await app.window("main").pressClose();
  await app.reopen();
  await app.press("nav-settings");
  expect(app.shows("storage-confirm")).toBe(false);
  expect(app.shows("storage-prepare")).toBe(true);
  expect(app.storage()["fixture.cleanupRequests"]).toBeUndefined();
});

test("the two-minute cleanup deadline starts at preview and requires a new preview after expiry", async () => {
  const app = await preview();
  await app.clock!.fastForward(119_000);
  await app.press("storage-prepare");
  expect(app.shows("storage-confirm")).toBe(true);
  await app.wait(1500);
  expect(app.shows("storage-preview-result")).toBe(false);
  expect(app.texts()).toContain("The preview expired or the data changed. Preview again.");
  expect(app.storage()["fixture.cleanupRequests"]).toBeUndefined();
  await app.press("storage-preview");
  await app.press("storage-prepare");
  await app.press("storage-confirm");
  expect(JSON.parse(app.storage()["fixture.cleanupRequests"])).toEqual([2]);
  expect(app.accessibility("settings-records")?.name).toBe("1,234 calls · 47 traces");
});

test("a stale or failed cleanup consumes consent, redacts errors and never retries automatically", async () => {
  for (const [result, message] of [
    ["stale", "The preview expired or the data changed. Preview again."],
    ["failed", "Could not confirm the cleanup result. Preview again. Cleanup will not retry automatically."],
  ]) {
    const app = await preview({ result, all: true });
    await app.press("storage-prepare");
    await app.press("storage-confirm");
    expect(app.accessibility("storage-cleanup-status")?.role).toBe("alert");
    expect(app.texts()).toContain(message);
    expect(app.texts().join(" ")).not.toContain("PRIVATE_CLEANUP_ERROR");
    expect(app.shows("storage-prepare")).toBe(false);
    expect(app.shows("storage-confirm")).toBe(false);
    await app.press("refresh");
    await app.wait(1500);
    expect(JSON.parse(app.storage()["fixture.cleanupRequests"])).toEqual([1]);
    expect(app.accessibility("settings-records")?.name).toBe("1,234 calls · 47 traces");
    await app.press("storage-preview");
    expect(app.shows("storage-confirm")).toBe(false);
    await app.press("storage-prepare");
    await app.press("storage-confirm");
    expect(JSON.parse(app.storage()["fixture.cleanupRequests"])).toEqual([1, 2]);
  }
});

test("one approved cleanup runs across navigation and refreshes the record counts from a gateway event", async () => {
  const app = await preview({ result: "slow", days: 365, all: true });
  await app.press("storage-prepare");
  await app.press("storage-confirm");
  expect(app.texts()).toContain("Cleaning up…");
  expect(app.shows("storage-prepare")).toBe(false);
  expect(app.shows("storage-confirm")).toBe(false);
  expect(app.enabled("storage-preview")).toBe(false);
  expect(app.enabled("storage-scope-details")).toBe(false);
  expect(app.enabled("storage-days-30")).toBe(false);
  await app.press("nav-models");
  await app.press("nav-settings");
  expect(app.enabled("storage-preview")).toBe(false);
  expect(app.accessibility("settings-records")?.name).toBe("1,234 calls · 47 traces");
  await app.wait(1500);
  expect(app.texts()).toContain("Cleanup complete for the previewed records.");
  expect(app.enabled("storage-preview")).toBe(true);
  expect(app.shows("storage-preview-result")).toBe(false);
  expect(app.accessibility("settings-records")?.name).toBe("1,231 calls · 45 traces");
  expect(JSON.parse(app.storage()["fixture.cleanupRequests"])).toEqual([1]);
});

test("minimum-size cleanup separates the destructive button from the preview click in all languages", async () => {
  for (const [locale, prepare, cancel, confirm] of [
    ["zh-CN", "准备清理", "取消", "永久清理"], ["en-US", "Review cleanup", "Cancel", "Delete permanently"],
    ["pt-BR", "Revisar limpeza", "Cancelar", "Excluir permanentemente"],
  ]) {
    const app = await desktop({ "fixture.cleanupPreview": "ready" }, locale, 820, 558);
    await app.press("nav-settings");
    const previewOffset = app.layout("storage-preview")!.y - app.layout("settings-scroll")!.y - 24;
    if (previewOffset > 0) await app.scroll("settings-scroll", previewOffset);
    await app.press("storage-days-30");
    await app.press("storage-preview");
    const offset = app.layout("storage-preview-result")!.y - app.layout("settings-scroll")!.y;
    if (offset > 1) await app.scroll("settings-scroll", offset);
    const original = app.layout("storage-prepare")!;
    expect(app.accessibility("storage-prepare")?.name).toBe(prepare);
    await app.press("storage-prepare");
    expect(app.accessibility("storage-back")?.name).toBe(cancel);
    expect(app.accessibility("storage-confirm")?.name).toBe(confirm);
    expect(original.x + original.width).toBeLessThan(app.layout("storage-confirm")!.x);
    for (const target of ["storage-result-scope", "storage-cutoff", "storage-warning", "storage-back", "storage-confirm"]) {
      expect(app.layout(target)).toMatchObject({ hidden: false, clipped: false });
    }
    expect(app.texts().join(" ")).not.toContain("%{");
    expect(app.storage()["fixture.cleanupRequests"]).toBeUndefined();
  }
});
