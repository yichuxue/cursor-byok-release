import { effect, signal, untracked } from "nsh";
import { expect, test } from "nsh/test";
import { createOperation } from "./src/ui/Operation";

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: Error) => void;
  const promise = new Promise<T>((ok, fail) => { resolve = ok; reject = fail; });
  return { promise, resolve, reject };
}

function setup() {
  const runs: ReturnType<typeof deferred<string>>[] = [];
  const stops: ReturnType<typeof deferred<void>>[] = [];
  const mounted = signal(true);
  function mount() {
    return createOperation(
      async (_: string) => { const run = deferred<string>(); runs.push(run); return run.promise; },
      async () => { const stop = deferred<void>(); stops.push(stop); return stop.promise; },
      result => result === "cancelled",
    );
  }
  let op!: ReturnType<typeof mount>;
  effect(() => { if (mounted()) op = untracked(mount); });
  return { op, runs, stops, dispose: () => mounted.set(false) };
}

test("a late cancellation failure cannot disable a new operation or its own cancel button", async () => {
  const { op, runs, stops, dispose } = setup();
  const first = op.start("first");
  const cancelling = op.cancel();
  await op.start("duplicate");
  await op.cancel();
  expect(runs.length).toBe(1);
  expect(stops.length).toBe(1);
  runs[0].resolve("saved");
  await first;
  expect(op.status()).toBe("completed");

  const next = op.start("next");
  const currentCancel = op.cancel();
  stops[0].reject(new Error("old attempt"));
  await cancelling;
  expect(op.running()).toBe(true);
  expect(op.cancelling()).toBe(true);
  expect(op.cancelFailed()).toBe(false);
  stops[1].resolve();
  await currentCancel;
  runs[1].resolve("cancelled");
  await next;
  expect(op.status()).toBe("cancelled");
  expect(op.cancelling()).toBe(false);
  dispose();
});

test("a failed stop is retryable until the operation settles", async () => {
  const { op, runs, stops, dispose } = setup();
  const work = op.start("first");
  const failed = op.cancel();
  stops[0].reject(new Error("stop failed"));
  await failed;
  expect(op.running()).toBe(true);
  expect(op.cancelling()).toBe(false);
  expect(op.cancelFailed()).toBe(true);
  const retry = op.cancel();
  expect(op.cancelFailed()).toBe(false);
  stops[1].resolve();
  await retry;
  runs[0].resolve("saved");
  await work;
  expect(op.status()).toBe("completed");
  expect(op.result()).toBe("saved");
  dispose();
});
