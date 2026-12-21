const installPerModelEnrollmentLatch = () => {
  const INSTALLED_KEY = Symbol.for("cursorByokPerModelLatchInstalled");
  if (globalThis[INSTALLED_KEY]) {
    return true;
  }
  const LATCH_HEADER = "x-cursor-byok-per-model-latch";
  const CUSTOM_PREFIX = "custom:";
  const TARGET_PATHS = new Set([
    "/aiserver.v1.InferenceService/RunInferenceSSE",
    "/aiserver.v1.BidiService/BidiAppend",
  ]);
  const LATCH_MAP = Symbol("cursorByokPerModelLatches");

  if (typeof createSharedLoopTurnRouter !== "function") {
    return false;
  }
  if (typeof init_routing_host_agent_adapter !== "function") {
    return false;
  }
  if (typeof init_local_loop_enrollment_denial !== "function") {
    return false;
  }

  const extractModelId = (turnOptions) => {
    const raw =
      (turnOptions &&
        turnOptions.runOptions &&
        turnOptions.runOptions.requestedModel &&
        turnOptions.runOptions.requestedModel.modelId) ||
      (turnOptions &&
        turnOptions.modelDetails &&
        turnOptions.modelDetails.modelId) ||
      "";
    return typeof raw === "string" ? raw.trim() : "";
  };

  const isLocalByokModel = (modelId) =>
    typeof modelId === "string" && modelId.startsWith(CUSTOM_PREFIX);

  const createFallbackLatch = () => ({
    latched: false,
    denials: 0,
    gateReadOff: false,
    get holding() {
      return this.latched;
    },
    recordDenial() {
      if (!this.latched) {
        this.latched = true;
        this.denials += 1;
        this.gateReadOff = false;
      }
    },
    observeGate(gateOn) {
      if (!this.latched) {
        return false;
      }
      if (gateOn) {
        if (this.gateReadOff && this.denials === 1) {
          this.latched = false;
        }
      } else {
        this.gateReadOff = true;
      }
      return this.latched;
    },
  });

  const getModelLatch = (rootLatch, modelId) => {
    if (!rootLatch || !modelId) {
      return null;
    }
    let map = rootLatch[LATCH_MAP];
    if (!map) {
      map = new Map();
      rootLatch[LATCH_MAP] = map;
    }
    let entry = map.get(modelId);
    if (!entry) {
      const LatchCtor =
        typeof rootLatch.constructor === "function" &&
        rootLatch.constructor !== Object
          ? rootLatch.constructor
          : typeof LocalLoopEnrollmentLatch === "function"
            ? LocalLoopEnrollmentLatch
            : null;
      entry = LatchCtor ? new LatchCtor() : createFallbackLatch();
      map.set(modelId, entry);
    }
    return entry;
  };

  const noopLatch = {
    get holding() {
      return false;
    },
    recordDenial() {},
    observeGate() {
      return false;
    },
  };

  const makeScopedLatch = (rootLatch, modelId) => {
    if (!rootLatch) {
      return rootLatch;
    }
    if (isLocalByokModel(modelId)) {
      return noopLatch;
    }
    const bucketKey = modelId || "__unknown__";
    return {
      get holding() {
        const entry = getModelLatch(rootLatch, bucketKey);
        return Boolean(entry && entry.holding);
      },
      recordDenial() {
        const entry = getModelLatch(rootLatch, bucketKey);
        if (entry && typeof entry.recordDenial === "function") {
          entry.recordDenial();
        }
      },
      observeGate(gateOn) {
        const entry = getModelLatch(rootLatch, bucketKey);
        return Boolean(
          entry &&
            typeof entry.observeGate === "function" &&
            entry.observeGate(gateOn)
        );
      },
    };
  };

  let routerWrapped = false;
  let adapterWrapped = false;

  const origCreateSharedLoopTurnRouter = createSharedLoopTurnRouter;
  createSharedLoopTurnRouter = function (options) {
    if (!options || !options.enrollmentLatch) {
      return origCreateSharedLoopTurnRouter.call(this, options);
    }
    const rootLatch = options.enrollmentLatch;
    return async (runOptions) => {
      const modelId = extractModelId(runOptions);
      const scopedRoute = origCreateSharedLoopTurnRouter.call(this, {
        ...options,
        enrollmentLatch: makeScopedLatch(rootLatch, modelId),
      });
      return scopedRoute(runOptions);
    };
  };
  routerWrapped = true;

  const wrapAdapter = () => {
    if (
      adapterWrapped ||
      typeof RoutingHostAgentAdapter !== "function" ||
      !RoutingHostAgentAdapter.prototype ||
      typeof RoutingHostAgentAdapter.prototype.runOnLocalLoop !== "function"
    ) {
      return;
    }
    const origRunOnLocalLoop = RoutingHostAgentAdapter.prototype.runOnLocalLoop;
    RoutingHostAgentAdapter.prototype.runOnLocalLoop = function (
      options,
      managedLocal,
      latch,
      backendRerun
    ) {
      if (!latch) {
        return origRunOnLocalLoop.call(
          this,
          options,
          managedLocal,
          latch,
          backendRerun
        );
      }
      const modelId = extractModelId(options);
      return origRunOnLocalLoop.call(
        this,
        options,
        managedLocal,
        makeScopedLatch(latch, modelId),
        backendRerun
      );
    };
    adapterWrapped = true;
  };

  const origInitAdapter = init_routing_host_agent_adapter;
  init_routing_host_agent_adapter = function () {
    const result = origInitAdapter.apply(this, arguments);
    wrapAdapter();
    return result;
  };
  wrapAdapter();

  const isCursorHost = (host) => {
    if (!host || typeof host !== "string") {
      return false;
    }
    const lower = host
      .toLowerCase()
      .replace(/^\[|\]$/g, "")
      .replace(/\.+$/, "");
    return lower === "cursor.sh" || lower.endsWith(".cursor.sh");
  };

  const matchesTarget = (host, pathname) => {
    if (!isCursorHost(host) || typeof pathname !== "string") {
      return false;
    }
    const cleanPath = pathname.split("?", 1)[0];
    return TARGET_PATHS.has(cleanPath);
  };

  const addHeaderToOptions = (opts) => {
    const baseHeaders = opts && opts.headers ? opts.headers : null;
    if (Array.isArray(baseHeaders)) {
      const copy = baseHeaders.slice();
      let found = false;
      for (let i = 0; i < copy.length; i += 2) {
        if (
          typeof copy[i] === "string" &&
          copy[i].toLowerCase() === LATCH_HEADER
        ) {
          copy[i + 1] = "1";
          found = true;
          break;
        }
      }
      if (!found) {
        copy.push(LATCH_HEADER, "1");
      }
      return { ...opts, headers: copy };
    }
    const nextHeaders = baseHeaders ? { ...baseHeaders } : {};
    for (const key of Object.keys(nextHeaders)) {
      if (key.toLowerCase() === LATCH_HEADER) {
        delete nextHeaders[key];
      }
    }
    nextHeaders[LATCH_HEADER] = "1";
    return { ...(opts || {}), headers: nextHeaders };
  };

  const withLatchHeader = (args) => {
    if (!routerWrapped || !adapterWrapped || args.length === 0) {
      return args;
    }
    const first = args[0];
    if (typeof first === "string" || first instanceof URL) {
      let parsed;
      try {
        parsed = first instanceof URL ? first : new URL(first);
      } catch (_) {
        return args;
      }
      if (!matchesTarget(parsed.hostname, parsed.pathname)) {
        return args;
      }
      if (args.length === 1 || typeof args[1] === "function") {
        return [first, addHeaderToOptions(null), ...args.slice(1)];
      }
      if (args[1] === undefined || args[1] === null) {
        return [first, addHeaderToOptions(null), ...args.slice(2)];
      }
      if (typeof args[1] === "object") {
        return [first, addHeaderToOptions(args[1]), ...args.slice(2)];
      }
      return [first, addHeaderToOptions(null), ...args.slice(1)];
    }
    if (first && typeof first === "object") {
      const host =
        first.hostname ||
        (typeof first.host === "string" ? first.host.split(":", 1)[0] : "");
      const pathname = first.path || "";
      if (!matchesTarget(host, pathname)) {
        return args;
      }
      return [addHeaderToOptions(first), ...args.slice(1)];
    }
    return args;
  };

  const wrapHttpMethod = (mod, methodName) => {
    if (
      !mod ||
      typeof mod[methodName] !== "function" ||
      mod[methodName].__cbnLatchWrapped
    ) {
      return;
    }
    const orig = mod[methodName];
    const wrapped = function (...args) {
      return orig.apply(this, withLatchHeader(args));
    };
    wrapped.__cbnLatchWrapped = true;
    mod[methodName] = wrapped;
  };

  const wrapHttpModule = (mod) => {
    wrapHttpMethod(mod, "request");
    wrapHttpMethod(mod, "get");
  };

  wrapHttpModule(require("node:http"));
  wrapHttpModule(require("node:https"));
  globalThis[INSTALLED_KEY] = true;
  return true;
};
