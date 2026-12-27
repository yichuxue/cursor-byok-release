import { expect, open, test, type App } from "nsh/test";

async function openApp(options: {
  locale?: string;
  storage?: Record<string, string>;
} = {}): Promise<App> {
  const { locale = "zh-CN", storage } = options;
  return open("./src/fixtures/Desktop.tsx", {
    platform: "macos",
    width: 960,
    height: 760,
    locale,
    clock: {},
    clipboard: "unchanged",
    storage,
  });
}

test("dev build shows dev hint when manually checking for updates", async () => {
  const app = await openApp();
  await app.press("nav-settings");
  expect(app.shows("updater-card")).toBe(true);
  await app.press("updater-check");
  expect(app.texts().join(" ")).toContain("开发版不支持应用内更新");
});

test("installed build shows up-to-date toast when no newer version is published", async () => {
  const app = await openApp({
    storage: {
      "fixture.updater": JSON.stringify({ installed: true, version: "2.0.4", update: null }),
    },
  });
  await app.press("nav-settings");
  await app.press("updater-check");
  expect(app.shows("status-update-available")).toBe(false);
  expect(app.texts().join(" ")).toContain("已是最新版本");
});

test("available update lights up status bar badge, opens notes dialog, downloads, and restarts", async () => {
  const app = await openApp({
    storage: {
      "fixture.updater": JSON.stringify({
        installed: true,
        version: "2.0.4",
        update: {
          version: "2.0.5",
          notes: "新增渠道删除与自动更新",
          url: "https://cursor-byok.oss-cn-guangzhou.aliyuncs.com/2.0.5/cursor-byok-2.0.5-macos-aarch64.app.tar.gz",
          canInstall: true,
        },
      }),
    },
  });

  await app.press("status-version");
  expect(app.shows("status-update-available")).toBe(true);
  expect(app.shows("updater-dialog")).toBe(true);
  expect(app.texts().join(" ")).toContain("2.0.5");
  expect(app.texts().join(" ")).toContain("新增渠道删除与自动更新");

  await app.press("updater-dialog-install");
  const ops = JSON.parse(app.storage()["fixture.updaterOps"] ?? "[]") as string[];
  expect(ops).toEqual(["check", "download", "installAndRestart"]);
});

test("non-writable install opens manual download URL and check failures surface toast", async () => {
  const app = await openApp({
    locale: "en-US",
    storage: {
      "fixture.updater": JSON.stringify({
        installed: true,
        version: "2.0.4",
        update: {
          version: "2.0.5",
          notes: "Release notes",
          url: "https://cursor-byok.oss-cn-guangzhou.aliyuncs.com/2.0.5/cursor-byok-2.0.5-macos-aarch64.app.tar.gz",
          canInstall: false,
        },
      }),
    },
  });

  await app.press("nav-settings");
  await app.press("updater-check");
  expect(app.shows("updater-dialog-manual-hint")).toBe(true);
  await app.press("updater-dialog-install");
  const ops = JSON.parse(app.storage()["fixture.updaterOps"] ?? "[]") as string[];
  expect(ops).toContain("openUrl:https://cursor-byok.oss-cn-guangzhou.aliyuncs.com/2.0.5/cursor-byok-2.0.5-macos-aarch64.app.tar.gz");
});

test("release notes dialog renders Markdown cleanly for the active locale without raw markers", async () => {
  const bilingualNotes = [
    "# Cursor BYOK v3.0.2",
    "",
    "<!-- lang:zh-CN -->",
    "> 聚焦模型即时同步与日常管理体验。",
    "",
    "## 新增",
    "",
    "- **渠道与模型行内启停开关**：支持即时屏蔽，详见 `providers.json`。",
    "<!-- /lang:zh-CN -->",
    "",
    "---",
    "",
    "<!-- lang:en-US -->",
    "> Focused on live model sync and daily management.",
    "",
    "## Added",
    "",
    "- **Inline enable switches**: hide models immediately via `providers.json`.",
    "<!-- /lang:en-US -->",
  ].join("\n");

  for (const [locale, expected, excluded] of [
    ["zh-CN", ["聚焦模型即时同步与日常管理体验。", "新增", "渠道与模型行内启停开关", "providers.json"], ["Focused on live model sync", "Inline enable switches"]],
    ["en-US", ["Focused on live model sync and daily management.", "Added", "Inline enable switches", "providers.json"], ["聚焦模型即时同步", "渠道与模型行内启停开关"]],
  ] as const) {
    const app = await openApp({
      locale,
      storage: {
        "fixture.updater": JSON.stringify({
          installed: true,
          version: "3.0.1",
          update: {
            version: "3.0.2",
            notes: bilingualNotes,
            url: "https://cursor-byok.oss-cn-guangzhou.aliyuncs.com/3.0.2/cursor-byok-3.0.2-macos-aarch64.app.tar.gz",
            canInstall: true,
          },
        }),
      },
    });
    await app.press("status-version");
    expect(app.shows("updater-dialog-notes")).toBe(true);
    const rendered = app.texts().join(" ");
    for (const phrase of expected) expect(rendered).toContain(phrase);
    for (const phrase of excluded) expect(rendered).not.toContain(phrase);
    for (const raw of ["<!-- lang:", "<!-- /lang:", "## ", "**"]) {
      expect(rendered).not.toContain(raw);
    }
  }
});

