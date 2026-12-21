import { expect, open, test, type App } from "nsh/test";

async function openSettings(options: {
  locale?: string;
  height?: number;
  storage?: Record<string, string>;
} = {}): Promise<App> {
  const { locale = "zh-CN", height = 960, storage } = options;
  const app = await open("./src/fixtures/Desktop.tsx", {
    platform: "macos",
    width: 820,
    height,
    locale,
    clock: {},
    clipboard: "unchanged",
    storage,
  });
  await app.press("nav-settings");
  await app.press("settings-tab-proxy");
  return app;
}

test("remote SSH card configures, updates outdated port, prioritizes Cursor hosts, and removes hosts with toast feedback", async () => {
  const app = await openSettings({
    storage: {
      "fixture.observed": "editor",
      "fixture.remoteSshHosts": JSON.stringify([
        { alias: "gitee", hostname: "gitee.com", forwardedPort: null, status: "unconfigured", cursorUsed: false },
        { alias: "new_server", hostname: "192.168.1.104", forwardedPort: null, status: "unconfigured", cursorUsed: true },
        { alias: "legacy_box", hostname: "10.0.0.5", forwardedPort: 40000, status: "outdated", cursorUsed: false },
      ]),
    },
  });

  expect(app.shows("remote-ssh-card")).toBe(true);
  expect(app.accessibility("remote-ssh-port")?.name).toBe(":49152");
  expect(app.accessibility("remote-ssh-status-legacy_box")?.name).toBe("端口过期 :40000");
  expect(app.accessibility("remote-ssh-status-new_server")?.name).toBe("未配置");
  expect(app.shows("remote-ssh-cursor-badge-new_server")).toBe(true);
  expect(app.shows("remote-ssh-cursor-badge-gitee")).toBe(false);

  const visibleTexts = app.texts();
  expect(visibleTexts.indexOf("legacy_box")).toBeLessThan(visibleTexts.indexOf("new_server"));
  expect(visibleTexts.indexOf("new_server")).toBeLessThan(visibleTexts.indexOf("gitee"));

  await app.press("remote-ssh-configure-new_server");
  expect(app.accessibility("remote-ssh-status-new_server")?.name).toContain("49152");
  expect(app.accessibility("remote-ssh-configure-new_server")?.name).toBe("重配 new_server");
  expect(app.texts().join(" ")).toContain("new_server");
  expect(app.shows("remote-ssh-remove-new_server")).toBe(true);
  expect(app.shows("remote-ssh-cursor-badge-new_server")).toBe(true);

  await app.press("remote-ssh-configure-legacy_box");
  expect(app.accessibility("remote-ssh-status-legacy_box")?.name).toContain("49152");

  await app.press("remote-ssh-remove-new_server");
  expect(app.accessibility("remote-ssh-status-new_server")?.name).toBe("未配置");
  expect(app.shows("remote-ssh-remove-new_server")).toBe(false);
  expect(app.texts().join(" ")).toContain("已移除 new_server");
});

test("remote SSH surfaces localized toast errors and supports local-only removal", async () => {
  const app = await openSettings({
    locale: "en-US",
    storage: {
      "fixture.observed": "editor",
      "fixture.remoteSshHosts": JSON.stringify([
        { alias: "prod_host", hostname: "203.0.113.10", forwardedPort: 49152, status: "configured", cursorUsed: true },
      ]),
      "fixture.remoteSshConfigureError": "remote ssh auth failed",
      "fixture.remoteSshRemoveLocalOnly": "yes",
    },
  });

  expect(app.accessibility("remote-ssh-configure-prod_host")?.name).toBe("Sync prod_host");
  await app.press("remote-ssh-configure-prod_host");
  expect(app.texts().join(" ")).toContain("Key-based SSH login to prod_host failed");

  await app.press("remote-ssh-remove-prod_host");
  expect(app.accessibility("remote-ssh-status-prod_host")?.name).toBe("Not configured");
  expect(app.texts().join(" ")).toContain("remote host was unreachable");
  expect(app.texts().join(" ")).not.toContain("%{");
  expect(app.texts().join(" ")).not.toContain("remoteSsh.");
});

