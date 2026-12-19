import { signal, type StorageModule } from "nsh";

export function preference<Value extends string>(
  name: "language" | "theme" | "startup",
  choices: readonly { value: Value; label: () => string }[],
  apply: ((value: Value) => void) | undefined,
  storage: Pick<StorageModule, "getItem" | "setItem">,
) {
  const key = `settings.${name}`;
  const current = signal(choices[0].value);
  const failure = signal<"read" | "write">();
  const busy = signal(false);
  let revision = 0;
  let pending: Value | undefined;
  let writing: Promise<void> | undefined;

  async function read() {
    let timeout: number | undefined;
    try {
      return await Promise.race([
        storage.getItem(key),
        new Promise<never>((_, reject) => { timeout = setTimeout(reject, 1000); }),
      ]);
    } finally {
      clearTimeout(timeout);
    }
  }

  async function save() {
    try {
      while (pending !== undefined) {
        const value = pending;
        pending = undefined;
        try {
          await storage.setItem(key, value);
        } catch (error) {
          if (pending === undefined) throw error;
        }
      }
    } finally {
      writing = undefined;
    }
  }

  async function update(choice?: Value) {
    const request = ++revision;
    let operation: "read" | "write" = "write";
    busy.set(true);
    try {
      if (choice === undefined && writing) {
        await writing;
        if (request !== revision) return;
      }
      if (choice === undefined) operation = "read";
      const value = choice ?? await read();
      if (request !== revision) return;
      const selected = choices.find(option => option.value === value) ?? choices[0];
      if (choice === undefined || selected.value !== current()) {
        apply?.(selected.value);
        current.set(selected.value);
      }
      if (choice !== undefined) {
        pending = selected.value;
        writing ??= Promise.resolve().then(save);
        await writing;
      }
      if (request === revision) failure.set(undefined);
    } catch {
      if (request === revision) failure.set(operation);
    } finally {
      if (request === revision) busy.set(false);
    }
  }

  function retry() {
    const operation = failure();
    if (operation && !busy()) return update(operation === "write" ? current() : undefined);
  }

  return { name, choices, current, failure, busy, update, retry, pendingWrite: () => writing };
}
