import { expect, open, test } from "nsh/test";

function desktop(storage?: Record<string, string>, locale = "en-US", width = 1120, height = 760) {
  return open("./src/fixtures/Desktop.tsx", { platform: "macos", locale, width, height, clock: {}, storage });
}

test("diagnostics is explicit, local, and uses a translated save dialog", async () => {
  const app = await desktop(undefined, "zh-CN");
  expect(app.storage()["fixture.diagnosticDialog"]).toBeUndefined();
  await app.press("nav-settings");
  expect(app.storage()["fixture.diagnosticDialog"]).toBeUndefined();
  expect(app.texts().join(" ")).toContain("不读取密钥");
  await app.press("diagnostics-save");
  expect(JSON.parse(app.storage()["fixture.diagnosticDialog"])).toEqual({ title: "保存本地诊断报告", saveLabel: "保存报告" });
  expect(app.texts().join(" ")).toContain("诊断报告已保存到 cursor-byok-diagnostics.json。");
  expect(app.storage()["fixture.tests"]).toBeUndefined();
  expect(app.storage()["fixture.exportQuery"]).toBeUndefined();
});

test("diagnostics can recover from a redacted error without changing gateway status", async () => {
  const app = await desktop({ "fixture.diagnosticFailure": "yes" });
  await app.press("nav-settings");
  await app.press("diagnostics-save");
  expect(app.texts().join(" ")).toContain("Could not generate diagnostics.");
  expect(app.texts().join(" ")).not.toContain("PRIVATE_DIAGNOSTIC_ERROR");
  expect(app.accessibility("diagnostics-status")?.role).toBe("alert");
  expect(app.enabled("cursor-toggle")).toBe(true);
  await app.press("diagnostics-save");
  expect(app.texts().join(" ")).toContain("Saved the diagnostic report to cursor-byok-diagnostics.json.");
});

test("canceling the save dialog leaves no report and allows another attempt", async () => {
  const app = await desktop({ "fixture.diagnosticDialogCancel": "yes" });
  await app.press("nav-settings");
  await app.press("diagnostics-save");
  expect(app.texts()).toContain("Diagnostics canceled. The destination file is unchanged.");
  expect(app.storage()["fixture.diagnosticSaved"]).toBeUndefined();
  expect(app.enabled("diagnostics-save")).toBe(true);
});

test("diagnostics remains cancelable across pages and window recreation", async () => {
  const app = await desktop({ "fixture.slowDiagnostics": "yes" });
  await app.press("nav-settings");
  await app.press("diagnostics-save");
  expect(app.enabled("diagnostics-save")).toBe(false);
  await app.press("nav-models");
  await app.window("main").pressClose();
  await app.reopen();
  await app.press("nav-settings");
  await app.press("diagnostics-cancel");
  expect(app.texts()).toContain("Diagnostics canceled. The destination file is unchanged.");
  expect(app.storage()["fixture.cancelDiagnostics"]).toBe("done");
  expect(app.storage()["fixture.diagnosticSaved"]).toBeUndefined();
  expect(app.storage()["fixture.tests"]).toBeUndefined();
});

test("canceling diagnostics preserves a concurrent call export", async () => {
  const app = await desktop({ "fixture.slowDiagnostics": "yes", "fixture.slowExport": "yes" });
  await app.press("nav-calls");
  await app.press("calls-export");
  await app.press("nav-settings");
  await app.press("diagnostics-save");
  await app.press("diagnostics-cancel");
  await app.press("nav-calls");
  expect(app.texts()).toContain("Choosing a location or exporting…");
  expect(app.storage()["fixture.cancelExport"]).toBeUndefined();
  await app.press("calls-export-cancel");
  expect(app.texts()).toContain("Export canceled. The destination file is unchanged.");
});

test("a failed diagnostic cancellation is redacted and retryable", async () => {
  const app = await desktop({ "fixture.slowDiagnostics": "yes", "fixture.cancelDiagnosticsFailure": "yes" });
  await app.press("nav-settings");
  await app.press("diagnostics-save");
  await app.press("diagnostics-cancel");
  expect(app.texts()).toContain("Could not cancel diagnostics. Try canceling again.");
  expect(app.texts().join(" ")).not.toContain("PRIVATE_DIAGNOSTIC_CANCEL_ERROR");
  expect(app.enabled("diagnostics-cancel")).toBe(true);
  await app.press("diagnostics-cancel");
  expect(app.texts()).toContain("Diagnostics canceled. The destination file is unchanged.");
});

test("a diagnostic failure replaces an earlier cancellation error", async () => {
  const app = await desktop({ "fixture.slowDiagnostics": "yes", "fixture.cancelDiagnosticsFailure": "yes", "fixture.diagnosticFailureAfterCancel": "yes" });
  await app.press("nav-settings");
  await app.press("diagnostics-save");
  await app.press("diagnostics-cancel");
  await app.wait(1600);
  expect(app.texts().join(" ")).toContain("Could not generate diagnostics.");
  expect(app.texts()).not.toContain("Could not cancel diagnostics. Try canceling again.");
  expect(app.enabled("diagnostics-save")).toBe(true);
});

test("an old cancellation result cannot change the next diagnostic report", async () => {
  const app = await desktop({ "fixture.slowDiagnostics": "yes", "fixture.delayedDiagnosticCancelFailure": "yes" });
  await app.press("nav-settings");
  await app.press("diagnostics-save");
  await app.press("diagnostics-cancel");
  expect(app.texts()).toContain("Diagnostics canceled. The destination file is unchanged.");
  await app.press("diagnostics-save");
  await app.wait(900);
  expect(app.texts()).toContain("Choosing a location or generating diagnostics…");
  expect(app.texts()).not.toContain("Could not cancel diagnostics. Try canceling again.");
  expect(app.enabled("diagnostics-cancel")).toBe(true);
  await app.press("diagnostics-cancel");
  expect(app.texts()).toContain("Diagnostics canceled. The destination file is unchanged.");
});

test("diagnostics labels and results remain accessible at minimum size in every language", async () => {
  for (const [locale, label, title] of [
    ["zh-CN", "保存诊断报告", "保存本地诊断报告"],
    ["en-US", "Save diagnostic report", "Save local diagnostic report"],
    ["pt-BR", "Salvar relatório de diagnóstico", "Salvar relatório de diagnóstico local"],
  ]) {
    const app = await desktop(undefined, locale, 820, 558);
    await app.press("nav-settings");
    const offset = app.layout("diagnostics-save")!.y - app.layout("settings-scroll")!.y - 24;
    if (offset > 0) await app.scroll("settings-scroll", offset);
    expect(app.layout("diagnostics-save")).toMatchObject({ hidden: false, clipped: false });
    expect(app.accessibility("diagnostics-save")?.name).toBe(label);
    await app.press("diagnostics-save");
    expect(JSON.parse(app.storage()["fixture.diagnosticDialog"])).toMatchObject({ title });
    expect(app.texts().join(" ")).toContain("cursor-byok-diagnostics.json");
    expect(app.texts().join(" ")).not.toContain("%{");
    expect(app.texts().join(" ")).not.toContain("diagnostics.generate");
  }
});
