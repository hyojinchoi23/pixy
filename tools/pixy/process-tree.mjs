import { execFile, spawn } from "node:child_process";
import { randomUUID } from "node:crypto";
import { readFile } from "node:fs/promises";
import { setTimeout as delay } from "node:timers/promises";
import { promisify } from "node:util";

const exec = promisify(execFile);
const cleanupTimeout = 60_000;
const inspectEnv = { PATH: "/usr/bin:/bin", LC_ALL: "C" };
const markerName = /^PIXY_E5_RUN_[a-f0-9]{32}$/u;

export async function waitForClose(closed, timeout = cleanupTimeout) {
	const timer = new AbortController();
	try {
		return await Promise.race([closed, delay(timeout, false, { signal: timer.signal })]);
	} finally {
		timer.abort();
	}
}

const darwinProcessTable = String.raw`
require "fiddle/import"
module LibProc
  extend Fiddle::Importer
  dlload "/usr/lib/libproc.dylib"
  typealias "uint32_t", "unsigned int"
  typealias "uint64_t", "unsigned long long"
  extern "int proc_listallpids(void*, int)"
  extern "int proc_pidinfo(int, int, uint64_t, void*, int)"
  BSD_INFO = struct([
    "uint32_t flags", "uint32_t status", "uint32_t exit_status", "uint32_t pid",
    "uint32_t parent", "uint32_t credentials[7]", "char names[48]",
    "uint32_t handles[6]", "uint64_t start_seconds", "uint64_t start_micros",
  ])
  PROC_PIDTBSDINFO = 3
  SSTOP = 4
  SZOMB = 5
end
module ProcArguments
  extend Fiddle::Importer
  dlload Fiddle.dlopen(nil)
  extern "int sysctl(void*, unsigned int, void*, void*, void*, size_t)"
  CTL_KERN = 1
  KERN_ARGMAX = 8
  KERN_PROCARGS2 = 49

  def self.capacity
    cap = "\0" * Fiddle::SIZEOF_INT
    size = [cap.bytesize].pack("J")
    abort "Could not get the macOS argument size limit" unless sysctl([CTL_KERN, KERN_ARGMAX].pack("i*"), 2, cap, size, nil, 0).zero?
    cap.unpack1("i")
  end

  def self.marked?(pid, marker, data)
    size = [data.bytesize].pack("J")
    unless sysctl([CTL_KERN, KERN_PROCARGS2, pid].pack("i*"), 3, data, size, nil, 0).zero?
      Process.getsid(pid)
      return false
    end
    args = data.byteslice(0, size.unpack1("J"))
    return false unless args.bytesize > Fiddle::SIZEOF_INT
    argc = args.unpack1("i")
    _, argv_and_env = args.byteslice(Fiddle::SIZEOF_INT..-1).split("\0", 2)
    return false unless argv_and_env
    argv_and_env.sub(/\A\0+/, "").split("\0", -1).drop(argc).include?(marker)
  end
end

def process_vanished?(pid)
  Process.kill(0, pid)
  false
rescue Errno::ESRCH
  true
rescue Errno::EPERM
  false
end

root = Integer(ARGV.fetch(0))
marker = ARGV[1]
arguments = "\0".b * ProcArguments.capacity if marker
capacity = 2 * LibProc.proc_listallpids(nil, 0) + 64
pids = "\0" * (capacity * Fiddle::SIZEOF_INT)
count = LibProc.proc_listallpids(pids, pids.bytesize)
abort "Could not enumerate macOS processes" unless count > 0 && count < capacity
info = LibProc::BSD_INFO.malloc
inconclusive = false
pids.unpack("i#{count}").each do |pid|
  next unless pid > 0
  sid = Process.getsid(pid)
  size = LibProc.proc_pidinfo(pid, LibProc::PROC_PIDTBSDINFO, 0, info, LibProc::BSD_INFO.size)
  if size != LibProc::BSD_INFO.size
    raise Errno::ESRCH if Fiddle.last_error == Errno::ESRCH::Errno
    Process.getsid(pid) if marker
    abort "Could not inspect trial process #{pid}" if sid == root
    next
  end
  state = { LibProc::SSTOP => "T", LibProc::SZOMB => "Z" }.fetch(info.status, "R")
  marked = marker && state != "Z" && info.credentials[2] == Process.uid &&
    ProcArguments.marked?(pid, marker, arguments)
  puts "#{pid} #{info.parent} #{sid} #{state} #{marked ? 1 : 0} #{info.start_seconds}.#{info.start_micros}"
rescue Errno::ESRCH
  inconclusive = true if marker && process_vanished?(pid)
end
puts "inconclusive" if inconclusive
`;

async function linuxHasMarker(pid, marker, signal) {
	try {
		const env = await readFile(`/proc/${pid}/environ`, { signal, encoding: "utf8" });
		return env.split("\0").includes(marker);
	} catch (error) {
		if (error.code === "ENOENT" || error.code === "ESRCH") return null;
		if (error.code === "EACCES" || error.code === "EPERM") return false;
		throw error;
	}
}

