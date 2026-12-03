#!/usr/bin/env python3
import argparse
import importlib.util
import json
import os
import platform
import shutil
import socket
import statistics
import subprocess
import sys
import tempfile
import threading
import time
import queue

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.abspath(os.path.join(HERE, "..", "..", ".."))
spec = importlib.util.spec_from_file_location("baseline", os.path.join(HERE, "baseline.py"))
baseline = importlib.util.module_from_spec(spec)
spec.loader.exec_module(baseline)


class Link:
    def __init__(self, path, deadline=60):
        self.sock = socket.socket(socket.AF_UNIX)
        self.sock.settimeout(deadline)
        self.sock.connect(path)
        self.buffer = b""
        self.next_id = 0
        hello = self.recv()
        assert hello["type"] == "host.hello", hello

    def send(self, message):
        self.sock.sendall((json.dumps(message) + "\n").encode())

    def recv(self):
        while b"\n" not in self.buffer:
            chunk = self.sock.recv(65536)
            if not chunk:
                raise SystemExit("pixy serve closed the connection")
            self.buffer += chunk
        line, self.buffer = self.buffer.split(b"\n", 1)
        return json.loads(line)

    def request(self, message):
        self.next_id += 1
        message = dict(message, id=f"r{self.next_id}")
        self.send(message)
        while True:
            reply = self.recv()
            if reply.get("type") == "response" and reply.get("id") == message["id"]:
                if not reply.get("success"):
                    raise SystemExit(f"command failed: {reply}")
                return reply


def serve_env(home):
    env = baseline.env_for(home)
    env["RUST_ANYTHING_REPO"] = REPO
    return env


def measure(binary, root, count, settle):
    home = os.path.join(root, f"serve-{count}", "home")
    agent = os.path.join(home, ".pixy", "agent")
    os.makedirs(agent, exist_ok=True)
    scenario_home, _ = baseline.agent_home(os.path.join(root, f"serve-{count}"), "tool-bash")
    started = time.perf_counter()
    proc = subprocess.Popen(
        [binary, "serve"], env=serve_env(scenario_home), stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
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
                link = Link(endpoint)
            except OSError:
                time.sleep(0.01)
        ready_ms = (time.perf_counter() - started) * 1000
        sessions = []
        create_times = []
        for i in range(count):
            work = os.path.join(root, f"serve-{count}", f"work-{i}")
            os.makedirs(work, exist_ok=True)
            t = time.perf_counter()
            reply = link.request({"type": "host.create", "cwd": work, "args": ["--model", "mock/mock-1", "--no-session"]})
            create_times.append((time.perf_counter() - t) * 1000)
            sessions.append(reply["data"]["session"])
        first_event = []
        settled = []
        if sessions:
            sent = time.perf_counter()
            for session in sessions:
                link.send({"id": f"p-{session}", "type": "prompt", "session": session, "message": "run the check"})
            digest = {s: False for s in sessions}
            seen_first = set()
            done = set()
            deadline = time.monotonic() + 120
            while len(done) < len(sessions):
                if time.monotonic() > deadline:
                    raise SystemExit("sessions did not settle in time")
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
                        raise SystemExit(f"session {session} settled without a digest")
                    done.add(session)
                    settled.append(now)
        total_ms = (time.perf_counter() - started) * 1000
        time.sleep(settle)
        rss = baseline.tree_rss_kb(proc.pid) / 1024
        return {
            "rss_mb": rss, "ready_ms": ready_ms,
            "create_ms": statistics.median(create_times) if create_times else None,
            "first_event_ms": statistics.median(first_event) if first_event else None,
            "settled_ms": statistics.median(settled) if settled else None,
            "spawn_to_settled_ms": total_ms if sessions else None,
        }
    finally:
        proc.kill()
        proc.wait()


def pi_first_response(cmd, root):
    home, work = baseline.agent_home(os.path.join(root, "pi-first"), "tool-bash")
    lines = queue.Queue()
    started = time.perf_counter()
    proc = subprocess.Popen(
        cmd + ["--model", "mock/mock-1", "--no-session", "--mode", "rpc"], cwd=work, env=baseline.env_for(home),
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True,
    )

    def reader():
        for line in proc.stdout:
            lines.put(line)
        lines.put(None)

    threading.Thread(target=reader, daemon=True).start()
    try:
        proc.stdin.write(json.dumps({"id": "p", "type": "prompt", "message": "run the check"}) + "\n")
        proc.stdin.flush()
        sent = time.perf_counter()
        first = None
        deadline = time.monotonic() + 120
        while True:
            line = lines.get(timeout=max(0.1, deadline - time.monotonic()))
            if line is None:
                raise SystemExit("pi rpc exited early")
            try:
                record = json.loads(line)
            except json.JSONDecodeError:
                continue
            if record.get("type") == "message_start" and record["message"]["role"] == "assistant" and first is None:
                first = (time.perf_counter() - sent) * 1000
            if record.get("type") == "agent_settled":
                return (time.perf_counter() - started) * 1000, first, (time.perf_counter() - sent) * 1000
    finally:
        proc.kill()
        proc.wait()


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--bin", required=True)
    parser.add_argument("--runs", type=int, default=3)
    parser.add_argument("--settle", type=float, default=2.0)
    parser.add_argument("--pi", nargs="*", default=None)
    args = parser.parse_args()
    if platform.system() not in ("Darwin", "Linux"):
        raise SystemExit("RSS measurements are supported on macOS and Linux only")
    root = tempfile.mkdtemp(prefix="psb-", dir="/tmp")
    out = {"os": f"{platform.system()} {platform.machine()}", "load": os.getloadavg()[0], "serve": {}, "pi": {}}
    try:
        for count in (0, 1, 5, 10):
            runs = [measure(args.bin, os.path.join(root, f"run{r}"), count, args.settle) for r in range(args.runs)]
            out["serve"][str(count)] = {
                key: (statistics.median([r[key] for r in runs]) if runs[0][key] is not None else None)
                for key in runs[0]
            }
            if args.pi is not None:
                pi = [pi_first_response(args.pi, os.path.join(root, f"pi{count}-{r}")) for r in range(args.runs)] if count == 1 else None
                if pi:
                    out["pi"]["first"] = {
                        "spawn_to_settled_ms": statistics.median(p[0] for p in pi),
                        "first_event_ms": statistics.median(p[1] for p in pi),
                        "settled_ms": statistics.median(p[2] for p in pi),
                    }
        if args.pi is not None:
            out["pi"]["rss_mb"] = {
                str(n): statistics.median(
                    baseline.sessions(args.pi, os.path.join(root, f"pi-rss-{n}-{r}"), n, args.settle)
                    for r in range(args.runs)
                )
                for n in (1, 5, 10)
            }
            pi_rss = out["pi"]["rss_mb"]
            out["pi_per_additional_session_mb"] = (pi_rss["10"] - pi_rss["1"]) / 9
    finally:
        shutil.rmtree(root, ignore_errors=True)
    one = out["serve"]["1"]["rss_mb"]
    ten = out["serve"]["10"]["rss_mb"]
    out["serve_per_additional_session_mb"] = (ten - one) / 9
    print(json.dumps(out, indent=2))


if __name__ == "__main__":
    main()
