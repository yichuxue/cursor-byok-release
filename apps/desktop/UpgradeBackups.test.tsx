import { expect, open, test, type App } from "nsh/test";

function backups(length: number) {
  return JSON.stringify(Array.from({ length }, (_, index) => ({
    version: 1019 - index, createdAtMs: Date.UTC(2026, 11, 12, 9, 30, 0, 123) - index * 86_400_000, bytes: 8192 + index,
  })));
}

async function desktop(storage: Record<string, string> = {}, locale = "en-US", small = false) {
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: small ? 820 : 1120, height: small ? 558 : 1420, clock: {}, locale, storage,
  });
  await app.press("nav-settings");
  if (small) {
    const offset = app.layout("backups-panel")!.y - app.layout("settings-scroll")!.y;
    if (offset > 1) await app.scroll("settings-scroll", offset);
  }
  return app;
}

function readOnly(app: App) {
  for (const field of ["cleanupRequests", "tests", "exportQuery", "diagnosticDialog", "cursorWrites"]) {
    expect(app.storage()[`fixture.${field}`]).toBeUndefined();
  }
  expect(app.requests()).toHaveLength(0);
  expect(app.openedUrls()).toHaveLength(0);
  expect(app.dialogs()).toHaveLength(0);
}

test("the backup list reads only on demand, even after a global refresh and a storage preview", async () => {
  const app = await desktop({ "fixture.backups.2": backups(1) });
  await app.press("refresh");
  await app.press("storage-days-30");
  await app.press("storage-preview");
  const query = app.storage()["fixture.storageQuery"];
  expect(app.storage()["fixture.backupReads"]).toBeUndefined();
  expect(app.shows("backups-refresh")).toBe(false);
  await app.press("backups-open");
  expect(app.storage()["fixture.backupReads"]).toBe("1");
  expect(app.texts()).toContain("No matching upgrade backups found.");
  expect(app.shows("backups-pagination")).toBe(false);
  await app.press("refresh");
  expect(app.storage()["fixture.backupReads"]).toBe("1");
  await app.press("backups-refresh");
  expect(app.storage()["fixture.backupReads"]).toBe("2");
  expect(app.shows("backups-empty")).toBe(false);
  expect(app.accessibility("backups-time-0")?.name).toBe("2026-12-12 09:30:00.123");
  expect(app.accessibility("backups-version-0")?.name).toBe("1019");
  expect(app.accessibility("backups-bytes-0")?.name).toBe("8,192");
  expect(app.shows("backups-pagination")).toBe(false);
  await app.press("backups-close");
  expect(app.shows("backups-entry-0")).toBe(false);
  expect(app.storage()["fixture.storageQuery"]).toBe(query);
  expect(app.shows("storage-preview-result")).toBe(true);
  readOnly(app);
});

test("a long backup inventory pages locally in server order and refresh resets to the newest page", async () => {
  const app = await desktop({ "fixture.backups.1": backups(1000), "fixture.backups.2": backups(6) });
  await app.press("backups-open");
  expect(app.texts()).toContain("1–5 of 1,000");
  await app.hover("backups-pagination >> text:1");
  expect(app.viewStyle("backups-pagination >> role:button[1]")?.backgroundColor).toBe("#e6f5efff");
  expect(app.shows("backups-entry-4")).toBe(true);
  expect(app.shows("backups-entry-5")).toBe(false);
  expect(app.accessibility("backups-version-4")?.name).toBe("1015");
  await app.press("Next page");
  expect(app.texts()).toContain("6–10 of 1,000");
  expect(app.accessibility("backups-version-0")?.name).toBe("1014");
  await app.press("Previous page");
  expect(app.accessibility("backups-version-0")?.name).toBe("1019");
  await app.press("Next page");
  expect(app.storage()["fixture.backupReads"]).toBe("1");
  await app.press("backups-refresh");
  expect(app.texts()).toContain("1–5 of 6");
  await app.press("Next page");
  expect(app.texts()).toContain("6–6 of 6");
  expect(app.shows("backups-entry-1")).toBe(false);
  expect(app.storage()["fixture.backupReads"]).toBe("2");
  readOnly(app);
});

