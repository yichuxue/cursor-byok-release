;(function () {
  const reportError = (phase, error) => {
    try {
      const detail = error && error.message ? error.message : String(error);
      process.stderr.write(`[cursor-byok] daemon proxy hook (${phase}): ${detail}\n`);
    } catch (_) {
      // stderr itself may be closed during shutdown.
    }
  };

  try {
    const fs = require("node:fs");
    const tls = require("node:tls");
    const statePath = __CBN_STATE_PATH__;
    const caPath = __CBN_CA_PATH__;

    let rawState;
    try {
      rawState = fs.readFileSync(statePath, "utf8");
    } catch (error) {
      if (error && error.code === "ENOENT") {
        return;
      }
      reportError("read harness.json", error);
      return;
    }

    const state = JSON.parse(rawState);
    if (
      !state ||
      state.enabled !== true ||
      !Number.isInteger(state.proxyPort) ||
      state.proxyPort < 1 ||
      state.proxyPort > 65535
    ) {
      return;
    }
    if (!fs.existsSync(caPath)) {
      return;
    }

    const proxyUrl = `http://127.0.0.1:${String(state.proxyPort)}`;
    const env = process.env;
    env.HTTPS_PROXY = proxyUrl;
    env.HTTP_PROXY = proxyUrl;
    env.https_proxy = proxyUrl;
    env.http_proxy = proxyUrl;
    delete env.ALL_PROXY;
    delete env.all_proxy;

    const rawNoProxy = `${env.NO_PROXY || ""},${env.no_proxy || ""},localhost,127.0.0.1,::1`;
    const seen = new Set();
    const cleanedNoProxy = [];
    for (const part of rawNoProxy.split(/[,;]/)) {
      const item = part.trim();
      if (!item || item === "*") {
        continue;
      }
      let host = item.toLowerCase();
      const schemeIdx = host.indexOf("://");
      if (schemeIdx !== -1) {
        host = host.slice(schemeIdx + 3);
      }
      host = host.split(/[/?#]/, 1)[0];
      if (host.startsWith("[")) {
        const closeBracket = host.indexOf("]");
        if (closeBracket !== -1) {
          host = host.slice(1, closeBracket);
        }
      } else {
        const firstColon = host.indexOf(":");
        if (firstColon !== -1 && host.indexOf(":", firstColon + 1) === -1) {
          const port = host.slice(firstColon + 1);
          if (/^\d+$/.test(port)) {
            host = host.slice(0, firstColon);
          }
        }
      }
      host = host.replace(/^\*+/, "").replace(/^\.+/, "").replace(/\.+$/, "");
      if (!host || host === "sh" || host === "cursor.sh" || host.endsWith(".cursor.sh")) {
        continue;
      }
      const key = item.toLowerCase();
      if (!seen.has(key)) {
        seen.add(key);
        cleanedNoProxy.push(item);
      }
    }

    const noProxy = cleanedNoProxy.join(",");
    env.NO_PROXY = noProxy;
    env.no_proxy = noProxy;
    env.NODE_EXTRA_CA_CERTS = caPath;
    env.NODE_USE_ENV_PROXY = "1";
    env.NODE_USE_SYSTEM_CA = "1";
    env.GROK_HTTP_COMPATIBILITY = "http1.1";

    const addedVars = [
      "HTTPS_PROXY",
      "HTTP_PROXY",
      "https_proxy",
      "http_proxy",
      "NO_PROXY",
      "no_proxy",
      "NODE_EXTRA_CA_CERTS",
      "NODE_USE_ENV_PROXY",
      "NODE_USE_SYSTEM_CA",
      "GROK_HTTP_COMPATIBILITY",
    ];
    const existingAdded = (env.AGENT_HOST_DAEMON_LAUNCHER_ADDED_ENV || "")
      .split(",")
      .map((name) => name.trim())
      .filter(Boolean);
    env.AGENT_HOST_DAEMON_LAUNCHER_ADDED_ENV = [
      ...new Set([...existingAdded, ...addedVars]),
    ].join(",");

    try {
      if (
        typeof tls.getCACertificates === "function" &&
        typeof tls.setDefaultCACertificates === "function"
      ) {
        const pem = fs.readFileSync(caPath, "utf8");
        const extra =
          pem.match(/-----BEGIN CERTIFICATE-----[\s\S]+?-----END CERTIFICATE-----/g) || [];
        if (extra.length > 0) {
          const defaults = tls.getCACertificates("default");
          tls.setDefaultCACertificates([...new Set([...defaults, ...extra])]);
        }
      }
    } catch (error) {
      reportError("load extra CA", error);
    }

    try {
      if (
        process.allowedNodeEnvironmentFlags &&
        process.allowedNodeEnvironmentFlags.has("--use-env-proxy")
      ) {
        const http = require("node:http");
        const https = require("node:https");
        const routed = {
          proxyEnv: {
            http_proxy: proxyUrl,
            https_proxy: proxyUrl,
            no_proxy: noProxy,
          },
        };
        const httpOpts =
          (http.globalAgent &&
            typeof http.globalAgent.options === "object" &&
            http.globalAgent.options) ||
          {};
        const httpsOpts =
          (https.globalAgent &&
            typeof https.globalAgent.options === "object" &&
            https.globalAgent.options) ||
          {};
        http.globalAgent = new http.Agent({ ...httpOpts, ...routed });
        https.globalAgent = new https.Agent({ ...httpsOpts, ...routed });
      }
    } catch (error) {
      reportError("configure globalAgent proxyEnv", error);
    }

    const argv = process.argv;
    if (!argv.includes("--help") && !argv.includes("-h")) {
      for (let i = argv.length - 1; i >= 2; i -= 1) {
        if (argv[i] === "--http-compatibility") {
          const hasValue =
            i + 1 < argv.length &&
            typeof argv[i + 1] === "string" &&
            !argv[i + 1].startsWith("--");
          argv.splice(i, hasValue ? 2 : 1);
        } else if (
          typeof argv[i] === "string" &&
          argv[i].startsWith("--http-compatibility=")
        ) {
          argv.splice(i, 1);
        }
      }
      argv.push("--http-compatibility", "http1.1");
    }

    try {
__CBN_LATCH_HOOK__
      installPerModelEnrollmentLatch();
    } catch (error) {
      reportError("install per-model enrollment latch", error);
    }
  } catch (error) {
    reportError("init", error);
  }
})();
