import { expect, test } from "nsh/test";
import { callExportMetadata } from "./src/shell/CallExportMetadata";

const publicRow = {
  id: "call-1", conversationId: "session-1", route: "cursor_inference",
  model: "model-a", responseModelId: "model-a-v2", protocol: "openai-chat",
  selectionReason: "run_binding", reasoningEffort: "high", fast: false, contextWindowTokens: 8192,
  status: "error", sendState: "response_received", httpStatus: 429,
  createdMs: 1000, durationMs: 90, ttftMs: 40,
  inputTokens: 30, freshInputTokens: 23, cacheReadTokens: 5, cacheWriteTokens: 2,
  outputTokens: 8, totalTokens: 38,
  inputPerMillion: 1, outputPerMillion: 4, cacheReadPerMillion: 0.2, cacheWritePerMillion: 1.5,
  estimatedCostUsd: 0.000059,
};

const publicRecord = {
  callId: "call-1", runId: "run-1", conversationId: "session-1", providerCallIndex: 2,
  modelHash: "custom:example/model-a", providerType: "custom", requestType: "openai-chat",
  modelId: "model-a", displayName: "Model A", reasoningEffort: "high", fast: false,
  status: "error" as const, httpStatus: 429, errorKind: "provider", finishReason: null,
  createdAtMs: 1000, requestStartedAtMs: 1003, responseHeadersAtMs: 1015,
  firstEventAtMs: 1020, firstValidResponseAtMs: 1030, firstTextAtMs: 1040, finishedAtMs: 1090,
  queueMs: 3, responseHeadersMs: 12, ttftMs: 40, ttfrMs: 30, durationMs: 90,
  inputTokens: 30, contextInputTokens: 30, cacheReadTokens: 5, cacheWriteTokens: 2,
  outputTokens: 8, reasoningTokens: 6, totalTokens: 38, estimatedCostUsd: 0.000059,
  messageCount: 11, toolCount: 4, requestBytes: 512, responseBytes: 128, responseChunkCount: 7,
  detailed: true, requestTruncated: false, responseTruncated: true,
};

function entry() {
  return {
    row: {
      ...publicRow,
      destination: "PRIVATE_DESTINATION/path?token=PRIVATE_QUERY",
      errorMessage: "PRIVATE_ROW_ERROR",
      futureRowField: "PRIVATE_ROW_FIELD",
    },
    record: {
      ...publicRecord,
      errorMessage: "PRIVATE_RECORD_ERROR",
      providerUrl: "https://example.invalid/provider?key=PRIVATE_PROVIDER",
      requestUrl: "https://example.invalid/request?token=PRIVATE_REQUEST",
      request: { headersJson: "PRIVATE_HEADERS", bodyJson: "PRIVATE_BODY" },
      chunks: [{ data: "PRIVATE_RESPONSE" }],
      attachments: ["PRIVATE_ATTACHMENT"],
      futureRecordField: { value: "PRIVATE_RECORD_FIELD" },
    },
  };
}

test("serialized call metadata includes only the public row and record fields and leaves local details intact", () => {
  const source = entry();
  const json = JSON.stringify(callExportMetadata(source));
  expect(json).not.toContain("PRIVATE_");
  expect(JSON.parse(json)).toEqual({ ...publicRow, record: publicRecord });
  expect(source).toEqual(entry());
});

test("export distinguishes measured zero and free pricing from missing usage, cost and timing", () => {
  const { row, record } = entry();
  const exported = callExportMetadata({
    row: {
      ...row, durationMs: -1, ttftMs: 0, inputTokens: -1, freshInputTokens: null,
      outputTokens: 0, cacheReadTokens: 0, cacheWriteTokens: null, totalTokens: null,
      inputPerMillion: 0, outputPerMillion: null, estimatedCostUsd: -1,
    },
    record: {
      ...record, durationMs: null, ttftMs: 0, inputTokens: null, contextInputTokens: null,
      outputTokens: 0, cacheReadTokens: 0, cacheWriteTokens: null, totalTokens: null,
      requestBytes: 0, estimatedCostUsd: null,
    },
  });
  expect(JSON.parse(JSON.stringify(exported))).toMatchObject({
    durationMs: null, ttftMs: 0, inputTokens: null, freshInputTokens: null,
    outputTokens: 0, cacheReadTokens: 0, cacheWriteTokens: null, totalTokens: null,
    inputPerMillion: 0, outputPerMillion: null, estimatedCostUsd: null,
    record: {
      durationMs: null, ttftMs: 0, inputTokens: null, contextInputTokens: null,
      outputTokens: 0, cacheReadTokens: 0, cacheWriteTokens: null, totalTokens: null,
      requestBytes: 0, estimatedCostUsd: null,
    },
  });
  const free = callExportMetadata({
    row: { ...row, estimatedCostUsd: 0 },
    record: { ...record, estimatedCostUsd: 0 },
  });
  expect(free).toMatchObject({ estimatedCostUsd: 0, record: { estimatedCostUsd: 0 } });
});
