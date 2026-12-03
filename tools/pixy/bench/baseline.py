#!/usr/bin/env python3
import argparse
import json
import os
import platform
import queue
import re
import shutil
import statistics
import subprocess
import sys
import tempfile
import threading
import time

MOCK = "http://127.0.0.1:47431"


def agent_home(root, scenario):
    home = os.path.join(root, "home")
    agent = os.path.join(home, ".pixy", "agent")
    os.makedirs(agent, exist_ok=True)
    models = {
        "providers": {
            "mock": {
                "baseUrl": f"{MOCK}/s/{scenario}",
                "api": "openai-completions",
                "apiKey": "test-key",
                "models": [{"id": "mock-1", "name": "Mock 1", "contextWindow": 128000, "maxTokens": 4096}],
            }
        }
    }
    with open(os.path.join(agent, "models.json"), "w") as f:
        json.dump(models, f)
    with open(os.path.join(agent, "settings.json"), "w") as f:
        json.dump({"transport": "sse"}, f)
    work = os.path.join(root, "work")
    os.makedirs(work, exist_ok=True)
    return home, work


def env_for(home):
    env = dict(os.environ)
    env["HOME"] = home
    env.pop("PIXY_CODING_AGENT_DIR", None)
    return env


def tree_rss_kb(pid):
    out = subprocess.run(["ps", "-axo", "pid=,ppid=,rss="], capture_output=True, text=True).stdout
    children = {}
    rss = {}
    for line in out.splitlines():
        parts = line.split()
        if len(parts) != 3:
            continue
        p, pp, r = (int(x) for x in parts)
        children.setdefault(pp, []).append(p)
        rss[p] = r
    total = 0
    stack = [pid]
    while stack:
        p = stack.pop()
        total += rss.get(p, 0)
        stack.extend(children.get(p, []))
    return total


def startup(cmd, root, runs):
    home, work = agent_home(os.path.join(root, "startup"), "hello")
    times = []
    for _ in range(runs):
        t = time.perf_counter()
        subprocess.run(cmd + ["--version"], cwd=work, env=env_for(home), stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=True)
        times.append((time.perf_counter() - t) * 1000)
    return statistics.median(times)


def one_shot(cmd, root, runs, time_flag):
    home, work = agent_home(os.path.join(root, "oneshot"), "tool-bash")
    times = []
    peaks = []
    if time_flag == "-l":
        rss_pattern = r"(\d+)\s+maximum resident set size"
        rss_divisor = 1024 * 1024
    else:
        rss_pattern = r"Maximum resident set size \(kbytes\):\s+(\d+)"
        rss_divisor = 1024
    for _ in range(runs):
        t = time.perf_counter()
        proc = subprocess.run(
            ["/usr/bin/time", time_flag] + cmd + ["--model", "mock/mock-1", "--no-session", "-p", "run the check"],
            cwd=work,
            env=env_for(home),
            capture_output=True,
            text=True,
            stdin=subprocess.DEVNULL,
        )
        times.append((time.perf_counter() - t) * 1000)
        if proc.returncode != 0 or "digest=" not in proc.stdout:
            raise SystemExit(f"one-shot run failed: {proc.stdout[-500:]} {proc.stderr[-500:]}")
        match = re.search(rss_pattern, proc.stderr)
        if not match:
            raise SystemExit(f"/usr/bin/time did not report peak RSS: {proc.stderr[-500:]}")
        peaks.append(int(match.group(1)) / rss_divisor)
    return statistics.median(times), statistics.median(peaks)


