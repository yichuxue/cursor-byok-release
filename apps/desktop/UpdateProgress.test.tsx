import { expect, test } from "nsh/test";
import { downloadProgress } from "./src/shell/UpdateProgress";

test("download percentages round normally but reach 100 only at or past the total", () => {
  for (const [received, percent] of [
    [1, 0],
    [124, 12],
    [125, 13],
    [995, 99],
    [996, 99],
    [1000, 100],
    [1200, 100],
  ] as const) {
    expect(downloadProgress({ received, total: 1000 })).toEqual({ received, total: 1000, percent });
  }
});

test("an unknown or invalid total keeps the received bytes and leaves the bar empty", () => {
  for (const total of [null, 0, -1, NaN, Infinity]) {
    expect(downloadProgress({ received: 1536, total })).toEqual({ received: 1536, total: null, percent: 0 });
  }
});

test("missing or invalid received bytes keep the downloading placeholder and an empty bar", () => {
  const placeholder = { received: null, total: null, percent: 0 };
  expect(downloadProgress(null)).toEqual(placeholder);
  for (const received of [0, -1, NaN, Infinity]) {
    expect(downloadProgress({ received, total: 1000 })).toEqual(placeholder);
  }
});
