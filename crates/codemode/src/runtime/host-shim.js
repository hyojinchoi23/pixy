(function (host, deterministic) {
	"use strict";
	const NativeDate = Date;
	const nativeOffset = NativeDate.prototype.getTimezoneOffset;
	const define = (object, key, value) => {
		Object.defineProperty(object, key, { value, writable: true, enumerable: false, configurable: true });
	};

	delete globalThis.console;
	define(globalThis, "performance", Object.freeze({ now: () => host.elapsed() }));
	if (!deterministic) return;

	delete globalThis.WeakRef;
	delete globalThis.FinalizationRegistry;
	define(Math, "random", function random() {
		return host.random();
	});

	for (const part of ["FullYear", "Month", "Date", "Day", "Hours", "Minutes", "Seconds", "Milliseconds"]) {
		for (const verb of ["get", "set"]) {
			const utc = NativeDate.prototype[verb + "UTC" + part];
			if (typeof utc !== "function") continue;
			define(NativeDate.prototype, verb + part, {
				[verb + part](...args) {
					return utc.apply(this, args);
				},
			}[verb + part]);
		}
	}
	define(NativeDate.prototype, "getTimezoneOffset", function getTimezoneOffset() {
		return Number.isNaN(this.getTime()) ? NaN : 0;
	});
	const days = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
	const months = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
	const pad = (value, width) => String(Math.abs(value)).padStart(width, "0");
	function dateText(date) {
		const year = date.getUTCFullYear();
		return (
			days[date.getUTCDay()] + " " + months[date.getUTCMonth()] + " " + pad(date.getUTCDate(), 2) + " " +
			(year < 0 ? "-" : "") + pad(year, 4)
		);
	}
	function timeText(date) {
		return (
			pad(date.getUTCHours(), 2) + ":" + pad(date.getUTCMinutes(), 2) + ":" + pad(date.getUTCSeconds(), 2) +
			" GMT+0000 (Coordinated Universal Time)"
		);
	}
	const formatted = {
		toString: (date) => dateText(date) + " " + timeText(date),
		toDateString: dateText,
		toTimeString: timeText,
		toLocaleString: (date) => dateText(date) + " " + timeText(date),
		toLocaleDateString: dateText,
		toLocaleTimeString: timeText,
	};
	for (const name of Object.keys(formatted)) {
		const format = formatted[name];
		define(NativeDate.prototype, name, {
			[name]() {
				if (Number.isNaN(this.getTime())) return "Invalid Date";
				return format(this);
			},
		}[name]);
	}

	const dateOnly = /^\s*[+-]?\d{4,6}(-\d\d(-\d\d)?)?\s*$/;
	const zoned = /(?:\dZ|[+-]\d\d(?::?\d\d)?|\b(?:GMT|UTC|UT|Z|[ECMP][SD]T))\s*(?:\([^)]*\))?\s*$/i;
	function parseUtc(text) {
		const parsed = NativeDate.parse(text);
		if (Number.isNaN(parsed)) return parsed;
		const source = String(text);
		if (dateOnly.test(source) || zoned.test(source)) return parsed;
		return parsed - nativeOffset.call(new NativeDate(parsed)) * 60000;
	}

	function isNativeDate(value) {
		try {
			NativeDate.prototype.getTime.call(value);
			return true;
		} catch {
			return false;
		}
	}
	function toPrimitive(value) {
		const exotic = value[Symbol.toPrimitive];
		if (exotic !== undefined && exotic !== null) {
			if (typeof exotic !== "function") throw new TypeError("Symbol.toPrimitive is not a function");
			const result = exotic.call(value, "default");
			if (result === null || (typeof result !== "object" && typeof result !== "function")) return result;
			throw new TypeError("Cannot convert object to primitive value");
		}
		for (const method of ["valueOf", "toString"]) {
			const candidate = value[method];
			if (typeof candidate === "function") {
				const result = candidate.call(value);
				if (result === null || (typeof result !== "object" && typeof result !== "function")) return result;
			}
		}
		throw new TypeError("Cannot convert object to primitive value");
	}

	function VirtualDate(...args) {
		if (new.target === undefined) return new NativeDate(host.now()).toString();
		let created = args;
		if (args.length === 0) created = [host.now()];
		else if (args.length > 1) created = [NativeDate.UTC(...args)];
		else {
			let value = args[0];
			if (value !== null && typeof value === "object" && !isNativeDate(value)) value = toPrimitive(value);
			created = [typeof value === "string" ? parseUtc(value) : value];
		}
		return Reflect.construct(NativeDate, created, new.target);
	}
	Object.defineProperty(VirtualDate, "name", { value: "Date", configurable: true });
	Object.defineProperty(VirtualDate, "length", { value: 7, configurable: true });
	Object.defineProperty(VirtualDate, "prototype", { value: NativeDate.prototype, writable: false });
	define(VirtualDate, "now", function now() {
		return host.now();
	});
	define(VirtualDate, "parse", function parse(text) {
		return parseUtc(text);
	});
	define(VirtualDate, "UTC", NativeDate.UTC);
	define(NativeDate.prototype, "constructor", VirtualDate);
	define(globalThis, "Date", VirtualDate);
})
