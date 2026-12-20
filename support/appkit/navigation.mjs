import assert from "node:assert/strict";

const probes = [
  ["shell/Desktop", "startNavigation", "onPress={() => props.select(page())}",
    "onPress={() => { startNavigation(page().id); props.select(page()); }}"],
  ["screens/Overview", "dataLayout", 'testID="overview-metrics"',
    'onLayout={event => dataLayout("overview", event)}'],
  ["screens/Calls", "dataLayout", 'testID={`call-status-${props.call.id}`}',
    'onLayout={event => { if (props.call.id === "one") dataLayout("calls", event); }}'],
  ["screens/Models", "dataLayout", 'testID={`models-default-${props.row.id}`}',
    'onLayout={event => { if (props.row.id === "alpha") dataLayout("models", event); }}'],
  ["screens/Settings", "dataLayout", 'testID="cursor-proxy-card"',
    'onLayout={event => dataLayout("settings", event)}'],
];

export function instrument(readSource) {
  return probes.map(([component, probe, anchor, handler]) => {
    const path = `src/${component}.tsx`;
    const source = readSource(path);
    const parts = source.split(anchor);
    assert.equal(parts.length, 2, `${path} must contain exactly one ${anchor}`);
    const replacement = probe === "dataLayout" ? `${anchor} ${handler}` : handler;
    return [path, `import { ${probe} } from "../../Timing";\n${parts.join(replacement)}`];
  });
}

function distribution(values) {
  assert.ok(values.every(value => Number.isFinite(value) && value > 0));
  const sorted = values.toSorted((left, right) => left - right);
  const rank = quantile => Number(sorted[Math.ceil(sorted.length * quantile) - 1].toFixed(3));
  return { p50: rank(0.5), p95: rank(0.95), max: rank(1) };
}

export function navigationReport(output) {
  const matches = [...output.matchAll(/APPKIT_NAVIGATION=(\{[^\r\n]*\})/g)];
  assert.equal(matches.length, 1, "Expected one complete AppKit navigation report");
  const report = JSON.parse(matches[0][1]);
  const pages = ["calls", "models", "settings", "overview"];
  assert.equal(report.warmupRounds, 2);
  assert.equal(report.measuredRounds, 20);
  assert.ok(Number.isFinite(report.scaleFactor) && report.scaleFactor > 0);
  assert.ok(Array.isArray(report.samples));
  assert.equal(report.samples.length, report.measuredRounds * pages.length);
  for (const [index, sample] of report.samples.entries()) {
    assert.equal(sample.page, pages[index % pages.length]);
    assert.ok(sample.frameMs >= sample.layoutMs);
  }
  report.byPage = {};
  for (const page of pages) {
    const rows = report.samples.filter(sample => sample.page === page);
    report.byPage[page] = {
      layoutMs: distribution(rows.map(row => row.layoutMs)),
      frameMs: distribution(rows.map(row => row.frameMs)),
    };
  }
  return report;
}
