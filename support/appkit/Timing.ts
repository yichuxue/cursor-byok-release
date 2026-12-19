import { Storage } from "nsh";

let sequence = 0;
let active: { page: string; started: number } | undefined;

export function startNavigation(page: string) {
  if (active) throw new Error(`Missing navigation layout for ${active.page}`);
  active = { page, started: performance.now() };
}

export function dataLayout(page: string, event: { bounds: { size: { width: number; height: number } } }) {
  if (!active || active.page !== page) return;
  const { width, height } = event.bounds.size;
  if (width <= 0 || height <= 0) return;
  const { started } = active;
  const layoutMs = performance.now() - started;
  active = undefined;
  const key = `fixture.navigation.${++sequence}`;
  requestAnimationFrame(timestamp => {
    const frameMs = timestamp - started;
    void Storage.setItem(key, JSON.stringify({ page, layoutMs, frameMs }));
  });
}
