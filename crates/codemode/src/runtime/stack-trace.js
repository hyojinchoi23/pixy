(function (preludeFilename) {
	"use strict";
	const descriptor = Object.getOwnPropertyDescriptor(Error, "prepareStackTrace");
	const traces = new WeakMap();
	const keepExternalLine = (line) => line.trim() && !line.includes(preludeFilename);
	const externalFrames = (stack) => stack.split("\n").filter(keepExternalLine);
	const apply = Reflect.apply;
	let methods;
	let prepare = descriptor.get.call(Error);

	function capture(error, frames) {
		if (frames === null) return null;
		if (methods === undefined) {
			const { getFileName, getFunctionName, getFunction, getLineNumber, getColumnNumber, isNative } = frames[0];
			methods = { getFileName, getFunctionName, getFunction, getLineNumber, getColumnNumber, isNative };
		}
		const visible = [];
		let stack = "";
		for (const frame of frames) {
			const filename = methods.getFileName.call(frame);
			const name = methods.getFunctionName.call(frame);
			const line = methods.getLineNumber.call(frame);
			const position = line === null ? "" : ":" + line + ":" + (methods.getColumnNumber.call(frame) ?? -1);
			let text;
			if (methods.isNative.call(frame)) {
				text = "    at " + (name ?? "<anonymous>") + " (native)";
			} else if (methods.getFunction.call(frame) === null) {
				text = "    at " + filename + position;
			} else {
				text = "    at " + (name ?? "<anonymous>") + " (" + (filename ?? "<null>") + position + ")";
			}
			stack += text + "\n";
			if (filename !== preludeFilename) {
				if (name?.includes(preludeFilename) || name?.includes("\n")) {
					for (const line of externalFrames(text)) visible.push(line);
				} else visible.push(text);
			}
		}
		if ((typeof error === "object" && error !== null) || typeof error === "function") {
			traces.set(error, { stack, visible });
		}
		return stack;
	}

	return {
		capture,
		install(prepareDefault) {
			descriptor.set.call(Error, prepareDefault);
			try {
				throw new Error();
			} catch {}
			Object.defineProperty(Error, "prepareStackTrace", {
				...descriptor,
				get: new Proxy(descriptor.get, {
					apply(target, receiver, args) {
						const current = apply(target, receiver, args);
						return current === prepareDefault ? prepare : current;
					},
				}),
				set: new Proxy(descriptor.set, {
					apply(target, receiver, args) {
						const next = args[0];
						apply(target, receiver, [typeof next === "function" ? next : prepareDefault]);
						prepare = next;
					},
				}),
			});
		},
		frames(error, stack) {
			const trace = traces.get(error);
			return trace && trace.stack === stack ? trace.visible : externalFrames(stack);
		},
	};
})
