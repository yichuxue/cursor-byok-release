import { expect, test } from "nsh/test";
import { compact, subtotal, totalUsage } from "./src/screens/UsageFormat";

test("rounding carries a full unit only when a larger unit exists", () => {
  for (const [count, label] of [
    [999, "999"],
    [1_500, "1.5K"],
    [999_499, "999K"],
    [999_500, "1M"],
    [999_999, "1M"],
    [1_000_000, "1M"],
    [999_499_999, "999M"],
    [999_500_000, "1B"],
    [999_499_999_999, "999B"],
    [999_500_000_000, "1T"],
    [999_500_000_000_000, "1000T"],
  ] as const) {
    expect(compact(count)).toBe(label);
  }
});

test("a unit carry keeps partial and missing counts distinguishable", () => {
  expect(totalUsage({ totalTokens: 999_999, measuredCalls: 1, unknownTotalCalls: 1 })).toBe("1M*");
  expect(subtotal(999_999, 0, 2)).toBe("—");
  expect(subtotal(999_999, 2, 2)).toBe("1M");
});
