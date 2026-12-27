import { expect, test } from "nsh/test";
import { deriveRoute } from "./src/shell/CallRoute";

const call = (callId: string, runId = "run-1", providerType = "custom") => ({ providerType, runId, callId });

test("deriveRoute classifies image generation, web search, existing sources, and defaults", () => {
  expect(deriveRoute(call("generate-image-123"))).toBe("image_gen");
  expect(deriveRoute(call("call-1", "generate-image"))).toBe("image_gen");
  expect(deriveRoute(call("web-search-123"))).toBe("web_search");
  expect(deriveRoute(call("call-1", "web-search"))).toBe("web_search");
  expect(deriveRoute(call("auto-review-1"))).toBe("agent_review");
  expect(deriveRoute(call("call-1", "auto-review:tc-1"))).toBe("agent_review");
  expect(deriveRoute(call("commit-message-1"))).toBe("git_commit");
  expect(deriveRoute(call("call-1", "commit-message"))).toBe("git_commit");
  expect(deriveRoute(call("model-test-1"))).toBe("model_test");
  expect(deriveRoute(call("call-1", "model-test"))).toBe("model_test");
  expect(deriveRoute(call("call-1"))).toBe("cursor_inference");
});

test("deriveRoute ignores near-prefix identifiers and preserves cursor_official precedence", () => {
  for (const record of [
    call("generate-image"),
    call("generate-images-1", "generate-image-extra"),
    call("web-search"),
    call("web-searcher-1", "web-search-extra"),
    call("commit-message", "commit-message-extra"),
  ]) {
    expect(deriveRoute(record)).toBe("cursor_inference");
  }
  expect(deriveRoute(call("generate-image-1", "generate-image", "cursor"))).toBe("cursor_official");
  expect(deriveRoute(call("web-search-1", "cursor-official"))).toBe("cursor_official");
  expect(deriveRoute(call("cursor:1", "generate-image"))).toBe("cursor_official");
  expect(deriveRoute(call("cursor:2", "web-search"))).toBe("cursor_official");
});