test("backup read errors and scan limits suppress outdated entries and only retry on request", async () => {
  const app = await desktop({ "fixture.backups.1": backups(1), "fixture.backups.2": "failure", "fixture.backups.3": "limit" });
  await app.press("backups-open");
  await app.press("backups-refresh");
  expect(app.shows("backups-entry-0")).toBe(false);
  expect(app.shows("backups-empty")).toBe(false);
  expect(app.accessibility("backups-status")?.role).toBe("alert");
  expect(app.texts().join(" ")).toContain("Could not read the backup list.");
  expect(app.texts().join(" ")).not.toContain("PRIVATE_BACKUP_PATH");
  expect(app.accessibility("backups-refresh")?.name).toBe("Retry");
  await app.wait(1500);
  expect(app.storage()["fixture.backupReads"]).toBe("2");
  await app.press("backups-refresh");
  expect(app.texts().join(" ")).toContain("The backup scan limit was exceeded.");
  expect(app.shows("backups-empty")).toBe(false);
  await app.press("backups-refresh");
  expect(app.shows("backups-empty")).toBe(true);
  expect(app.shows("backups-status")).toBe(false);
  expect(app.enabled("storage-preview")).toBe(true);
  readOnly(app);
});

test("late backup reads cannot repopulate a closed list, change a new page or affect a reopened window", async () => {
  for (const leave of ["collapse", "page", "window"]) {
    const app = await desktop({ "fixture.slowBackupRead": "1", "fixture.backups.1": leave === "page" ? "failure" : backups(2) });
    await app.press("backups-open");
    expect(app.texts()).toContain("Loading backup list…");
    expect(app.enabled("backups-refresh")).toBe(false);
    expect(app.enabled("storage-preview")).toBe(true);
    if (leave === "collapse") await app.press("backups-close");
    if (leave === "page") {
      await app.press("nav-calls");
      await app.press("nav-settings");
    }
    if (leave === "window") {
      await app.window("main").pressClose();
      await app.reopen();
      await app.press("nav-settings");
    }
    expect(app.shows("backups-open")).toBe(true);
    expect(app.storage()["fixture.backupReads"]).toBe("1");
    await app.press("backups-open");
    await app.wait(1500);
    expect(app.storage()["fixture.backupReads"]).toBe("2");
    expect(app.shows("backups-empty")).toBe(true);
    expect(app.shows("backups-status")).toBe(false);
    expect(app.shows("backups-entry-0")).toBe(false);
    readOnly(app);
  }
});

test("the three languages show the limits and only public metadata at minimum window size", async () => {
  const entries = JSON.parse(backups(6));
  entries[0] = {
    version: Number.MAX_SAFE_INTEGER, createdAtMs: 8_640_000_000_000_000, bytes: Number.MAX_SAFE_INTEGER,
    fileName: "PRIVATE_FILE_NAME", path: "PRIVATE_FILE_PATH",
  };
  for (const [locale, openLabel, warning, heading] of [
    ["zh-CN", "查看备份清单", "历史备份可能包含敏感信息。", "文件名中的时间（UTC）"],
    ["en-US", "View backup list", "Older backups may contain sensitive information.", "Time in filename (UTC)"],
    ["pt-BR", "Ver lista de backups", "Backups antigos podem conter dados sensíveis.", "Data e hora no nome (UTC)"],
  ]) {
    const app = await desktop({ "fixture.backups.1": JSON.stringify(entries) }, locale, true);
    expect(app.accessibility("backups-open")?.name).toBe(openLabel);
    await app.press("backups-open");
    expect(app.texts()).toContain(heading);
    expect(app.texts().join(" ")).toContain(warning);
    expect(app.texts().join(" ")).not.toContain("%{");
    expect(app.texts().join(" ")).not.toContain("PRIVATE_");
    expect(JSON.stringify(app.accessibility())).not.toContain("PRIVATE_");
    expect(app.accessibility("backups-version-0")?.name).toBe("9007199254740991");
    expect(app.accessibility("backups-bytes-0")?.name?.replace(/\D/g, "")).toBe("9007199254740991");
    expect(app.accessibility("backups-time-0")?.name).toBe("+275760-09-13 00:00:00.000");
    for (const target of ["backups-notice", "backups-refresh", "backups-close", "backups-entry-0", "backups-entry-4", "backups-pagination"]) {
      expect(app.layout(target)).toMatchObject({ hidden: false, clipped: false });
    }
    readOnly(app);
  }
});
