#!/usr/bin/env node
"use strict";

const fs = require("fs");
const path = require("path");
const os = require("os");
const { execFileSync } = require("child_process");

const MARKER_START = "/* >>> cursor-byok remote-latch >>> */";
const MARKER_END = "/* <<< cursor-byok remote-latch <<< */";
const ENTRY_ANCHORS = [
  "void runDaemonProcess(process.argv.slice(2))",
  "runDaemonProcess(process.argv.slice(2))",
];
const FAST_TAIL_BYTES = 32 * 1024;
const DAEMON_REL = path.join(
  "extensions",
  "cursor-agent-host",
  "dist",
  "agent-host-daemon",
  "dist",
  "bin",
  "daemon.cjs"
);

const LATCH_BLOCK = __CBN_REMOTE_LATCH_BLOCK_JSON__;

function discoverTargets(homeDir) {
  const targets = [];
  const seen = new Set();
  const addIfFile = (candidate) => {
    try {
      if (!fs.statSync(candidate).isFile()) {
        return;
      }
      let key = candidate;
      try {
        key = fs.realpathSync(candidate);
      } catch (_) {}
      if (!seen.has(key)) {
        seen.add(key);
        targets.push(candidate);
      }
    } catch (_) {}
  };

  const readNames = (dir) => {
    try {
      return fs.readdirSync(dir);
    } catch (_) {
      return [];
    }
  };

  const serverRoot = path.join(homeDir, ".cursor-server");
  const binDir = path.join(serverRoot, "bin");
  for (const entry of readNames(binDir)) {
    const first = path.join(binDir, entry);
    // Legacy flat layout: ~/.cursor-server/bin/<commit>/extensions/.../daemon.cjs
    addIfFile(path.join(first, DAEMON_REL));
    // Arch-nested layout: ~/.cursor-server/bin/<arch>/<commit>/extensions/.../daemon.cjs
    for (const sub of readNames(first)) {
      addIfFile(path.join(first, sub, DAEMON_REL));
    }
  }

  const cliServersDir = path.join(serverRoot, "cli", "servers");
  for (const entry of readNames(cliServersDir)) {
    addIfFile(path.join(cliServersDir, entry, "server", DAEMON_REL));
  }

  // Molten / Cursor independent agent-host-daemon layouts:
  //   ~/.{grok,cursor}/agent-host-daemon/daemon/<version>/bin/daemon.cjs
  //   ~/.{grok,cursor}/agent-host-daemon/accounts/<acct>/daemon/<version>/bin/daemon.cjs
  for (const dotDir of [".grok", ".cursor"]) {
    const hostRoot = path.join(homeDir, dotDir, "agent-host-daemon");
    const directDaemonDir = path.join(hostRoot, "daemon");
    for (const version of readNames(directDaemonDir)) {
      addIfFile(path.join(directDaemonDir, version, "bin", "daemon.cjs"));
    }
    const accountsDir = path.join(hostRoot, "accounts");
    for (const account of readNames(accountsDir)) {
      const accountDaemonDir = path.join(accountsDir, account, "daemon");
      for (const version of readNames(accountDaemonDir)) {
        addIfFile(path.join(accountDaemonDir, version, "bin", "daemon.cjs"));
      }
    }
  }

  return targets;
}

function readTail(filePath, limit) {
  const fd = fs.openSync(filePath, "r");
  try {
    const stat = fs.fstatSync(fd);
    const start = Math.max(0, stat.size - limit);
    const len = stat.size - start;
    const buf = Buffer.alloc(len);
    const bytesRead = fs.readSync(fd, buf, 0, len, start);
    return buf.subarray(0, bytesRead).toString("utf8");
  } finally {
    fs.closeSync(fd);
  }
}

function findMarkerSpan(contents) {
  const start = contents.lastIndexOf(MARKER_START);
  if (start === -1) {
    return null;
  }
  const afterStart = start + MARKER_START.length;
  const endIdx = contents.indexOf(MARKER_END, afterStart);
  if (endIdx === -1) {
    return null;
  }
  return [start, endIdx + MARKER_END.length];
}

function findAnchor(contents) {
  for (const anchor of ENTRY_ANCHORS) {
    const idx = contents.lastIndexOf(anchor);
    if (idx !== -1) {
      return idx;
    }
  }
  return -1;
}

function stripBlock(contents) {
  const span = findMarkerSpan(contents);
  if (!span) {
    return null;
  }
  return contents.slice(0, span[0]) + contents.slice(span[1]);
}

function upsertBlock(contents) {
  const span = findMarkerSpan(contents);
  if (span) {
    if (contents.slice(span[0], span[1]) === LATCH_BLOCK) {
      return null;
    }
    return contents.slice(0, span[0]) + LATCH_BLOCK + contents.slice(span[1]);
  }
  const anchor = findAnchor(contents);
  if (anchor === -1) {
    return null;
  }
  return contents.slice(0, anchor) + LATCH_BLOCK + contents.slice(anchor);
}

function writeCheckedAtomic(resolved, before, nextContents) {
  const dir = path.dirname(resolved);
  const rand = Math.random().toString(16).slice(2, 10);
  const tmp = path.join(dir, `.daemon.cbn.${process.pid}.${rand}.tmp.cjs`);
  try {
    fs.writeFileSync(tmp, nextContents, { mode: before.mode & 0o777 });
    execFileSync(process.execPath, ["--check", tmp], { stdio: "ignore" });
    fs.chmodSync(tmp, before.mode & 0o777);
    const after = fs.statSync(resolved);
    if (
      after.ino !== before.ino ||
      after.size !== before.size ||
      after.mtimeMs !== before.mtimeMs
    ) {
      return;
    }
    fs.renameSync(tmp, resolved);
  } finally {
    try {
      if (fs.existsSync(tmp)) {
        fs.unlinkSync(tmp);
      }
    } catch (_) {}
  }
}

function processTarget(target, strip) {
  try {
    const resolved = fs.realpathSync(target);
    const before = fs.statSync(resolved);
    if (!before.isFile()) {
      return;
    }
    if (!strip) {
      const tail = readTail(resolved, FAST_TAIL_BYTES);
      if (tail.includes(LATCH_BLOCK)) {
        return;
      }
    }
    const contents = fs.readFileSync(resolved, "utf8");
    const nextContents = strip ? stripBlock(contents) : upsertBlock(contents);
    if (nextContents === null || nextContents === contents) {
      return;
    }
    writeCheckedAtomic(resolved, before, nextContents);
  } catch (_) {}
}

function main() {
  const args = process.argv.slice(2);
  let strip = false;
  const explicitTargets = [];
  for (let i = 0; i < args.length; i += 1) {
    if (args[i] === "--strip") {
      strip = true;
    } else if (args[i] === "--target" && i + 1 < args.length) {
      explicitTargets.push(args[i + 1]);
      i += 1;
    }
  }
  const targets =
    explicitTargets.length > 0
      ? explicitTargets
      : discoverTargets(process.env.HOME || os.homedir());
  for (const target of targets) {
    processTarget(target, strip);
  }
}

main();
