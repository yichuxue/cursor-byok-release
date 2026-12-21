#!/usr/bin/env node
// Runs `nsh run` against the production data directory (~/.cursor-byok)
// so a development build really takes over the installed Cursor with the same
// trusted CA and harness.json the packaged app ("正式版") uses.
//
// The packaged Cursor BYOK.app owns that data directory and the
// machine-wide takeover lock, so a running production app is quit first:
// otherwise the dev build finds the directory contended and never restores the
// takeover. When the dev build exits, it asks whether to bring the production
// app back.
//
// macOS-only for the quit/relaunch steps (osascript/pgrep/open); on other
// platforms it still runs `nsh run` against the production data directory.
import { execFileSync, spawn } from "node:child_process";
import { existsSync } from "node:fs";
import { homedir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const APP_DIR = join(ROOT, "apps/desktop");
const PRODUCTION_DATA_DIR = join(homedir(), ".cursor-byok");

const APP_NAME = "Cursor BYOK"; // CFBundleName / display name
const APP_ID = "dev.cursorbyok.desktop"; // CFBundleIdentifier
const PROCESS_NAME = "CursorBYOK"; // packaged executable, matched by pgrep -x
const PRODUCTION_APP = join("/Applications", `${APP_NAME}.app`);

const isMac = process.platform === "darwin";
const sleep = (ms) => new Promise((done) => setTimeout(done, ms));

function isRunning(name) {
  try {
    execFileSync("pgrep", ["-x", name], { stdio: "ignore" });
    return true;
  } catch {
    return false;
  }
}

async function quitProductionApp() {
  if (!isRunning(PROCESS_NAME)) {
    return false;
  }
  console.log(`[dev-takeover] quitting the running ${APP_NAME} (正式版)…`);
  // Graceful quit by bundle id so AppKit teardown runs; a hard kill is the
  // fallback when the app does not answer the Apple event.
  try {
    execFileSync("osascript", ["-e", `tell application id "${APP_ID}" to quit`], {
      stdio: "ignore",
    });
  } catch {
    /* fall through to pkill */
  }
  for (let waited = 0; waited < 10_000; waited += 100) {
    if (!isRunning(PROCESS_NAME)) {
      return true;
    }
    await sleep(100);
  }
  try {
    execFileSync("pkill", ["-x", PROCESS_NAME], { stdio: "ignore" });
  } catch {
    /* already gone */
  }
  await sleep(300);
  return !isRunning(PROCESS_NAME);
}

function runDevBuild() {
  const env = { ...process.env, CURSOR_BYOK_DATA_DIR: PRODUCTION_DATA_DIR };
  const child = spawn("nsh", ["run"], { cwd: APP_DIR, env, stdio: "inherit" });
  const forward = (signal) => {
    try {
      child.kill(signal);
    } catch {
      /* already exited */
    }
  };
  // Stay alive through a terminal Ctrl-C so the exit prompt below still runs;
  // nsh and its host receive the signal from the terminal's process group too.
  const handlers = {
    SIGINT: () => forward("SIGINT"),
    SIGTERM: () => forward("SIGTERM"),
    SIGHUP: () => forward("SIGHUP"),
  };
  for (const [signal, handler] of Object.entries(handlers)) {
    process.on(signal, handler);
  }
  return new Promise((done) => {
    const finish = (code) => {
      for (const [signal, handler] of Object.entries(handlers)) {
        process.off(signal, handler);
      }
      done(code);
    };
    child.on("error", (error) => {
      console.error(`[dev-takeover] could not start nsh: ${error.message}`);
      finish(1);
    });
    child.on("exit", (code) => finish(code ?? 0));
  });
}

function askRelaunch() {
  const prompt = `开发版（真实接管）已退出，是否启动正式版 ${APP_NAME} 重新接管 Cursor？`;
  const script =
    `display dialog ${JSON.stringify(prompt)} buttons {"否", "是"} ` +
    `default button "是" with title ${JSON.stringify(APP_NAME)} ` +
    `with icon note giving up after 30`;
  try {
    const result = execFileSync("osascript", ["-e", script], { encoding: "utf8" });
    return result.includes("button returned:是");
  } catch {
    return false; // cancelled or timed out
  }
}

function launchProductionApp() {
  const appPath = [
    PRODUCTION_APP,
    join(APP_DIR, ".nsh", "out", `${APP_NAME}.app`),
  ].find((candidate) => existsSync(candidate));
  const args = appPath ? [appPath] : ["-a", APP_NAME];
  execFileSync("open", args, { stdio: "ignore" });
}

async function main() {
  if (!isMac) {
    console.log(
      `[dev-takeover] ${process.platform}: running the dev build against ${PRODUCTION_DATA_DIR} ` +
        "(quit/relaunch of the production app is macOS-only).",
    );
  } else if (await quitProductionApp()) {
    console.log(
      `[dev-takeover] ${APP_NAME} (正式版) quit; starting the dev build against ${PRODUCTION_DATA_DIR}.`,
    );
  } else {
    console.log(
      `[dev-takeover] no running ${APP_NAME} (正式版); starting the dev build against ${PRODUCTION_DATA_DIR}.`,
    );
  }

  const code = await runDevBuild();

  console.log("\n[dev-takeover] the dev build exited.");
  if (isMac && askRelaunch()) {
    console.log(`[dev-takeover] launching ${APP_NAME} (正式版)…`);
    try {
      launchProductionApp();
    } catch (error) {
      console.error(`[dev-takeover] could not launch ${APP_NAME}: ${error.message}`);
    }
  } else {
    console.log(
      "[dev-takeover] not relaunching the production app; Cursor keeps pointing at the stopped " +
        "dev proxy until the production app takes over again.",
    );
  }
  process.exitCode = code;
}

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) {
  main().catch((error) => {
    console.error(error instanceof Error ? error.message : String(error));
    process.exitCode = 1;
  });
}
