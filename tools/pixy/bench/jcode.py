#!/usr/bin/env python3
import argparse
import importlib.util
import json
import os
import platform
import re
import shutil
import signal
import socket
import statistics
import subprocess
import tempfile
import threading
import time
import queue

HERE = os.path.dirname(os.path.abspath(__file__))


def load(name):
    spec = importlib.util.spec_from_file_location(name, os.path.join(HERE, f"{name}.py"))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


baseline = load("baseline")
serve = load("serve")

UNITS = {"B": 1, "KB": 1024, "MB": 1024**2, "GB": 1024**3}
FOOTPRINT_LINE = re.compile(r"Footprint:\s*([\d.]+)\s*(B|KB|MB|GB)")
PROMPT = "run the check"
DETAIL = False
TURN = True
HOST_TRACE = True
RAW = []
TIMING_LINE = re.compile(r"pixy serve: timing session=(\S+) event=(\S+) t_us=(\d+)")


def read_host_timing(path):
    marks = {}
    with open(path, errors="replace") as handle:
        for line in handle:
            match = TIMING_LINE.search(line)
            if match:
                marks.setdefault(match.group(1), {})[match.group(2)] = int(match.group(3))
    return marks


def tree_pids(root_pid, pgid=None):
    out = subprocess.run(["ps", "-axo", "pid=,ppid=,pgid="], capture_output=True, text=True).stdout
    children = {}
    group = set()
    for line in out.splitlines():
        parts = line.split()
        if len(parts) != 3:
            continue
        pid, ppid, pg = (int(x) for x in parts)
        children.setdefault(ppid, []).append(pid)
        if pgid is not None and pg == pgid:
            group.add(pid)
    seen = set()
    stack = [root_pid]
    while stack:
        pid = stack.pop()
        if pid in seen:
            continue
        seen.add(pid)
        stack.extend(children.get(pid, []))
    return seen | group


def rss_mb(pids):
    out = subprocess.run(["ps", "-o", "pid=,rss=", "-p", ",".join(str(p) for p in pids)], capture_output=True, text=True).stdout
    return sum(int(line.split()[1]) for line in out.splitlines() if line.strip()) / 1024


def footprint_mb(pids):
    total = 0.0
    for pid in pids:
        out = subprocess.run(["footprint", "-p", str(pid)], capture_output=True, text=True).stdout
        match = FOOTPRINT_LINE.search(out)
        if match:
            total += float(match.group(1)) * UNITS[match.group(2)] / 1024**2
    return total


def sample(pids):
    pids = sorted(pids)
    return {"rss_mb": rss_mb(pids), "footprint_mb": footprint_mb(pids), "processes": len(pids)}


def sample_roots(roots):
    pids = set()
    for root, pgid in roots:
        pids |= tree_pids(root, pgid)
    result = sample(pids)
    if DETAIL:
        result["_dirty_by_category_mb_regions"] = categories(pids)
    return result


def median_of(runs, key):
    values = [r[key] for r in runs if r.get(key) is not None]
    return statistics.median(values) if values else None


def summarize(runs):
    out = {}
    for k in runs[0].keys():
        out[k] = runs[0][k] if k.startswith("_") else median_of(runs, k)
    return out


def categories(pids):
    merged = {}
    for pid in sorted(pids):
        out = subprocess.run(["footprint", "-p", str(pid)], capture_output=True, text=True).stdout
        for line in out.splitlines():
            match = re.match(r"\s*([\d.]+)\s*(B|KB|MB|GB)\s+([\d.]+)\s*(B|KB|MB|GB)\s+([\d.]+)\s*(B|KB|MB|GB)\s+(\d+)\s+(.+?)\s*$", line)
            if match:
                dirty = float(match.group(1)) * UNITS[match.group(2)] / 1024**2
                regions = int(match.group(7))
                name = match.group(8)
                if name in merged:
                    merged[name][0] += dirty
                    merged[name][1] += regions
                else:
                    merged[name] = [dirty, regions]
    return {k: [round(v[0], 2), v[1]] for k, v in sorted(merged.items(), key=lambda kv: -kv[1][0])[:12]}


