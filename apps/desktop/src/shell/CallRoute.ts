import type { CallRecord } from "cursor-byok/native";

export function deriveRoute(record: Pick<CallRecord, "providerType" | "runId" | "callId">): string {
  if (record.providerType === "cursor" || record.runId === "cursor-official" || record.callId.startsWith("cursor:")) {
    return "cursor_official";
  }
  if (record.callId.startsWith("auto-review-") || record.runId.startsWith("auto-review")) {
    return "agent_review";
  }
  if (record.callId.startsWith("commit-message-") || record.runId === "commit-message") {
    return "git_commit";
  }
  if (record.callId.startsWith("generate-image-") || record.runId === "generate-image") {
    return "image_gen";
  }
  if (record.callId.startsWith("web-search-") || record.runId === "web-search") {
    return "web_search";
  }
  if (record.callId.startsWith("model-test-") || record.runId.startsWith("model-test")) {
    return "model_test";
  }
  return "cursor_inference";
}