async function processTable(root, signal, marker) {
	const darwin = process.platform === "darwin";
	const [command, args] = darwin
		? ["/usr/bin/ruby", ["--disable=gems", "-e", darwinProcessTable, String(root)]]
		: ["ps", ["-axww", "-o", "pid=,ppid=,sid=,stat=,ruid=,lstart="]];
	if (darwin && marker) args.push(marker);
	const listing = exec(command, args, {
		env: inspectEnv, encoding: "utf8", maxBuffer: 8 * 1024 * 1024,
		signal, killSignal: "SIGKILL",
	});
	const { stdout } = await listing;
	const lines = stdout.trim().split("\n").filter((line) => line && Number(line.trim().split(/\s+/u)[0]) !== listing.child.pid);
	const inconclusive = darwin && lines.at(-1) === "inconclusive";
	if (inconclusive) lines.pop();
	const rows = await Promise.all(lines.map(async (line) => {
		const [pid, parent, sid, state, userOrMarker, ...started] = line.trim().split(/\s+/u);
		let marked = darwin && userOrMarker === "1";
		if (marker && process.platform === "linux" && Number(userOrMarker) === process.getuid() && !state.startsWith("Z")) {
			marked = await linuxHasMarker(pid, marker, signal);
		}
		return { pid: Number(pid), parent: Number(parent), session: Number(sid), state, started: started.join(" "), marked };
	}));
	return { rows, conclusive: !inconclusive && rows.every(({ marked }) => marked !== null) };
}

export async function runningProcesses(pids) {
	const { rows } = await processTable(0, AbortSignal.timeout(cleanupTimeout));
	return rows.filter(({ pid, state }) => pids.includes(pid) && !state.startsWith("Z")).map(({ pid }) => pid);
}

function signal(pid, name) {
	try {
		process.kill(pid, name);
	} catch (error) {
		if (error.code !== "ESRCH") throw error;
	}
}

export function spawnTrackedProcess(bin, args, options) {
	const name = `PIXY_E5_RUN_${randomUUID().replaceAll("-", "")}`;
	const inherited = Object.fromEntries(Object.entries(process.env).filter(([key]) => markerName.test(key)));
	const proc = spawn(bin, args, {
		...options,
		env: { ...(options.env ?? process.env), ...inherited, [name]: "1" },
	});
	const terminate = process.platform === "win32" ? async () => {
		proc.kill("SIGKILL");
		return [];
	} : trackProcessTree(proc, `${name}=1`);
	return { proc, terminate };
}

export function trackProcessTree(proc, marker, { readTable = processTable, sendSignal = signal } = {}) {
	const root = proc.pid;
	let known = new Map();
	let shutdown;
	let observation;
	async function scan(signal, marker) {
		const { rows, conclusive } = await readTable(root, signal, marker);
		const members = new Map(rows.filter((row) =>
			row.marked || known.get(row.pid)?.started === row.started ||
			(row.pid === root && proc.exitCode === null && proc.signalCode === null) ||
			row.session === root).map((row) => [row.pid, row]));
		const sessions = new Set([...members.values()].map(({ session }) => session));
		let previous;
		do {
			previous = members.size;
			for (const row of rows) {
				if (members.has(row.pid) || (!members.has(row.parent) && !sessions.has(row.session))) continue;
				members.set(row.pid, row);
				sessions.add(row.session);
			}
		} while (members.size !== previous);
		known = members;
		return { members: [...members.values()].filter(({ state }) => !state.startsWith("Z")), conclusive };
	}
	const scanning = new AbortController();
	const observe = () => {
		observation ??= scan(scanning.signal).catch(() => {}).finally(() => { observation = undefined; });
	};
	const watch = root && setInterval(observe, 100);
	watch?.unref();
	if (root) observe();

	async function terminate() {
		if (!root) return [];
		scanning.abort();
		await observation;
		const deadline = AbortSignal.timeout(cleanupTimeout);
		let leftovers;
		try {
			for (;;) {
				const { members, conclusive } = await scan(deadline, marker);
				if (!members.length) {
					if (conclusive) return leftovers ?? [];
					continue;
				}
				leftovers ??= members.filter(({ pid }) => pid !== root);
				for (const { pid } of members) sendSignal(pid, "SIGSTOP");
				const { members: frozen } = await scan(deadline, marker);
				if (frozen.every(({ state }) => state.startsWith("T"))) {
					for (const { pid } of frozen.reverse()) sendSignal(pid, "SIGKILL");
				}
			}
		} catch (error) {
			for (const { pid, state } of known.values()) {
				if (!state.startsWith("Z")) sendSignal(pid, "SIGKILL");
			}
			sendSignal(-root, "SIGKILL");
			throw new Error(`Could not confirm termination of Pixy trial ${root}: ${error.message}`, { cause: error });
		}
	}

	const stop = () => {
		clearInterval(watch);
		shutdown ??= terminate();
		return shutdown;
	};
	return stop;
}