def pixy_run(binary, root, count, settle):
    base = os.path.join(root, f"pixy-{count}")
    scenario_home, _ = baseline.agent_home(base, "tool-bash")
    started = time.perf_counter()
    trace_path = os.path.join(base, "serve.stderr")
    trace_file = open(trace_path, "w") if HOST_TRACE else None
    proc = subprocess.Popen(
        [binary, "serve"] + (["--trace-timing"] if HOST_TRACE else []), env=serve.serve_env(scenario_home), stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL, stderr=trace_file or subprocess.DEVNULL, start_new_session=True,
    )
    try:
        endpoint = os.path.join(scenario_home, ".pixy", "agent", "serve.sock")
        link = None
        while link is None:
            if proc.poll() is not None:
                raise SystemExit("pixy serve exited early")
            if time.perf_counter() - started > 60:
                raise SystemExit("pixy serve did not listen in 60s")
            try:
                link = serve.Link(endpoint)
            except OSError:
                time.sleep(0.01)
        ready_ms = (time.perf_counter() - started) * 1000
        sessions = []
        for i in range(count):
            work = os.path.join(base, f"work-{i}")
            os.makedirs(work, exist_ok=True)
            reply = link.request({"type": "host.create", "cwd": work, "args": ["--model", "mock/mock-1", "--no-session"]})
            sessions.append(reply["data"]["session"])
        first_event = []
        settled = []
        observed_us = {}
        sent_us = {}
        if sessions and TURN:
            sent = time.perf_counter()
            for session in sessions:
                sent_us[session] = time.time_ns() // 1000
                link.send({"id": f"p-{session}", "type": "prompt", "session": session, "message": PROMPT})
            digest = {s: False for s in sessions}
            seen_first = set()
            done = set()
            deadline = time.monotonic() + 120
            while len(done) < len(sessions):
                if time.monotonic() > deadline:
                    raise SystemExit("pixy sessions did not settle in time")
                message = link.recv()
                session = message.get("session")
                if session not in digest:
                    continue
                now = (time.perf_counter() - sent) * 1000
                if message.get("type") == "message_start" and message["message"]["role"] == "assistant" and session not in seen_first:
                    seen_first.add(session)
                    first_event.append(now)
                if message.get("type") == "message_end" and message["message"]["role"] == "assistant":
                    if any(b.get("type") == "text" and "digest=" in b["text"] for b in message["message"]["content"]):
                        digest[session] = True
                if message.get("type") == "agent_settled":
                    if not digest[session]:
                        raise SystemExit(f"pixy session {session} settled without a digest")
                    done.add(session)
                    settled.append(now)
                    observed_us[session] = time.time_ns() // 1000
        time.sleep(settle)
        result = sample_roots([(proc.pid, os.getpgid(proc.pid))])
        result.update({
            "ready_ms": ready_ms,
            "first_event_ms": statistics.median(first_event) if first_event else None,
            "settled_ms": statistics.median(settled) if settled else None,
            "last_settled_ms": max(settled) if settled else None,
        })
        host_ms = []
        publish_ms = []
        raw = []
        marks = read_host_timing(trace_path) if HOST_TRACE and sessions and TURN else {}
        for session in sessions:
            mark = marks.get(session, {})
            record = {"session": session, "sent_us": sent_us.get(session), "observed_us": observed_us.get(session)}
            record.update({"host_recv_us": mark.get("prompt_received"), "host_settled_us": mark.get("agent_settled")})
            if record["host_recv_us"] is not None and record["host_settled_us"] is not None:
                record["host_turn_ms"] = (record["host_settled_us"] - record["host_recv_us"]) / 1000
                host_ms.append(record["host_turn_ms"])
            if record["host_settled_us"] is not None and record["observed_us"] is not None:
                record["publish_to_client_ms"] = (record["observed_us"] - record["host_settled_us"]) / 1000
                publish_ms.append(record["publish_to_client_ms"])
            raw.append(record)
        if host_ms:
            result["host_turn_ms"] = statistics.median(host_ms)
            result["host_turn_last_ms"] = max(host_ms)
        if publish_ms:
            result["publish_to_client_ms"] = statistics.median(publish_ms)
        RAW.append({"product": "pixy", "count": count, "base": base, "sessions": raw})
        return result
    finally:
        proc.kill()
        proc.wait()
        if trace_file:
            trace_file.close()


