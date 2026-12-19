import { expect, open, test } from "nsh/test";

async function calls(locale: string, storage?: Record<string, string>) {
  const app = await open("./src/fixtures/Desktop.tsx", { platform: "macos", width: 820, height: 558, locale, storage });
  await app.press("nav-calls");
  return app;
}

test("call details show only the recorded selection basis in all three minimum windows", async () => {
  const reasons = [
    ["run_binding", "使用 Cursor 握手绑定的 ID", "ID bound by the Cursor handshake", "ID vinculado no handshake do Cursor"],
    ["invocation_model", "推理调用明确指定与握手相同的 ID", "Inference specified the same ID as the handshake", "A inferência especificou o mesmo ID do handshake"],
    ["client_alias", "握手别名唯一匹配", "Unique handshake alias match", "Correspondência única do alias do handshake"],
    ["public_name", "外部 API 唯一公开名", "Unique public name in the external API", "Nome público único na API externa"],
    ["test_target", "测试指定目标", "Model specified for the test", "Modelo indicado para o teste"],
    ["commit_setting", "Git 提交设置", "Git commit settings", "Configurações de commit do Git"],
    ["prepared_run", "服务端本轮已绑定模型", "Model already bound by the server for this turn", "Modelo já vinculado pelo servidor neste turno"],
  ];
  for (const [locale, title, column] of [["zh-CN", "选模依据", 1], ["en-US", "Model selection", 2], ["pt-BR", "Seleção do modelo", 3]] as const) {
    for (const reason of reasons) {
      const app = await calls(locale, { "fixture.selectionReason": reason[0] });
      const reads = app.storage()["fixture.callReads"];
      await app.press("call-status-one");
      expect(app.texts()).toContain(title);
      expect(app.accessibility("call-selection-reason")?.name).toBe(reason[column]);
      for (const field of ["tab-details", "requested", "selection-reason", "reported", "request-parameters-hint", "estimated-cost"]) {
        expect(app.layout(`call-${field}`)).toMatchObject({ hidden: false, clipped: false });
      }
      expect(app.storage()["fixture.callReads"]).toBe(reads);
      for (const key of ["attemptReads", "priceReads", "tests", "discoveries"]) expect(app.storage()[`fixture.${key}`]).toBeUndefined();
    }
  }
});

test("selection evidence never follows another record or leaks unknown codes", async () => {
  const app = await calls("en-US", { "fixture.selectionReason": "UNRECOGNIZED_REASON" });
  await app.press("call-status-one");
  expect(app.accessibility("call-selection-reason")?.name).toBe("—");
  expect(app.texts().join(" ")).not.toContain("UNRECOGNIZED_REASON");
  await app.keyboard.press("escape");
  await app.press("call-status-two");
  expect(app.accessibility("call-selection-reason")?.name).toBe("Unique public name in the external API");
  await app.press("call-tab-identifiers");
  expect(app.shows("call-selection-reason")).toBe(false);
  await app.keyboard.press("escape");
  await app.press("call-status-three");
  expect(app.accessibility("call-selection-reason")?.name).toBe("—");
});

test("official Cursor traces have no local model selection basis", async () => {
  const app = await calls("en-US", { "fixture.official": "yes", "fixture.selectionReason": "run_binding" });
  await app.press("id:call-status-cursor:one");
  expect(app.accessibility("call-selection-reason")?.name).toBe("—");
  expect(app.texts()).not.toContain("ID bound by the Cursor handshake");
});