def sessions(cmd, root, count, settle):
    def read_stdout(stdout, lines):
        try:
            with stdout:
                for line in stdout:
                    lines.put(line)
        finally:
            lines.put(None)

    procs = []
    try:
        for i in range(count):
            home, work = agent_home(os.path.join(root, f"session-{count}-{i}"), "tool-bash")
            proc = subprocess.Popen(
                cmd + ["--model", "mock/mock-1", "--no-session", "--mode", "rpc"],
                cwd=work,
                env=env_for(home),
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.DEVNULL,
                text=True,
            )
            lines = queue.Queue()
            procs.append((proc, lines))
            threading.Thread(target=read_stdout, args=(proc.stdout, lines), daemon=True).start()
        deadline = time.monotonic() + 60
        for i, (proc, _) in enumerate(procs):
            proc.stdin.write(json.dumps({"id": f"p{i}", "type": "prompt", "message": "run the check"}) + "\n")
            proc.stdin.flush()
        for i, (_, lines) in enumerate(procs):
            saw_digest = False
            while True:
                try:
                    line = lines.get(timeout=max(0, deadline - time.monotonic()))
                except queue.Empty:
                    raise SystemExit(f"rpc session {i + 1} timed out")
                if time.monotonic() >= deadline:
                    raise SystemExit(f"rpc session {i + 1} timed out")
                if line is None:
                    raise SystemExit(f"rpc session {i + 1} exited before agent_settled")
                try:
                    record = json.loads(line)
                except json.JSONDecodeError:
                    continue
                if record.get("type") == "agent_settled":
                    if not saw_digest:
                        raise SystemExit(f"rpc session {i + 1} settled without an assistant digest")
                    break
                if record.get("type") == "message_end":
                    message = record["message"]
                    if message["role"] == "assistant" and any(
                        block["type"] == "text" and "digest=" in block["text"] for block in message["content"]
                    ):
                        saw_digest = True
        time.sleep(settle)
        return sum(tree_rss_kb(proc.pid) for proc, _ in procs) / 1024
    finally:
        for proc, _ in procs:
            proc.kill()
            proc.wait()


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--label", required=True)
    parser.add_argument("--runs", type=int, default=7)
    parser.add_argument("--settle", type=float, default=2.0)
    parser.add_argument("cmd", nargs=argparse.REMAINDER)
    args = parser.parse_args()
    system = platform.system()
    if system == "Windows":
        raise SystemExit("Windows does not support peak RSS and session RSS measurements in this benchmark")
    if system not in ("Darwin", "Linux"):
        raise SystemExit(f"RSS measurements are unsupported on {system}")
    time_flag = "-l" if system == "Darwin" else "-v"
    if not os.access("/usr/bin/time", os.X_OK):
        raise SystemExit(f"RSS measurements require /usr/bin/time {time_flag}")
    if system == "Linux" and subprocess.run(
        ["/usr/bin/time", "-v", "/bin/true"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL
    ).returncode != 0:
        raise SystemExit("Linux RSS measurements require /usr/bin/time -v")
    cmd = [c for c in args.cmd if c != "--"]
    root = tempfile.mkdtemp(prefix="pixy-bench-")
    try:
        start_ms = startup(cmd, root, args.runs)
        shot_ms, shot_peak = one_shot(cmd, root, args.runs, time_flag)
        totals = {n: sessions(cmd, root, n, args.settle) for n in (1, 5, 10)}
    finally:
        shutil.rmtree(root, ignore_errors=True)
    per_additional = (totals[10] - totals[1]) / 9
    print(f"| {args.label} | {start_ms:.0f} | {shot_ms:.0f} | {shot_peak:.1f} | {totals[1]:.1f} | {totals[5]:.1f} | {totals[10]:.1f} | {per_additional:.1f} |")
    print(json.dumps({
        "label": args.label,
        "os": f"{platform.system()} {platform.machine()}",
        "startup_ms": round(start_ms, 1),
        "one_shot_ms": round(shot_ms, 1),
        "one_shot_peak_rss_mb": round(shot_peak, 1) if shot_peak else None,
        "rss_mb_sessions": {str(k): round(v, 1) for k, v in totals.items()},
        "rss_mb_per_additional_session": round(per_additional, 1),
    }), file=sys.stderr)


if __name__ == "__main__":
    main()