def pi_run(cmd, root, count, settle):
    procs = []
    try:
        started = time.perf_counter()
        for i in range(count):
            home, work = baseline.agent_home(os.path.join(root, f"pi-{count}-{i}"), "tool-bash")
            proc = subprocess.Popen(
                cmd + ["--model", "mock/mock-1", "--no-session", "--mode", "rpc"], cwd=work, env=baseline.env_for(home),
                stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True, start_new_session=True,
            )
            lines = queue.Queue()
            procs.append((proc, lines))

            def reader(p=proc, q=lines):
                for line in p.stdout:
                    q.put(line)
                q.put(None)

            threading.Thread(target=reader, daemon=True).start()
        sent = time.perf_counter()
        for i, (proc, _) in enumerate(procs):
            proc.stdin.write(json.dumps({"id": f"p{i}", "type": "prompt", "message": PROMPT}) + "\n")
            proc.stdin.flush()
        first_event = []
        settled = []
        deadline = time.monotonic() + 120
        for i, (_, lines) in enumerate(procs):
            first = None
            saw_digest = False
            while True:
                try:
                    line = lines.get(timeout=max(0.1, deadline - time.monotonic()))
                except queue.Empty:
                    raise SystemExit(f"pi session {i} timed out")
                if line is None:
                    raise SystemExit(f"pi session {i} exited early")
                try:
                    record = json.loads(line)
                except json.JSONDecodeError:
                    continue
                now = (time.perf_counter() - sent) * 1000
                if record.get("type") == "message_start" and record["message"]["role"] == "assistant" and first is None:
                    first = now
                if record.get("type") == "message_end" and record["message"]["role"] == "assistant":
                    if "digest=" in json.dumps(record["message"].get("content")):
                        saw_digest = True
                if record.get("type") == "agent_settled":
                    if not saw_digest:
                        raise SystemExit(f"pi session {i} settled without a digest")
                    settled.append(now)
                    first_event.append(first)
                    break
        time.sleep(settle)
        result = sample_roots([(p.pid, os.getpgid(p.pid)) for p, _ in procs])
        result.update({
            "ready_ms": None,
            "first_event_ms": statistics.median(first_event),
            "settled_ms": statistics.median(settled),
            "last_settled_ms": max(settled),
            "spawn_to_settled_ms": (time.perf_counter() - started) * 1000,
        })
        return result
    finally:
        for proc, _ in procs:
            proc.kill()
            proc.wait()


def debug_cmd(sock_path, cmd, session_id=None, timeout=120):
    sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    sock.settimeout(timeout)
    sock.connect(sock_path)
    request = {"type": "debug_command", "id": 1, "command": cmd}
    if session_id:
        request["session_id"] = session_id
    sock.sendall((json.dumps(request) + "\n").encode())
    data = b""
    try:
        while True:
            chunk = sock.recv(1 << 20)
            if not chunk:
                raise RuntimeError(f"{cmd[:40]}: connection closed")
            data += chunk
            while b"\n" in data:
                line, data = data.split(b"\n", 1)
                if not line.strip():
                    continue
                reply = json.loads(line)
                if reply.get("type") in (None, "debug_response") or "ok" in reply:
                    if not reply.get("ok", False):
                        raise RuntimeError(f"{cmd[:40]}: {reply.get('error') or reply.get('output')}")
                    return reply.get("output", "")
    finally:
        sock.close()


