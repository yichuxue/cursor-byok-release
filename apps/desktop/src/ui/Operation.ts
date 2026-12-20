import { batch, cleanup, signal } from "nsh";

export function createOperation<Input, Output>(
  perform: (input: Input) => Promise<Output>,
  stop: () => Promise<void>,
  isCancelled: (output: Output) => boolean,
) {
  const status = signal<"idle" | "running" | "completed" | "cancelled" | "failed">("idle");
  const result = signal<Output>();
  const cancelling = signal(false);
  const cancelFailed = signal(false);
  const running = () => status() === "running";
  let active = true;
  let generation = 0;
  cleanup(() => { active = false; });

  async function start(input: Input) {
    if (!active || running()) return;
    const operation = ++generation;
    batch(() => {
      result.set(undefined);
      cancelling.set(false);
      cancelFailed.set(false);
      status.set("running");
    });
    try {
      const output = await perform(input);
      if (!active || generation !== operation) return;
      batch(() => {
        cancelFailed.set(false);
        result.set(output);
        status.set(isCancelled(output) ? "cancelled" : "completed");
      });
    } catch {
      if (active && generation === operation) {
        batch(() => {
          cancelFailed.set(false);
          status.set("failed");
        });
      }
    } finally {
      if (active && generation === operation) cancelling.set(false);
    }
  }

  async function cancel() {
    if (!active || !running() || cancelling()) return;
    const operation = generation;
    cancelling.set(true);
    cancelFailed.set(false);
    try {
      await stop();
    } catch {
      if (active && generation === operation && running()) {
        cancelling.set(false);
        cancelFailed.set(true);
      }
    }
  }

  return { status, result, cancelling, cancelFailed, running, start, cancel,
    dismiss: () => { if (!running()) status.set("idle"); } };
}