test("remote SSH surfaces AcceptEnv rejection and dedicated remove failure copy", async () => {
  for (const [locale, envMessage, removeMessage, configureFallback] of [
    [
      "zh-CN",
      "远端 sshd 未放行 LC_* 环境变量",
      "移除 shared_box 失败，请检查 ~/.ssh/config 权限后重试。",
      "配置 shared_box 失败",
    ],
    [
      "en-US",
      "remote sshd blocked LC_* variables",
      "Could not remove shared_box. Check ~/.ssh/config permissions and try again.",
      "Remote SSH setup for shared_box failed",
    ],
  ]) {
    const app = await openSettings({
      locale,
      storage: {
        "fixture.observed": "editor",
        "fixture.remoteSshHosts": JSON.stringify([
          { alias: "shared_box", hostname: "10.1.0.2", forwardedPort: 49152, status: "configured", cursorUsed: false },
        ]),
        "fixture.remoteSshConfigureError": "remote ssh env rejected",
        "fixture.remoteSshRemoveError": "remote ssh failed",
      },
    });

    await app.press("remote-ssh-configure-shared_box");
    expect(app.accessibility("remote-ssh-toast")?.name).toContain(envMessage);

    await app.press("remote-ssh-remove-shared_box");
    const toastMessage = app.accessibility("remote-ssh-toast")?.name ?? "";
    expect(toastMessage).toBe(removeMessage);
    expect(toastMessage).not.toContain(configureFallback);
    expect(app.shows("remote-ssh-remove-shared_box")).toBe(true);
    expect(app.texts().join(" ")).not.toContain("%{");
    expect(app.texts().join(" ")).not.toContain("remoteSsh.");
  }
});

test("outdated host matching current proxy port shows generic update label instead of stale port", async () => {
  const hosts = [
    { alias: "same_port", hostname: "10.0.0.8", forwardedPort: 49152, status: "outdated", cursorUsed: false },
    { alias: "stale_port", hostname: "10.0.0.9", forwardedPort: 40000, status: "outdated", cursorUsed: false },
  ];

  const zh = await openSettings({
    locale: "zh-CN",
    storage: {
      "fixture.observed": "editor",
      "fixture.remoteSshHosts": JSON.stringify(hosts),
    },
  });
  expect(zh.accessibility("remote-ssh-port")?.name).toBe(":49152");
  expect(zh.accessibility("remote-ssh-status-same_port")?.name).toBe("配置需更新");
  expect(zh.accessibility("remote-ssh-status-stale_port")?.name).toBe("端口过期 :40000");

  const en = await openSettings({
    locale: "en-US",
    storage: {
      "fixture.observed": "editor",
      "fixture.remoteSshHosts": JSON.stringify(hosts),
    },
  });
  expect(en.accessibility("remote-ssh-status-same_port")?.name).toBe("Update needed");
  expect(en.accessibility("remote-ssh-status-stale_port")?.name).toBe("Port outdated :40000");
});

test("remote SSH list failure keeps persistent toast on empty load, preserves hosts on refresh failure, and clears toast on recovery", async () => {
  const app = await openSettings({
    storage: {
      "fixture.observed": "editor",
      "fixture.remoteSshListError": "remote ssh list failed",
      "fixture.remoteSshHosts": JSON.stringify([
        { alias: "dev_box", hostname: "10.0.0.10", forwardedPort: null, status: "unconfigured", cursorUsed: true },
      ]),
    },
  });

  expect(app.shows("remote-ssh-load-toast")).toBe(true);
  expect(app.shows("remote-ssh-empty")).toBe(false);
  expect(app.shows("remote-ssh-row-dev_box")).toBe(false);
  await app.wait(6000);
  expect(app.shows("remote-ssh-load-toast")).toBe(true);

  await app.press("remote-ssh-refresh");
  expect(app.shows("remote-ssh-load-toast")).toBe(false);
  expect(app.shows("remote-ssh-row-dev_box")).toBe(true);

  await app.host.send("setRemoteSshHosts", { listError: "remote ssh list failed" });
  await app.press("remote-ssh-refresh");
  expect(app.shows("remote-ssh-load-toast")).toBe(true);
  expect(app.shows("remote-ssh-row-dev_box")).toBe(true);

  await app.press("remote-ssh-refresh");
  expect(app.shows("remote-ssh-load-toast")).toBe(false);
  expect(app.shows("remote-ssh-row-dev_box")).toBe(true);
});

