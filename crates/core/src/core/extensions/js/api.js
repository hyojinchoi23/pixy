(function (host, g, names) {
  "use strict";
  const { displayName, tags, onUsage, registerCommandUsage } = names;
  const { call, callAsync } = host;
  const unsupported = (name) => () => {
    throw new Error(`${name} is not supported by ${displayName} extensions yet`);
  };
  const hide = (name, value) =>
    Object.defineProperty(g, name, { value, writable: true, configurable: true, enumerable: false });
  const orUndefined = (value) => (value === null ? undefined : value);

  const plainTheme = {
    fg: (_color, text) => text,
    bg: (_color, text) => text,
    bold: (text) => text,
    italic: (text) => text,
    underline: (text) => text,
    inverse: (text) => text,
    strikethrough: (text) => text,
  };

  const makeSignal = (scope, source) => {
    const listeners = new Set();
    let watching = false;
    const signal = {
      __ref: { scope, source },
      onabort: null,
      get aborted() {
        return call("signal.aborted", scope, source);
      },
      get reason() {
        return call("signal.aborted", scope, source) ? new Error("This operation was aborted") : undefined;
      },
      throwIfAborted() {
        if (call("signal.aborted", scope, source)) throw new Error("This operation was aborted");
      },
      addEventListener(type, listener, options) {
        if (type !== "abort" || typeof listener !== "function") return;
        listeners.add({ listener, once: options?.once === true });
        if (watching) return;
        watching = true;
        callAsync("signal.wait", scope, source).then(() => {
          const event = { type: "abort", target: signal };
          if (typeof signal.onabort === "function") signal.onabort(event);
          for (const entry of [...listeners]) {
            if (entry.once) listeners.delete(entry);
            entry.listener(event);
          }
        });
      },
      removeEventListener(type, listener) {
        if (type !== "abort") return;
        for (const entry of listeners) if (entry.listener === listener) listeners.delete(entry);
      },
    };
    return signal;
  };

  let liveSystemPromptOptions;
  let syncedSystemPromptOptions;
  const flushSystemPromptOptions = (scope) => {
    if (liveSystemPromptOptions === undefined) return true;
    const current = JSON.stringify(liveSystemPromptOptions);
    if (current === syncedSystemPromptOptions) return true;
    try {
      call("ctx.setSystemPromptOptions", scope, liveSystemPromptOptions);
      syncedSystemPromptOptions = current;
      return true;
    } catch {
      return false;
    }
  };
  const registerHandler = host.register;
  const resetSystemPromptOptions = registerHandler(() => {
    liveSystemPromptOptions = undefined;
    syncedSystemPromptOptions = undefined;
  });
  call("systemPrompt.registerReset", 0, resetSystemPromptOptions);
  host.register = (fn) =>
    registerHandler((payload, scope) => {
      const result = fn(payload, scope);
      if (result !== null && typeof result === "object" && typeof result.then === "function") {
        return result.then(
          (value) => {
            flushSystemPromptOptions(scope);
            return value;
          },
          (error) => {
            flushSystemPromptOptions(scope);
            throw error;
          },
        );
      }
      flushSystemPromptOptions(scope);
      return result;
    });
  const components = new Map();
  let nextComponent = 1;
  let nextCustom = 1;
  const rendererFns = new Map();
  const addComponent = (entry) => {
    const id = nextComponent++;
    components.set(id, entry);
    return id;
  };
  const instanceOf = (entry) => {
    if (entry.instance === undefined) entry.instance = entry.factory();
    return entry.instance;
  };
  const tuiStub = {
    terminal: { columns: 80, rows: 24 },
    requestRender() {},
    setFocus() {},
    showOverlay() {
      return { hide() {}, setHidden() {}, isHidden: () => false, focus() {}, unfocus() {}, isFocused: () => false };
    },
    hideOverlay() {},
    hasOverlay: () => false,
    onDebug: undefined,
  };
  const footerDataStub = {
    getGitBranch: () => null,
    getExtensionStatuses: () => new Map(),
    getAvailableProviderCount: () => 0,
    onBranchChange: () => () => {},
  };
  const keybindingsStub = { matches: () => false, getKeys: () => [], getResolvedBindings: () => ({}) };
  const componentFromFactory = (factory, args) =>
    typeof factory === "function" ? addComponent({ factory: () => factory(...args) }) : null;
  const componentFromInstance = (value) =>
    value !== null && typeof value === "object" && typeof value.render === "function"
      ? addComponent({ instance: value })
      : null;
  const stubTheme = () => g.__pixy_theme ?? plainTheme;
  const rendererHandles = (renderers) => {
    const renderContext = (request) => ({
      args: request.args,
      toolCallId: request.toolCallId,
      invalidate() {},
      lastComponent: undefined,
      state: {},
      cwd: request.cwd,
      executionStarted: request.executionStarted,
      argsComplete: request.argsComplete,
      isPartial: request.isPartial,
      showImages: request.showImages,
      isError: request.isError,
      expanded: request.expanded,
      outputPad: request.outputPad,
    });
    const contextJson = (context) => ({
      args: context?.args,
      toolCallId: context?.toolCallId,
      cwd: context?.cwd,
      executionStarted: context?.executionStarted,
      argsComplete: context?.argsComplete,
      isPartial: context?.isPartial,
      showImages: context?.showImages,
      isError: context?.isError,
      expanded: context?.expanded,
      outputPad: context?.outputPad,
    });
    const wrap = (handler, fn) => {
      rendererFns.set(handler, { fn, contextJson });
      return handler;
    };
    return {
      renderShell: renderers.renderShell,
      renderCall:
        typeof renderers.renderCall === "function"
          ? wrap(
              host.register((request) => ({
                componentId: componentFromInstance(
                  renderers.renderCall(request.callArgs, stubTheme(), renderContext(request)),
                ),
              })),
              renderers.renderCall,
            )
          : null,
      renderResult:
        typeof renderers.renderResult === "function"
          ? wrap(
              host.register((request) => ({
                componentId: componentFromInstance(
                  renderers.renderResult(
                    request.result,
                    { expanded: request.expanded, isPartial: request.isPartial },
                    stubTheme(),
                    renderContext(request),
                  ),
                ),
              })),
              renderers.renderResult,
            )
          : null,
    };
  };
  const previousRenderers = (previous) => {
    if (!previous) return undefined;
    const proxy = (nativeId) => ({
      invalidate() {},
      render: (width) => call("toolrenderer.render", 0, { nativeId, width }),
    });
    const member = (descriptor, kind) => {
      if (!descriptor) return undefined;
      if (descriptor.local !== undefined) return rendererFns.get(descriptor.local).fn;
      return (first, second, third, fourth) => {
        const context = kind === "call" ? third : fourth;
        const reply = call("toolrenderer.call", 0, {
          stash: descriptor.stash,
          context: {
            args: context?.args,
            toolCallId: context?.toolCallId,
            cwd: context?.cwd,
            executionStarted: context?.executionStarted,
            argsComplete: context?.argsComplete,
            isPartial: context?.isPartial,
            showImages: context?.showImages,
            isError: context?.isError,
            expanded: kind === "result" ? second?.expanded : context?.expanded,
          },
          ...(kind === "call" ? { args: first } : { result: first }),
        });
        return proxy(reply.nativeId);
      };
    };
    return {
      renderShell: previous.renderShell ?? undefined,
      renderCall: member(previous.renderCall, "call"),
      renderResult: member(previous.renderResult, "result"),
    };
  };

  const dialogOptions = (opts) => (opts && typeof opts.timeout === "number" ? { timeout: opts.timeout } : {});

  const makeUi = (scope) => ({
    select: (title, options, opts) => callAsync("ui.select", scope, { title, options, ...dialogOptions(opts) }).then(orUndefined),
    confirm: (title, message, opts) => callAsync("ui.confirm", scope, { title, message, ...dialogOptions(opts) }),
    input: (title, placeholder, opts) =>
      callAsync("ui.input", scope, { title, placeholder, ...dialogOptions(opts) }).then(orUndefined),
    editor: (title, prefill) => callAsync("ui.editor", scope, { title, prefill }).then(orUndefined),
    notify: (message, type) => {
      call("ui.notify", scope, { message, type });
    },
    setStatus: (key, text) => {
      call("ui.setStatus", scope, { key, text });
    },
    setWorkingMessage: (message) => {
      call("ui.setWorkingMessage", scope, message);
    },
    setWorkingVisible: (visible) => {
      call("ui.setWorkingVisible", scope, visible);
    },
    setHiddenThinkingLabel: (label) => {
      call("ui.setHiddenThinkingLabel", scope, label);
    },
    setWidget: (key, content, options) => {
      if (content !== undefined && !Array.isArray(content)) {
        const component = componentFromFactory(content, [tuiStub, stubTheme()]);
        call("ui.setWidget", scope, { key, component, placement: options?.placement });
        return;
      }
      call("ui.setWidget", scope, { key, lines: content, placement: options?.placement });
    },
    setTitle: (title) => {
      call("ui.setTitle", scope, title);
    },
    pasteToEditor: (text) => {
      call("ui.pasteToEditor", scope, text);
    },
    setEditorText: (text) => {
      call("ui.setEditorText", scope, text);
    },
    getEditorText: () => call("ui.getEditorText", scope, null),
    theme: plainTheme,
    getAllThemes: () => [],
    getTheme: () => undefined,
    setTheme: () => ({ success: false, error: `Themes are not available to ${displayName} extensions yet` }),
    onTerminalInput: (handler) => {
      if (typeof handler !== "function") return () => {};
      const id = host.register((payload) => handler(payload.data));
      const subscription = call("ui.onTerminalInput", scope, id);
      return () => {
        call("ui.offTerminalInput", scope, subscription);
        host.unregister(id);
      };
    },
    setWorkingIndicator: (options) => {
      call("ui.setWorkingIndicator", scope, options === undefined ? null : { frames: options.frames, intervalMs: options.intervalMs });
    },
    setFooter: (factory) => {
      call("ui.setFooter", scope, { component: componentFromFactory(factory, [tuiStub, stubTheme(), footerDataStub]) });
    },
    setHeader: (factory) => {
      call("ui.setHeader", scope, { component: componentFromFactory(factory, [tuiStub, stubTheme()]) });
    },
    custom: (factory, options) => {
      const customId = nextCustom++;
      let finished = false;
      const done = (value) => {
        if (finished) return;
        finished = true;
        call("ui.customDone", 0, { customId, value: value === undefined ? null : value });
      };
      return callAsync("ui.custom", scope, {
        customId,
        component: componentFromFactory(factory, [tuiStub, stubTheme(), keybindingsStub, done]),
        options: options === undefined ? null : JSON.parse(JSON.stringify(options, (_k, v) => (typeof v === "function" ? undefined : v))),
      }).then((value) => {
        finished = true;
        return orUndefined(value);
      });
    },
    addAutocompleteProvider: (factory) => {
      call("ui.addAutocompleteProvider", scope, {
        component: componentFromFactory(factory, [{ getSuggestions: async () => null, applyCompletion: (t, c) => ({ lines: t, cursorLine: c.cursorLine, cursorCol: c.cursorCol }) }]),
      });
    },
    setEditorComponent: (factory) => {
      call("ui.setEditorComponent", scope, {
        component: componentFromFactory(factory, [tuiStub, stubTheme(), keybindingsStub]),
      });
    },
    getEditorComponent: () => undefined,
    getToolsExpanded: () => call("ui.getToolsExpanded", scope, null),
    setToolsExpanded: (expanded) => {
      call("ui.setToolsExpanded", scope, expanded === true);
    },
  });

  const normalizeContext = (context) => {
    const hasPrompt = context.systemPrompt !== undefined && context.systemPrompt.length > 0;
    const hasTools = Array.isArray(context.tools) && context.tools.length > 0;
    if (!hasPrompt && !hasTools) return { messages: context.messages };
    const head = {
      role: "system",
      content: context.systemPrompt ?? "",
      ...(hasTools ? { toolsAdded: context.tools } : {}),
      timestamp: 0,
    };
    return { messages: [head, ...context.messages] };
  };
  const requestOptions = (options) => {
    if (!options) return {};
    const { signal: _signal, onPayload: _p, onResponse: _r, onProviderStreamEvent: _e, ...rest } = options;
    return rest;
  };
  const makeModelRegistry = (scope) => {
    const streamOf = (method, model, context, options) => {
      const queue = [];
      let iterators = 0;
      let finished = false;
      let failure;
      let outcome;
      let started;
      let inflight;
      let streamId;
      const start = () => {
        started ??= callAsync(method, scope, {
          model: { provider: model.provider, id: model.id },
          context: normalizeContext(context),
          options: requestOptions(options),
          signal: options?.signal?.__ref,
        }).then((reply) => {
          streamId = reply.id;
        });
        return started;
      };
      start().catch(() => {});
      const settle = (error) => {
        finished = true;
        if (error !== undefined) failure = { error };
      };
      const pull = () => {
        inflight ??= start()
          .then(() => callAsync("models.streamNext", scope, { id: streamId }))
          .then(
            (reply) => {
              if (reply.done) {
                outcome = { value: reply.result };
                settle();
              } else if (iterators > 0) {
                queue.push(reply.event);
              }
            },
            (error) => settle(error),
          )
          .then(() => {
            inflight = undefined;
          });
        return inflight;
      };
      const result = async () => {
        while (!finished) await pull();
        if (failure) throw failure.error;
        return outcome.value;
      };
      return {
        result,
        async *[Symbol.asyncIterator]() {
          iterators++;
          try {
            while (true) {
              if (queue.length > 0) yield queue.shift();
              else if (finished) {
                if (failure) throw failure.error;
                return;
              } else await pull();
            }
          } finally {
            if (--iterators === 0) queue.length = 0;
          }
        },
      };
    };
    return {
    find: (provider, id) => orUndefined(call("models.find", scope, { provider, id })),
    findOfType: (type, provider, id) => orUndefined(call("models.findOfType", scope, { type, provider, id })),
    getAll: () => call("models.getAll", scope, null),
    getAvailable: () => call("models.getAvailable", scope, null),
    getModelsOfType: (type, provider) => call("models.getModelsOfType", scope, { type, provider }),
    getModelOfType: (type, provider, id) => orUndefined(call("models.getModelOfType", scope, { type, provider, id })),
    getAvailableOfType: (type, provider) => Promise.resolve(call("models.getAvailableOfType", scope, { type, provider })),
    hasConfiguredAuth: (model) => call("models.hasConfiguredAuth", scope, { provider: model.provider, id: model.id }),
    getError: () => orUndefined(call("models.getError", scope, null)),
    getProviderAuthStatus: (provider) => {
      const status = call("models.getProviderAuthStatus", scope, provider);
      return { configured: status.configured, ...(status.source ? { source: status.source } : {}), ...(status.label ? { label: status.label } : {}) };
    },
    getProviderDisplayName: (provider) => call("models.getProviderDisplayName", scope, provider),
    getApiKeyAndHeaders: (model) =>
      callAsync("models.getApiKeyAndHeaders", scope, { model: { provider: model.provider, id: model.id } }).then((result) =>
        result.ok
          ? { ok: true, apiKey: orUndefined(result.apiKey), headers: result.headers, baseUrl: result.baseUrl, env: result.env }
          : result,
      ),
    getApiKeyForProvider: (provider) => callAsync("models.getApiKeyForProvider", scope, provider).then(orUndefined),
    complete: (model, context, options) =>
      callAsync("models.complete", scope, {
        model: { provider: model.provider, id: model.id },
        context: normalizeContext(context),
        options: requestOptions(options),
        signal: options?.signal?.__ref,
      }),
    stream: (model, context, options) => streamOf("models.stream", model, context, options),
    streamSimple: (model, context, options) => streamOf("models.streamSimple", model, context, options),
    classify: (model, context, options) =>
      callAsync("models.classify", scope, {
        model: { provider: model.provider, id: model.id },
        context,
        options: requestOptions(options),
        signal: options?.signal?.__ref,
      }),
    };
  };

  const makeSessionManager = (scope) => ({
    getEntries: () => call("session.entries", scope, null),
    getBranch: (fromId) => call("session.branch", scope, fromId ?? null),
    getLeafId: () => call("session.leafId", scope, null),
    getLeafEntry: () => orUndefined(call("session.leafEntry", scope, null)),
    getEntry: (id) => orUndefined(call("session.entry", scope, id)),
    getLabel: (id) => orUndefined(call("session.label", scope, id)),
    getChildren: (id) => call("session.children", scope, id),
    getSessionFile: () => orUndefined(call("session.file", scope, null)),
    getSessionId: () => call("session.id", scope, null),
    getSessionName: () => orUndefined(call("session.name", scope, null)),
    getSessionDir: () => call("session.dir", scope, null),
    getCwd: () => call("session.cwd", scope, null),
    getHeader: () => orUndefined(call("session.header", scope, null)),
    isPersisted: () => call("session.persisted", scope, null),
    getTree: unsupported("sessionManager.getTree"),
  });

  const callbackHandle = (fn, wrap) => {
    if (typeof fn !== "function") return null;
    let id = 0;
    id = host.register((payload) => {
      host.unregister(id);
      return fn(wrap ? wrap(payload) : payload);
    });
    return id;
  };

  const makeCtx = (scope, command) => {
    const ctx = {
      ui: makeUi(scope),
      get mode() {
        return call("ctx.mode", scope, null);
      },
      get hasUI() {
        return call("ctx.hasUI", scope, null);
      },
      get cwd() {
        return call("ctx.cwd", scope, null);
      },
      sessionManager: makeSessionManager(scope),
      get model() {
        return orUndefined(call("ctx.model", scope, null));
      },
      get scopedModels() {
        return call("ctx.scopedModels", scope, null);
      },
      get thinkingLevel() {
        return orUndefined(call("ctx.thinkingLevel", scope, null));
      },
      get signal() {
        return call("signal.present", scope, "ctx") ? makeSignal(scope, "ctx") : undefined;
      },
      get modelRegistry() {
        return makeModelRegistry(scope);
      },
      isIdle: () => call("ctx.isIdle", scope, null),
      isProjectTrusted: () => call("ctx.isProjectTrusted", scope, null),
      abort: () => {
        call("ctx.abort", scope, null);
      },
      hasPendingMessages: () => call("ctx.hasPendingMessages", scope, null),
      shutdown: () => {
        call("ctx.shutdown", scope, null);
      },
      getContextUsage: () => orUndefined(call("ctx.contextUsage", scope, null)),
      compact: (options) => {
        call("ctx.compact", scope, {
          customInstructions: options?.customInstructions,
          onComplete: callbackHandle(options?.onComplete),
          onError: callbackHandle(options?.onError, (message) => new Error(message)),
        });
      },
      getSystemPrompt: () => call("ctx.systemPrompt", scope, null),
    };
    if (command) {
      ctx.waitForIdle = () => callAsync("ctx.waitForIdle", scope, null);
      const replaced = (callback) =>
        typeof callback === "function" ? host.register((_payload, inner) => callback(makeReplaced(inner))) : null;
      ctx.newSession = (options) => {
        const setup =
          typeof options?.setup === "function"
            ? host.register((_payload, inner) => options.setup(makeSetupManager(inner)))
            : null;
        return callAsync("ctx.newSession", scope, {
          setup,
          parentSession: options?.parentSession,
          withSession: replaced(options?.withSession),
        });
      };
      ctx.fork = (entryId, options) =>
        callAsync("ctx.fork", scope, {
          entryId,
          position: options?.position,
          withSession: replaced(options?.withSession),
        });
      ctx.navigateTree = (targetId, options) => callAsync("ctx.navigateTree", scope, { targetId, ...options });
      ctx.switchSession = (sessionPath, options) =>
        callAsync("ctx.switchSession", scope, { sessionPath, withSession: replaced(options?.withSession) });
      ctx.reload = () => callAsync("ctx.reload", scope, null);
      ctx.getSystemPromptOptions = () => {
        if (!flushSystemPromptOptions(scope)) return liveSystemPromptOptions;
        const fresh = call("ctx.systemPromptOptions", scope, null);
        if (liveSystemPromptOptions === undefined) {
          liveSystemPromptOptions = fresh;
        } else {
          for (const key of Object.keys(liveSystemPromptOptions)) delete liveSystemPromptOptions[key];
          Object.assign(liveSystemPromptOptions, fresh);
        }
        syncedSystemPromptOptions = JSON.stringify(liveSystemPromptOptions);
        return liveSystemPromptOptions;
      };
    }
    return ctx;
  };

  const makeToolCtx = (scope) => {
    const ctx = makeCtx(scope, false);
    Object.defineProperty(ctx, "tools", {
      get: () => call("ctx.tools", scope, null),
      enumerable: false,
    });
    ctx.executeTool = (name, args, options) => {
      const onUpdate =
        typeof options?.onUpdate === "function" ? host.register((partial) => options.onUpdate(partial)) : null;
      const running = callAsync("ctx.executeTool", scope, { name, args, onUpdate });
      return onUpdate === null ? running : running.finally(() => host.unregister(onUpdate));
    };
    return ctx;
  };

  const makeSetupManager = (scope) => ({
    appendMessage: (message) => call("setup.appendMessage", scope, message),
    appendCustomEntry: (customType, data) => call("setup.appendCustomEntry", scope, { customType, data }),
    appendSessionInfo: (name) => call("setup.appendSessionInfo", scope, name),
    appendLabelChange: (targetId, label) => call("setup.appendLabelChange", scope, { targetId, label }),
    getEntries: () => call("setup.entries", scope, null),
  });

  const makeReplaced = (scope) => {
    const ctx = makeCtx(scope, true);
    ctx.sendMessage = (message, options) => {
      call("ctx.sendMessage", scope, { message, options });
      return Promise.resolve();
    };
    ctx.sendUserMessage = (content, options) => {
      call("ctx.sendUserMessage", scope, { content, options });
      return Promise.resolve();
    };
    return ctx;
  };

  hide("__pixy_host", host);

  return function createApi() {
    const reportListenerError = (channel, error) => {
      call(tags.reportError, 0, { event: `events:${channel}`, error: error?.message ?? String(error) });
    };
    const channels = new Map();
    const eventBus = {
      emit(channel, data) {
        const local = channels.get(channel);
        if (local !== undefined && local.listeners.size > 0) {
          for (const listener of [...local.listeners]) {
            try {
              const result = listener(data);
              if (result !== null && typeof result === "object" && typeof result.catch === "function") {
                result.catch((error) => reportListenerError(channel, error));
              }
            } catch (error) {
              reportListenerError(channel, error);
            }
          }
        }
        call(tags["events.emit"], 0, { channel, data });
      },
      on(channel, handler) {
        let entry = channels.get(channel);
        if (entry === undefined) {
          entry = { listeners: new Set(), subscription: null, handler: null };
          channels.set(channel, entry);
          const id = host.register((payload) => {
            for (const listener of [...entry.listeners]) {
              try {
                const result = listener(payload.data);
                if (result !== null && typeof result === "object" && typeof result.catch === "function") {
                  result.catch((error) => reportListenerError(channel, error));
                }
              } catch (error) {
                reportListenerError(channel, error);
              }
            }
            return undefined;
          });
          entry.handler = id;
          entry.subscription = call(tags["events.on"], 0, { channel, handler: id });
        }
        entry.listeners.add(handler);
        return () => {
          entry.listeners.delete(handler);
          if (entry.listeners.size === 0 && channels.get(channel) === entry) {
            channels.delete(channel);
            call(tags.off, 0, entry.subscription);
            host.unregister(entry.handler);
          }
        };
      },
    };
    const renderHandler = host.register((payload) => {
      const entry = components.get(payload.id);
      if (entry === undefined) return [];
      const lines = instanceOf(entry).render(payload.width);
      return Array.isArray(lines) ? lines.map(String) : [];
    });
    const inputHandler = host.register((payload) => {
      const entry = components.get(payload.id);
      if (entry === undefined) return null;
      const instance = instanceOf(entry);
      if (typeof instance.handleInput === "function") instance.handleInput(payload.data);
      return null;
    });
    const releaseHandler = host.register((payload) => {
      const entry = components.get(payload.id);
      components.delete(payload.id);
      if (entry?.instance && typeof entry.instance.dispose === "function") entry.instance.dispose();
      return null;
    });
    call(tags.registerComponentHost, 0, { render: renderHandler, release: releaseHandler, input: inputHandler });
    const pixy = {
      on(event, handler) {
        if (typeof handler !== "function") throw new Error(`${onUsage}("${event}") needs a handler function`);
        const id = host.register((payload, scope) => {
          const eventObject = payload.event;
          const handlerCtx =
            event === "project_trust"
              ? { cwd: eventObject.cwd, mode: eventObject.mode, hasUI: eventObject.hasUI, ui: makeUi(scope) }
              : makeCtx(scope, false);
          return Promise.resolve(handler(eventObject, handlerCtx)).then((result) => {
            if (event === "user_bash" && typeof result?.operations?.exec === "function") {
              const operations = result.operations;
              const exec = host.register((request, inner) => {
                const signal = request.hasSignal ? makeSignal(inner, "tool") : undefined;
                const onData = (chunk) => {
                  call("bash.data", inner, typeof chunk === "string" ? { text: chunk } : { bytes: Array.from(chunk) });
                };
                return Promise.resolve(operations.exec(request.command, request.cwd, { onData, signal })).then(
                  (outcome) => {
                    host.unregister(exec);
                    return outcome;
                  },
                );
              });
              result = { ...result, operations: { exec } };
            }
            return { result: result === undefined ? null : result, event: eventObject };
          });
        });
        const subscription = call(tags.on, 0, { event, handler: id });
        return () => {
          call(tags.off, 0, subscription);
          host.unregister(id);
        };
      },

      registerTool(tool) {
        if (typeof tool?.parameters !== "object" || tool.parameters === null || Array.isArray(tool.parameters)) {
          throw new Error(`Tool "${tool?.name}" must define an object parameter schema.`);
        }
        if (typeof tool.execute !== "function") throw new Error(`Tool "${tool.name}" must define execute().`);
        const execute = host.register((payload, scope) => {
          return tool.execute(
            payload.toolCallId,
            payload.params,
            payload.hasSignal ? makeSignal(scope, "tool") : undefined,
            (partial) => {
              call("tool.update", scope, partial);
            },
            makeToolCtx(scope),
          );
        });
        const prepare =
          typeof tool.prepareArguments === "function"
            ? host.register((payload) => tool.prepareArguments(payload.args))
            : null;
        call(tags.registerTool, 0, {
          name: tool.name,
          label: tool.label,
          description: tool.description,
          parameters: tool.parameters,
          promptSnippet: tool.promptSnippet,
          promptGuidelines: tool.promptGuidelines,
          outputSchema: tool.outputSchema,
          executionMode: tool.executionMode,
          defaultActive: tool.defaultActive,
          exposure: tool.exposure,
          annotations: tool.annotations,
          execute,
          prepareArguments: prepare,
          ...rendererHandles(tool),
        });
      },

      registerCommand(name, options) {
        if (typeof name !== "string" || name.length === 0) {
          throw new Error(
            `Command must have a non-empty string name. Use ${registerCommandUsage}("name", { description, handler }).`,
          );
        }
        if (typeof options?.handler !== "function") {
          throw new Error(`Command "/${name}" must define handler().`);
        }
        const handler = host.register((payload, scope) => options.handler(payload.args, makeCtx(scope, true)));
        const completions =
          typeof options.getArgumentCompletions === "function"
            ? host.register((payload) => options.getArgumentCompletions(payload.prefix))
            : null;
        call(tags.registerCommand, 0, { name, description: options.description, handler, completions });
      },

      registerShortcut(shortcut, options) {
        if (typeof options?.handler !== "function") throw new Error(`Shortcut "${shortcut}" must define handler().`);
        const handler = host.register((_payload, scope) => options.handler(makeCtx(scope, false)));
        call(tags.registerShortcut, 0, { shortcut, description: options.description, handler });
      },

      registerFlag(name, options) {
        call(tags.registerFlag, 0, {
          name,
          description: options?.description,
          type: options?.type,
          default: options?.default,
        });
      },

      getFlag: (name) => orUndefined(call(tags.getFlag, 0, name)),
      sendMessage: (message, options) => {
        call(tags.sendMessage, 0, { message, options });
      },
      sendUserMessage: (content, options) => {
        call(tags.sendUserMessage, 0, { content, options });
      },
      appendEntry: (customType, data) => {
        call(tags.appendEntry, 0, { customType, data });
      },
      appendUsage: (record) => {
        call(tags.appendUsage, 0, record);
      },
      setSessionName: (name) => {
        call(tags.setSessionName, 0, name);
      },
      getSessionName: () => orUndefined(call(tags.getSessionName, 0, null)),
      setLabel: (entryId, label) => {
        call(tags.setLabel, 0, { entryId, label });
      },
      exec: async (command, args, options) => {
        const maxBuffer = options?.maxBuffer;
        if (maxBuffer !== undefined) {
          const limit = call("exec.maxBuffer", 0, null);
          if (!Number.isInteger(maxBuffer) || maxBuffer < 0 || maxBuffer > limit) {
            throw new RangeError(`maxBuffer must be an integer between 0 and ${limit} bytes`);
          }
        }
        return callAsync(tags.exec, 0, {
          command,
          args: args ?? [],
          cwd: options?.cwd,
          timeout: options?.timeout,
          maxBuffer,
          signal: options?.signal?.__ref,
        });
      },
      fs: {
        readFile: (path, options) =>
          callAsync(tags["fs.readFile"], 0, { path, encoding: options?.encoding, signal: options?.signal?.__ref }),
        writeFile: (path, data, options) =>
          callAsync(tags["fs.writeFile"], 0, {
            path,
            data,
            encoding: options?.encoding,
            flag: options?.flag,
            signal: options?.signal?.__ref,
          }).then(() => undefined),
        readdir: (path, options) => callAsync(tags["fs.readdir"], 0, { path, signal: options?.signal?.__ref }),
        stat: (path, options) => callAsync(tags["fs.stat"], 0, { path, signal: options?.signal?.__ref }),
        exists: (path, options) => callAsync(tags["fs.exists"], 0, { path, signal: options?.signal?.__ref }),
        mkdir: (path, options) =>
          callAsync(tags["fs.mkdir"], 0, { path, recursive: options?.recursive, signal: options?.signal?.__ref }).then(
            () => undefined,
          ),
        rm: (path, options) =>
          callAsync(tags["fs.rm"], 0, {
            path,
            recursive: options?.recursive,
            force: options?.force,
            signal: options?.signal?.__ref,
          }).then(() => undefined),
      },
      http: {
        fetch: (url, options) =>
          callAsync(tags["http.fetch"], 0, {
            url,
            method: options?.method,
            headers: options?.headers,
            body: options?.body,
            encoding: options?.encoding,
            timeout: options?.timeout,
            signal: options?.signal?.__ref,
          }),
      },
      getActiveTools: () => call(tags.getActiveTools, 0, null),
      getAllTools: () => call(tags.getAllTools, 0, null),
      getSettings: () => call(tags.getSettings, 0, null),
      setActiveTools: (names) => {
        call(tags.setActiveTools, 0, names);
      },
      getCommands: () => call(tags.getCommands, 0, null),
      getThinkingLevel: () => orUndefined(call(tags.getThinkingLevel, 0, null)),
      setThinkingLevel: (level) => {
        call(tags.setThinkingLevel, 0, level);
      },
      events: eventBus,
      registerProvider(name, config) {
        if (typeof name !== "string" || name.length === 0) {
          throw new Error("Provider name must be a non-empty string.");
        }
        const options = config ?? {};
        const payload = {
          name,
          displayName: options.name,
          baseUrl: options.baseUrl,
          apiKey: options.apiKey,
          api: options.api,
          headers: options.headers,
          authHeader: options.authHeader,
          models: (options.models ?? []).filter((model) => model.type === undefined || model.type === "chat"),
        };
        if (options.models === undefined) payload.models = undefined;
        const otherModels = (options.models ?? []).filter((model) => model.type === "image" || model.type === "classifier");
        if (otherModels.length > 0) {
          payload.otherModels = otherModels.map((model) => ({
            ...model,
            provider: name,
            api: model.api ?? options.api,
            baseUrl: model.baseUrl ?? options.baseUrl,
          }));
        }
        const byApi = (table, label) => (request, scope) => {
          const implementation = table?.[request.model.api];
          if (!implementation) throw new Error(`Provider ${name} has no ${label} implementation for "${request.model.api}"`);
          const callOptions = { ...request.options };
          if (request.options.hasSignal) callOptions.signal = makeSignal(scope, "tool");
          return label === "classifier"
            ? implementation.classify(request.model, request.context, callOptions)
            : implementation.generateImages(request.model, request.context, callOptions);
        };
        if (options.classifiers && Object.keys(options.classifiers).length > 0) {
          payload.classifier = host.register(byApi(options.classifiers, "classifier"));
        }
        if (options.images && Object.keys(options.images).length > 0) {
          payload.images = host.register(byApi(options.images, "image"));
        }
        if (typeof options.refreshModels === "function") {
          payload.refreshModels = host.register((request, scope) =>
            options.refreshModels({
              credential: request.credential ?? undefined,
              allowNetwork: request.allowNetwork,
              baseUrl: request.baseUrl ?? undefined,
              signal: makeSignal(scope, "tool"),
              publish: (models) => callAsync("models.publish", scope, { publisher: request.publisher, models }),
            }),
          );
        }
        if (typeof options.streamSimple === "function") {
          payload.streamSimple = host.register(async (request, scope) => {
            const streamOptions = { ...request.options };
            if (request.hasSignal) streamOptions.signal = makeSignal(scope, "tool");
            if (request.hasHooks) {
              const hook = (name, payload) => callAsync(name, scope, { streamId: request.streamId, payload });
              streamOptions.onPayload = async (body) => {
                const replaced = await hook("hooks.payload", body);
                return replaced === null ? undefined : replaced.payload;
              };
              streamOptions.onResponse = (response) => hook("hooks.response", response);
              streamOptions.onProviderStreamEvent = (data) => hook("hooks.streamEvent", data);
            }
            const stream = options.streamSimple(request.model, request.context, streamOptions);
            for await (const event of stream) call("provider.push", scope, { streamId: request.streamId, event });
            return null;
          });
        }
        const oauth = options.oauth;
        if (oauth) {
          payload.oauth = {
            name: oauth.name,
            isSubscription: oauth.isSubscription,
            login: host.register((request, scope) => {
              const authId = request.authId;
              const notify = (kind, info) => {
                call("auth.notify", scope, { authId, kind, ...info });
              };
              return oauth.login({
                onAuth: (info) => notify("auth_url", info),
                onDeviceCode: (info) => notify("device_code", info),
                onPrompt: (prompt) => callAsync("auth.prompt", scope, { authId, kind: "text", ...prompt }),
                onProgress: (message) => notify("progress", { message }),
                onManualCodeInput: () =>
                  callAsync("auth.prompt", scope, {
                    authId,
                    kind: "manual_code",
                    message: "Paste the authorization code",
                  }),
                onSelect: (prompt) =>
                  callAsync("auth.prompt", scope, { authId, kind: "select", ...prompt }).then(orUndefined),
                signal: makeSignal(scope, "tool"),
              });
            }),
            refreshToken: host.register((request, scope) =>
              oauth.refreshToken(request.credentials, makeSignal(scope, "tool")),
            ),
            getApiKey: host.register((request) => oauth.getApiKey(request.credentials)),
            modifyModels:
              typeof oauth.modifyModels === "function"
                ? host.register((request) => oauth.modifyModels(request.models, request.credentials))
                : null,
          };
        }
        call(tags.registerProvider, 0, payload);
      },
      unregisterProvider(name) {
        call(tags.unregisterProvider, 0, name);
      },
      registerMcpServer(name, config) {
        call(tags.registerMcpServer, 0, { name, config });
      },
      unregisterMcpServer(name) {
        call(tags.unregisterMcpServer, 0, name);
      },
      getMcpServers: () => call(tags.getMcpServers, 0, null),
      registerVirtualModel(model) {
        if (typeof model?.route !== "function") throw new Error("Virtual model must define route().");
        const route = host.register((request, scope) =>
          Promise.resolve(
            model.route({ ...request, signal: request.hasSignal ? makeSignal(scope, "tool") : undefined }, makeCtx(scope, false)),
          ).then((result) => ({
            model: result.model,
            thinkingLevel: result.thinkingLevel,
            state: result.state,
          })),
        );
        call(tags.registerVirtualModel, 0, {
          provider: model.provider,
          id: model.id,
          name: model.name,
          thinkingLevels: model.thinkingLevels,
          contextWindow: model.contextWindow,
          maxTokens: model.maxTokens,
          input: model.input,
          route,
        });
      },
      unregisterVirtualModel(provider, id) {
        call(tags.unregisterVirtualModel, 0, { provider, id });
      },
      registerMessageRenderer(customType, renderer) {
        if (typeof renderer !== "function") throw new Error(`Message renderer "${customType}" must be a function.`);
        const handler = host.register((payload) => {
          const component = renderer(payload.message, payload.options, stubTheme());
          return { componentId: componentFromInstance(component) };
        });
        call(tags.registerMessageRenderer, 0, { customType, handler });
      },
      registerEntryRenderer(customType, renderer) {
        if (typeof renderer !== "function") throw new Error(`Entry renderer "${customType}" must be a function.`);
        const handler = host.register((payload) => {
          const component = renderer(payload.entry, payload.options, stubTheme());
          return { componentId: componentFromInstance(component) };
        });
        call(tags.registerEntryRenderer, 0, { customType, handler });
      },
      registerMarkdownTransformer(transformer, options) {
        if (typeof transformer !== "function") throw new Error("Markdown transformer must be a function.");
        const handler = host.register((payload) => transformer(payload.markdown, payload.context));
        call(tags.registerMarkdownTransformer, 0, {
          handler,
          messageTypes: options?.messageTypes ? [...options.messageTypes] : undefined,
        });
      },
      registerToolRenderer(resolver) {
        if (typeof resolver !== "function") throw new Error("Tool renderer resolver must be a function.");
        const cache = new Map();
        const handler = host.register((payload) => {
          const name = payload.toolName;
          if (cache.has(name)) return cache.get(name);
          const renderers = resolver(name, () => previousRenderers(payload.previous));
          const reply = renderers ? rendererHandles(renderers) : null;
          cache.set(name, reply);
          return reply;
        });
        call(tags.registerToolRenderer, 0, { handler });
      },
      setModel: (model) => callAsync(tags.setModel, 0, model),
    };
    return pixy;
  };
})