function deferred<Value>() {
  let resolve!: (value: Value) => void;
  const promise = new Promise<Value>(complete => { resolve = complete; });
  return { promise, resolve };
}

test("download failure recovers dialog without restarting or retriggering and allows explicit retry", async () => {
  let downloadChecks = 0;
  let recordedOps: string[] = [];
  const firstDownload = deferred<string | null>();
  const updaterConfig = JSON.stringify({
    installed: true,
    version: "2.0.4",
    update: {
      version: "2.0.5",
      notes: "修复下载重试与状态恢复",
      url: "https://example.invalid/cursor-byok-2.0.5-macos-aarch64.app.tar.gz",
      canInstall: true,
    },
  });
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos", width: 960, height: 760, locale: "zh-CN", clock: {}, clipboard: "unchanged",
    modules: { nsh: {
      "Storage.getItem": async (key: string) => {
        if (key === "fixture.updater") return updaterConfig;
        if (key === "fixture.updaterDownloadError" && ++downloadChecks === 1) {
          return firstDownload.promise;
        }
        return null;
      },
      "Storage.setItem": (key: string, value: string) => {
        if (key === "fixture.updaterOps") recordedOps = JSON.parse(value) as string[];
        return null;
      },
    } },
  });

  await app.waitFor("status-version");
  await app.press("status-version");
  await app.waitFor("updater-dialog");

  const firstInstall = app.press("updater-dialog-install");
  await app.waitUntil(() => downloadChecks === 1);
  await app.waitFor("updater-dialog-progress");
  await app.waitUntil(() => recordedOps.length >= 2);
  expect(app.shows("updater-dialog-cancel")).toBe(true);
  expect(app.shows("updater-dialog-later")).toBe(false);
  expect(app.enabled("updater-dialog-install")).toBe(false);
  await expect(app.press("updater-dialog-install")).rejects.toMatchObject({ code: "ERR_NSH_TEST_DISABLED" });
  expect(recordedOps).toEqual(["check", "download"]);

  firstDownload.resolve("yes");
  await firstInstall;
  await app.waitFor("updater-error-toast");
  expect(app.shows("updater-dialog")).toBe(true);
  expect(app.shows("status-update-available")).toBe(true);
  expect(app.shows("updater-dialog-progress")).toBe(false);
  expect(app.shows("updater-dialog-installing")).toBe(false);
  expect(app.shows("updater-dialog-cancel")).toBe(false);
  expect(app.shows("updater-dialog-later")).toBe(true);
  expect(app.enabled("updater-dialog-install")).toBe(true);
  expect(app.accessibility("updater-error-toast")).toMatchObject({ role: "alert", name: "下载或安装更新失败，请重试。" });
  expect(recordedOps).toEqual(["check", "download"]);

  await app.wait(500);
  expect(recordedOps).toEqual(["check", "download"]);
  expect(app.shows("updater-dialog-installing")).toBe(false);

  await app.press("updater-dialog-install");
  await app.waitFor("updater-dialog-installing");
  await app.waitUntil(() => recordedOps.includes("installAndRestart"));
  expect(app.enabled("updater-dialog-install")).toBe(false);
  expect(app.enabled("updater-dialog-close")).toBe(false);
  expect(app.enabled("updater-dialog-later")).toBe(false);
  expect(recordedOps).toEqual(["check", "download", "download", "installAndRestart"]);
});