test("remote SSH disables configure when proxy is off, handles search no-match, and clears hidden filter when host count drops to 6 or fewer", async () => {
  const hosts = Array.from({ length: 7 }, (_, i) => ({
    alias: `node-${i + 1}`,
    hostname: `10.0.0.${i + 1}`,
    forwardedPort: null,
    status: "unconfigured",
    cursorUsed: i === 6,
  }));
  const app = await openSettings({
    storage: {
      "fixture.remoteSshHosts": JSON.stringify(hosts),
    },
  });

  expect(app.shows("remote-ssh-require-proxy")).toBe(true);
  expect(app.enabled("remote-ssh-configure-node-1")).toBe(false);
  expect(app.shows("remote-ssh-search")).toBe(true);

  await app.type("remote-ssh-search", "node-7");
  expect(app.shows("remote-ssh-row-node-7")).toBe(true);
  expect(app.shows("remote-ssh-row-node-1")).toBe(false);

  await app.clear("remote-ssh-search");
  await app.type("remote-ssh-search", "no-such-host");
  expect(app.shows("remote-ssh-no-match")).toBe(true);
  expect(app.shows("remote-ssh-row-node-1")).toBe(false);

  await app.host.send("setRemoteSshHosts", { hosts: hosts.slice(0, 3) });
  await app.press("remote-ssh-refresh");
  expect(app.shows("remote-ssh-search")).toBe(false);
  expect(app.shows("remote-ssh-no-match")).toBe(false);
  expect(app.shows("remote-ssh-row-node-1")).toBe(true);
  expect(app.shows("remote-ssh-row-node-2")).toBe(true);
  expect(app.shows("remote-ssh-row-node-3")).toBe(true);
});

test("remote SSH shows empty state when no SSH hosts are configured", async () => {
  const app = await openSettings({
    storage: {
      "fixture.remoteSshHosts": "[]",
    },
  });

  expect(app.shows("remote-ssh-empty")).toBe(true);
  expect(app.shows("remote-ssh-search")).toBe(false);
});

test("remote SSH reloads when CA state transitions from untrusted to ready", async () => {
  const app = await openSettings({
    storage: {
      "fixture.caState": "untrusted",
      "fixture.remoteSshHosts": JSON.stringify([
        { alias: "alpha_box", hostname: "10.0.0.1", forwardedPort: null, status: "unconfigured", cursorUsed: false },
      ]),
    },
  });

  expect(app.shows("remote-ssh-row-alpha_box")).toBe(true);
  expect(app.shows("remote-ssh-row-beta_box")).toBe(false);
  const readsBefore = Number(app.storage()["fixture.remoteSshListReads"]);

  await app.host.send("setRemoteSshHosts", {
    hosts: [
      { alias: "alpha_box", hostname: "10.0.0.1", forwardedPort: null, status: "unconfigured", cursorUsed: false },
      { alias: "beta_box", hostname: "10.0.0.2", forwardedPort: null, status: "unconfigured", cursorUsed: true },
    ],
  });
  await app.host.send("setCaState", { state: "ready" });

  expect(Number(app.storage()["fixture.remoteSshListReads"])).toBeGreaterThan(readsBefore);
  expect(app.shows("remote-ssh-row-beta_box")).toBe(true);
});

test("remote SSH lifts busy state across tab switches and serializes row actions while mutating", async () => {
  const app = await openSettings({
    storage: {
      "fixture.observed": "editor",
      "fixture.slowRemoteSsh": "600",
      "fixture.remoteSshHosts": JSON.stringify([
        { alias: "host_a", hostname: "10.0.0.11", forwardedPort: null, status: "unconfigured", cursorUsed: true },
        { alias: "host_b", hostname: "10.0.0.12", forwardedPort: 49152, status: "configured", cursorUsed: false },
      ]),
    },
  });

  await app.press("remote-ssh-configure-host_a");
  expect(app.enabled("remote-ssh-refresh")).toBe(false);
  expect(app.enabled("remote-ssh-configure-host_a")).toBe(false);
  expect(app.accessibility("remote-ssh-configure-host_a")?.busy).toBe(true);
  expect(app.enabled("remote-ssh-configure-host_b")).toBe(false);
  expect(app.enabled("remote-ssh-remove-host_b")).toBe(false);
  expect(app.texts().join(" ")).toContain("配置中…");

  await app.press("nav-overview");
  await app.press("nav-settings");
  expect(app.enabled("remote-ssh-refresh")).toBe(false);
  expect(app.enabled("remote-ssh-configure-host_a")).toBe(false);
  expect(app.accessibility("remote-ssh-configure-host_a")?.busy).toBe(true);
  expect(app.enabled("remote-ssh-configure-host_b")).toBe(false);
  expect(app.enabled("remote-ssh-remove-host_b")).toBe(false);

  await app.wait(700);
  expect(app.accessibility("remote-ssh-status-host_a")?.name).toContain("49152");
  expect(app.accessibility("remote-ssh-configure-host_a")?.busy).toBe(false);
  expect(app.enabled("remote-ssh-refresh")).toBe(true);
  expect(app.enabled("remote-ssh-configure-host_b")).toBe(true);
  expect(app.enabled("remote-ssh-remove-host_b")).toBe(true);
});
