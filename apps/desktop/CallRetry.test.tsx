import { expect, open, test } from "nsh/test";

async function calls(locale: string, storage?: Record<string, string>) {
  const app = await open("./src/fixtures/Desktop.tsx", { platform: "macos", width: 820, height: 558, locale, storage });
  await app.press("nav-calls");
  return app;
}

test("retry advice follows terminal status and send evidence in all three minimum windows", async () => {
  for (const [locale, retry, running] of [
    ["zh-CN", "修正配置后可手动重试。", "请等待调用结束，不要重复发送。"],
    ["en-US", "Fix the configuration, then retry manually.", "Wait for this request to finish; don’t resend it."],
    ["pt-BR", "Corrija a configuração e tente novamente manualmente.", "Aguarde a solicitação terminar; não a reenvie."],
  ]) {
    const app = await calls(locale);
    await app.press("call-status-two");
    expect(app.accessibility("call-send-caution")?.name).toBe(retry);
    expect(app.layout("call-send-caution")).toMatchObject({ hidden: false, clipped: false });
    await app.keyboard.press("escape");
    await app.press("call-status-three");
    expect(app.accessibility("call-send-caution")?.name).toBe(running);
    expect(app.layout("call-send-caution")).toMatchObject({ hidden: false, clipped: false });
    await app.keyboard.press("escape");
    await app.press("call-status-one");
    expect(app.shows("call-send-caution")).toBe(false);
    expect(app.storage()["fixture.tests"]).toBeUndefined();
  }
});

test("cancellation before sending needs no configuration fix in any language", async () => {
  for (const [locale, phase, advice] of [
    ["zh-CN", "请求在发送前已取消，未发往服务商。", "如有需要，可手动发起新调用。"],
    ["en-US", "The request was canceled before it was sent to the provider.", "If needed, start a new call manually."],
    ["pt-BR", "A solicitação foi cancelada antes do envio ao provedor.", "Se necessário, inicie uma nova chamada manualmente."],
  ]) {
    const app = await calls(locale, { "fixture.calls": JSON.stringify([{
      id: "before", conversationId: "", route: "model_test", status: "cancelled", sendState: "failed_before_send",
      selectionReason: "test_target", responseModelId: null,
      httpStatus: null, ttftMs: null, inputTokens: -1, outputTokens: -1, totalTokens: null, estimatedCostUsd: -1,
    }]) });
    await app.press("call-status-before");
    expect(app.accessibility("call-send-phase")?.name).toBe(phase);
    expect(app.accessibility("call-send-caution")?.name).toBe(advice);
    for (const id of ["call-send-phase", "call-send-caution"]) {
      expect(app.layout(id)).toMatchObject({ hidden: false, clipped: false });
    }
    expect(app.storage()["fixture.attemptReads"]).toBeUndefined();
    expect(app.storage()["fixture.tests"]).toBeUndefined();
  }
});

test("cancellation alone does not prove the provider never received a request", async () => {
  const app = await calls("en-US", { "fixture.calls": JSON.stringify([
    { id: "unknown", route: "cursor_editor", sendState: "unknown" },
    { id: "sending", route: "external_api", sendState: "send_started" },
    { id: "answered", route: "agent_review", sendState: "response_received" },
    { id: "official", route: "cursor_official", sendState: "failed_before_send" },
  ].map(row => ({ ...row, conversationId: "", status: "cancelled" }))) });
  for (const id of ["unknown", "sending", "answered", "official"]) {
    await app.press(`call-status-${id}`);
    expect(app.accessibility("call-send-phase")?.name).not.toContain("before it was sent");
    expect(app.accessibility("call-send-caution")?.name).toContain("Check with the provider");
    await app.keyboard.press("escape");
  }
  expect(app.storage()["fixture.tests"]).toBeUndefined();
});

test("uncertain and official traces never imply a safe retry", async () => {
  for (const [locale, caution, unknown] of [
    ["zh-CN", "重试前请向服务商核实；可能重复计费。", "记录不足，无法判断是否已发送或收到响应。"],
    ["en-US", "Check with the provider before retrying; a duplicate charge is possible.", "The record does not show whether the request was sent or a response was received."],
    ["pt-BR", "Confirme com o provedor antes de tentar novamente; pode haver cobrança duplicada.", "O registro não indica se a solicitação foi enviada ou se houve resposta."],
  ]) {
    const app = await calls(locale, { "fixture.unknownUsage": "yes", "fixture.official": "yes" });
    await app.press("id:call-status-cursor:one");
    expect(app.accessibility("call-send-phase")?.name).toBe(unknown);
    expect(app.accessibility("call-send-caution")?.name).toBe(caution);
    expect(app.layout("call-send-caution")).toMatchObject({ hidden: false, clipped: false });
    await app.keyboard.press("escape");
    await app.press("call-status-two");
    expect(app.accessibility("call-send-caution")?.name).toBe(caution);
    expect(app.texts()).not.toContain(locale === "zh-CN" ? "修正配置后可手动重试。" : locale === "pt-BR" ? "Corrija a configuração e tente novamente manualmente." : "Fix the configuration, then retry manually.");
  }
});

test("a received provider error warns before any further retry in every language", async () => {
  for (const [locale, phase, caution] of [
    ["zh-CN", "已收到服务商响应。响应可能是错误，不能据此判断调用成功。", "重试前请向服务商核实；可能重复计费。"],
    ["en-US", "The provider responded. The response may be an error and does not imply success.", "Check with the provider before retrying; a duplicate charge is possible."],
    ["pt-BR", "O provedor respondeu. A resposta pode indicar um erro e não garante sucesso.", "Confirme com o provedor antes de tentar novamente; pode haver cobrança duplicada."],
  ]) {
    const app = await calls(locale, { "fixture.failed": "yes" });
    await app.press("nav-settings");
    await app.press("settings-test");
    await app.press("settings-send");
    await app.press("nav-calls");
    await app.press("calls-filter-error");
    await app.press("call-status-test-1");
    expect(app.accessibility("call-send-phase")?.name).toBe(phase);
    expect(app.accessibility("call-send-caution")?.name).toBe(caution);
    expect(app.layout("call-send-caution")).toMatchObject({ hidden: false, clipped: false });
    expect(app.storage()["fixture.tests"]).toBe(JSON.stringify(["alpha"]));
  }
});
