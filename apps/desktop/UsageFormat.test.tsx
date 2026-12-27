import { expect, test } from "nsh/test";
import { callCost, estimatedCost, rate, subtotal, totalUsage } from "./src/screens/UsageFormat";

test("an unpriced call differs from a priced zero and partial estimates stay marked across one cent", () => {
  expect(estimatedCost(0, 1, 1)).toBe("—");
  expect(estimatedCost(0, 0, 1)).toBe("$0.00");
  expect(estimatedCost(0.0099, 1, 2)).toBe("<$0.01*");
  expect(estimatedCost(0.01, 1, 2)).toBe("$0.01*");
});

test("positive call costs below a millionth of a dollar never round down to free", () => {
  expect(callCost(0.0000001)).toBe("<$0.000001");
  expect(callCost(0.000001)).toBe("$0.000001");
  expect(callCost(0.00123)).toBe("$0.00123");
});

test("a cache hit rate needs a positive denominator even when there are no hits", () => {
  expect(rate(0, 0)).toBe("--");
  expect(rate(0, 3)).toBe("0.0%");
  expect(rate(2, 3)).toBe("66.7%");
});

test("zero tokens distinguish an empty period, missing usage and a partially measured zero", () => {
  expect(totalUsage({ totalTokens: 0, unknownTotalCalls: 0, measuredCalls: 0 })).toBe("0");
  expect(totalUsage({ totalTokens: 0, unknownTotalCalls: 1, measuredCalls: 0 })).toBe("—");
  expect(totalUsage({ totalTokens: 0, unknownTotalCalls: 1, measuredCalls: 1 })).toBe("0*");
  expect(subtotal(0, 0, 0)).toBe("0");
  expect(subtotal(0, 0, 1)).toBe("—");
  expect(subtotal(0, 1, 2)).toBe("0*");
});

test("partial totals and subtotals keep their marker in both compact and exact counts", () => {
  const day = { totalTokens: 12_345, unknownTotalCalls: 1, measuredCalls: 1 };
  expect(totalUsage(day)).toBe("12.3K*");
  expect(totalUsage(day, String)).toBe("12345*");
  expect(subtotal(1_234, 1, 2)).toBe("1.2K*");
  expect(subtotal(1_234, 1, 2, String)).toBe("1234*");
});
