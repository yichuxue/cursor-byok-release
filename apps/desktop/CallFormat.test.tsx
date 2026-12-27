import { expect, open, test } from "nsh/test";

const unknown = "The record does not show whether the request was sent or a response was received.";
const started = "Sending started, but no response was recorded. The provider may have received the request.";
const responded = "The provider responded. The response may be an error and does not imply success.";
const checkProvider = "Check with the provider before retrying; a duplicate charge is possible.";

async function checkGuidance(route: string, cases: [status: string, sendState: string, phase: string, advice: string | undefined][]) {
  const calls = cases.map(([status, sendState], index) => ({
    id: String(index), conversationId: "", route, status, sendState, httpStatus: null,
  }));
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 1120, height: 760, locale: "en-US", storage: { "fixture.calls": JSON.stringify(calls) },
  });
  await app.press("nav-calls");
  for (const [index, [, , phase, advice]] of cases.entries()) {
    await app.press(`call-status-${index}`);
    expect(app.texts()).toContain(phase);
    expect(app.accessibility("call-send-caution")?.name).toBe(advice);
    await app.keyboard.press("escape");
  }
}

test("official traces cannot prove a request was never sent but retain evidence of sending", async () => {
  await checkGuidance("cursor_official", [
    ["error", "failed_before_send", unknown, checkProvider],
    ["cancelled", "failed_before_send", unknown, checkProvider],
    ["interrupted", "send_started", started, checkProvider],
    ["cancelled", "response_received", responded, checkProvider],
  ]);
});

test("only a cancellation known to precede sending suggests starting a new call", async () => {
  await checkGuidance("cursor_inference", [
    ["cancelled", "failed_before_send", "The request was canceled before it was sent to the provider.", "If needed, start a new call manually."],
    ["cancelled", "send_started", started, checkProvider],
    ["cancelled", "response_received", responded, checkProvider],
    ["cancelled", "unrecognized", unknown, checkProvider],
  ]);
});

test("a running call still requires waiting after a response and a completed call never suggests retrying", async () => {
  await checkGuidance("cursor_inference", [
    ["running", "response_received", responded, "Wait for this request to finish; don’t resend it."],
    ["completed", "unknown", unknown, undefined],
  ]);
});
