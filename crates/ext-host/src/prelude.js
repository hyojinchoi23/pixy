(function (native, bootstrap) {
  "use strict";
  const g = globalThis;
  const registry = new Map();
  const asyncCalls = new Map();
  let nextHandler = 1;
  let nextAsync = 1;

  const messageOf = (error) =>
    error !== null && typeof error === "object" && error.message !== undefined
      ? String(error.message)
      : String(error);

  const encode = (value) => (value === undefined ? "null" : JSON.stringify(value));

  const call = (name, scope, arg) => {
    const reply = JSON.parse(native.call(name, scope, encode(arg)));
    if ("err" in reply) throw new Error(reply.err);
    return reply.ok;
  };

  const callAsync = (name, scope, arg) =>
    new Promise((resolve, reject) => {
      const id = nextAsync++;
      asyncCalls.set(id, { resolve, reject });
      native.callAsync(id, name, scope, encode(arg));
    });

  const host = {
    call,
    callAsync,
    register(fn) {
      const id = nextHandler++;
      registry.set(id, fn);
      return id;
    },
    unregister(id) {
      registry.delete(id);
    },
  };

  const hide = (name, value) =>
    Object.defineProperty(g, name, { value, writable: true, configurable: true, enumerable: false });

  const timers = new Map();
  let nextTimer = 1;
  const makeTimer = (id) => ({
    ref() { return this; },
    unref() { return this; },
    hasRef() { return true; },
    refresh() { return this; },
    [Symbol.toPrimitive]() { return id; },
  });
  const delayOf = (ms) => {
    const value = Number(ms);
    return Number.isFinite(value) && value > 0 ? value : 0;
  };
  hide("setTimeout", (fn, ms, ...args) => {
    if (typeof fn !== "function") throw new TypeError("The \"callback\" argument must be of type function");
    const id = nextTimer++;
    const timer = makeTimer(id);
    timers.set(id, timer);
    callAsync("timer.sleep", 0, delayOf(ms)).then(
      () => {
        if (timers.delete(id)) fn(...args);
      },
      () => {},
    );
    return timer;
  });
  hide("setInterval", (fn, ms, ...args) => {
    if (typeof fn !== "function") throw new TypeError("The \"callback\" argument must be of type function");
    const id = nextTimer++;
    const timer = makeTimer(id);
    timers.set(id, timer);
    const tick = () =>
      callAsync("timer.sleep", 0, Math.max(1, delayOf(ms))).then(
        () => {
          if (!timers.has(id)) return;
          fn(...args);
          if (timers.has(id)) tick();
        },
        () => {},
      );
    tick();
    return timer;
  });
  const clear = (timer) => {
    if (timer === undefined || timer === null) return;
    timers.delete(typeof timer === "object" ? timer[Symbol.toPrimitive]() : Number(timer));
  };
  hide("clearTimeout", clear);
  hide("clearInterval", clear);
  hide("queueMicrotask", (fn) => {
    Promise.resolve().then(fn);
  });
  hide("setImmediate", (fn, ...args) => g.setTimeout(fn, 0, ...args));
  hide("clearImmediate", clear);

  const format = (values) =>
    values
      .map((value) => {
        if (typeof value === "string") return value;
        try {
          return typeof value === "object" && value !== null ? JSON.stringify(value) : String(value);
        } catch {
          return String(value);
        }
      })
      .join(" ");
  const logger = (level) => (...values) => {
    call("console", 0, { level, text: format(values) });
  };
  hide("console", {
    log: logger("log"),
    info: logger("info"),
    debug: logger("debug"),
    warn: logger("warn"),
    error: logger("error"),
    trace: logger("trace"),
  });

  const unavailable = (name, hint) => new Error(`${name} is not available to Pixy plugins; ${hint}`);
  hide("require", (name) => {
    throw unavailable(`require("${name}")`, "import the Pixy plugin API instead");
  });
  Object.defineProperty(g, "process", {
    get() {
      throw unavailable("process", "use ctx.cwd and the Pixy plugin API instead");
    },
    configurable: true,
    enumerable: false,
  });

  const createApi = bootstrap(host, g);

  return {
    settle(id, ok, json) {
      const pending = asyncCalls.get(id);
      if (pending === undefined) return;
      asyncCalls.delete(id);
      if (ok) pending.resolve(JSON.parse(json));
      else pending.reject(new Error(json));
    },
    cancel(id) {
      asyncCalls.delete(id);
    },
    invoke(invocation, handler, scope, payload) {
      Promise.resolve()
        .then(() => {
          const fn = registry.get(handler);
          if (fn === undefined) throw new Error(`Extension handler ${handler} is no longer registered`);
          return fn(JSON.parse(payload), scope);
        })
        .then(
          (value) => native.done(invocation, true, encode(value)),
          (error) => native.done(invocation, false, messageOf(error)),
        );
    },
    runFactory(invocation, factory) {
      Promise.resolve()
        .then(() => factory(createApi()))
        .then(
          () => native.done(invocation, true, "null"),
          (error) => native.done(invocation, false, messageOf(error)),
        );
    },
  };
})