def jcode_run(binary, root, count, settle, api_base):
    base = os.path.join(root, f"jcode-{count}")
    home = os.path.join(base, "home")
    run = os.path.join(base, "run")
    work_root = os.path.join(base, "work")
    for d in (home, run, work_root):
        os.makedirs(d, exist_ok=True)
    env = dict(os.environ)
    env.update({
        "HOME": os.path.join(base, "userhome"),
        "JCODE_HOME": home,
        "JCODE_RUNTIME_DIR": run,
        "JCODE_TEMP_SERVER": "1",
        "JCODE_SERVER_OWNER_PID": str(os.getpid()),
        "JCODE_NO_TELEMETRY": "1",
        "JCODE_DEBUG_CONTROL": "1",
        "JCODE_MEMORY_ENABLED": "0",
        "JCODE_OPENAI_COMPAT_API_BASE": api_base,
        "JCODE_OPENAI_COMPAT_API_KEY_NAME": "JCODE_BENCH_KEY",
        "JCODE_OPENAI_COMPAT_ENV_FILE": "jcode-bench.env",
        "JCODE_OPENAI_COMPAT_DEFAULT_MODEL": "mock-1",
        "JCODE_BENCH_KEY": "test-key",
    })
    os.makedirs(env["HOME"], exist_ok=True)
    main_sock = os.path.join(run, "bench.sock")
    dbg_sock = os.path.join(run, "bench-debug.sock")
    log = open(os.path.join(base, "server.log"), "w")
    started = time.perf_counter()
    server = subprocess.Popen(
        [binary, "--no-update", "--no-selfdev", "--provider", "openai-compatible", "-m", "mock-1", "serve", "--socket", main_sock],
        cwd=work_root, env=env, stdin=subprocess.DEVNULL, stdout=log, stderr=log, start_new_session=True,
    )
    pgid = os.getpgid(server.pid)
    try:
        while not os.path.exists(dbg_sock):
            if server.poll() is not None:
                raise SystemExit("jcode serve exited early; see " + os.path.join(base, "server.log"))
            if time.perf_counter() - started > 60:
                raise SystemExit("jcode debug socket not ready in 60s")
            time.sleep(0.01)
        ready_ms = (time.perf_counter() - started) * 1000
        ids = []
        for i in range(count):
            work = os.path.join(base, f"work-{i}")
            os.makedirs(work, exist_ok=True)
            out = debug_cmd(dbg_sock, f"create_session:{work}")
            ids.append(json.loads(out)["session_id"])
        settled = []
        per_session = {}
        errors = []
        last = {}
        if ids and TURN:
            sent = time.perf_counter()

            def one(sid):
                try:
                    debug_cmd(dbg_sock, f"message:{PROMPT}", sid, timeout=120)
                    elapsed = (time.perf_counter() - sent) * 1000
                    settled.append(elapsed)
                    per_session[sid] = elapsed
                except Exception as exc:
                    errors.append(str(exc)[:200])

            threads = [threading.Thread(target=one, args=(sid,)) for sid in ids]
            for t in threads:
                t.start()
            for t in threads:
                t.join()
            if errors:
                raise SystemExit(f"jcode turn failed: {errors[:2]}")
            last["response"] = debug_cmd(dbg_sock, "last_response", ids[0])[:200]
            hist = json.loads(debug_cmd(dbg_sock, "history", ids[0]))
            last["tool_rows"] = sum(1 for m in hist if isinstance(m, dict) and m.get("role") == "tool")
            if "digest=" not in last["response"] or last["tool_rows"] < 1:
                raise SystemExit(f"jcode turn did not match scenario: {last}")
        RAW.append({"product": "jcode", "count": count, "base": base, "sessions": [{"session": sid, "settled_ms": per_session.get(sid)} for sid in ids]})
        time.sleep(settle)
        result = sample_roots([(server.pid, pgid)])
        result.update({
            "ready_ms": ready_ms,
            "first_event_ms": None,
            "settled_ms": statistics.median(settled) if settled else None,
            "last_settled_ms": max(settled) if settled else None,
        })
        return result
    finally:
        try:
            os.killpg(pgid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        server.wait()
        log.close()


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--pixy", required=True)
    parser.add_argument("--jcode", required=True)
    parser.add_argument("--pi", nargs="+", required=True)
    parser.add_argument("--api-base", default=f"{baseline.MOCK}/s/tool-bash")
    parser.add_argument("--runs", type=int, default=3)
    parser.add_argument("--settle", type=float, default=2.0)
    parser.add_argument("--counts", type=int, nargs="+", default=[0, 1, 5, 10])
    parser.add_argument("--detail", action="store_true")
    parser.add_argument("--no-turn", action="store_true")
    parser.add_argument("--skip-pi", action="store_true")
    parser.add_argument("--alternate-order", action="store_true", help="swap which product runs first on every other run")
    parser.add_argument("--no-host-trace", action="store_true", help="run pixy serve without --trace-timing")
    parser.add_argument("--raw-out", help="write per-session raw records of every run as JSON")
    args = parser.parse_args()
    global DETAIL, TURN, HOST_TRACE
    DETAIL = args.detail
    TURN = not args.no_turn
    HOST_TRACE = not args.no_host_trace
    if platform.system() != "Darwin":
        raise SystemExit("footprint measurement is macOS only")
    root = tempfile.mkdtemp(prefix="pjb-", dir="/tmp")
    out = {"os": f"{platform.system()} {platform.machine()}", "load_start": os.getloadavg()[0], "runs": args.runs, "results": {}}
    try:
        for count in args.counts:
            row = {}
            runs = {"pixy": [], "jcode": []}
            for r in range(args.runs):
                order = ["pixy", "jcode"]
                if args.alternate_order and r % 2 == 1:
                    order.reverse()
                for product in order:
                    run_root = os.path.join(root, f"r{r}")
                    if product == "pixy":
                        runs["pixy"].append(pixy_run(args.pixy, run_root, count, args.settle))
                    else:
                        runs["jcode"].append(jcode_run(args.jcode, run_root, count, args.settle, args.api_base))
                    RAW[-1]["run"] = r
            row["pixy"] = summarize(runs["pixy"])
            row["jcode"] = summarize(runs["jcode"])
            if count > 0 and not args.skip_pi and TURN:
                row["pi"] = summarize([pi_run(args.pi, os.path.join(root, f"r{r}"), count, args.settle) for r in range(args.runs)])
            out["results"][str(count)] = row
            out["load_end"] = os.getloadavg()[0]
            print(json.dumps({str(count): row}), flush=True)
    finally:
        shutil.rmtree(root, ignore_errors=True)
    out["load_end"] = os.getloadavg()[0]
    if args.raw_out:
        with open(args.raw_out, "w") as handle:
            json.dump({"order": "alternating" if args.alternate_order else "fixed", "runs": RAW}, handle, indent=1)
    print(json.dumps(out, indent=2))


if __name__ == "__main__":
    main()
