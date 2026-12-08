import argparse
from collections import defaultdict
import json
import os
from pathlib import Path
import platform
import re
import select
import shutil
import signal
import subprocess
import sys
import tempfile
import time

sys.dont_write_bytecode = True
import serve

RING_SIZE = 4096
LONG_TURNS = 50
PAYLOAD_LINE = "0123456789abcdef" * 4 + "\n"
PAYLOAD = PAYLOAD_LINE * 64
DONE = "E17 turn complete."
FOOTPRINT = re.compile(r"\b(?:Physical footprint|Footprint):\s*([\d.]+)\s*(B|KB|MB|GB|TB)\b")
MB = 1024**2
PS_ENV = dict(os.environ, LC_ALL="C")


def read_json(path):
    return json.loads(path.read_text())


def write_json(path, value):
    path.write_text(json.dumps(value, indent=2) + "\n")


def start_mock(root, conversation, processes):
    turns = []
    if conversation == "long":
        for i in range(LONG_TURNS):
            prompt = {"lastUserIncludes": prompt_text(i + 1)}
            turns.extend([
                {"when": dict(prompt, assistantCount=2 * i),
                 "toolCalls": [{"name": "bash", "arguments": {"command": "cat payload.txt"}}]},
                {"when": dict(prompt, assistantCount=2 * i + 1), "text": DONE},
            ])
    turns.append({"when": {}, "text": DONE})
    write_json(root / "e17.json", {"turns": turns})
    script = """
import { createMockServer } from "./tools/mock-llm/server.mjs";
const server = createMockServer("pixy", process.argv[1]);
server.listen(0, "127.0.0.1", () => console.log(server.address().port));
"""
    env = dict(os.environ)
    env.pop("MOCK_LLM_LOG_DIR", None)
    log = root / "mock.log"
    with log.open("wb") as stderr:
        proc = subprocess.Popen(
            ["node", "--input-type=module", "--eval", script, str(root)],
            cwd=serve.REPO, env=env, stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE, stderr=stderr, start_new_session=True,
        )
    processes.append(proc)
    with proc.stdout as stdout:
        if select.select([stdout], [], [], 15)[0]:
            port = stdout.readline().strip()
            if port.isdigit():
                return int(port)
    raise SystemExit(f"mock-llm did not report a listening port. See {log}")


def start_serve(binary, root, port, processes):
    (root / "home").mkdir()
    home, work = serve.baseline.agent_home(str(root), "e17")
    agent = Path(home) / ".pixy" / "agent"
    models = read_json(agent / "models.json")
    models["providers"]["mock"]["baseUrl"] = f"http://127.0.0.1:{port}/s/e17"
    write_json(agent / "models.json", models)
    settings = read_json(agent / "settings.json")
    settings.update(toolMode="shell", compaction={"enabled": False})
    write_json(agent / "settings.json", settings)
    env = serve.serve_env(home)
    env.pop("PIXY_CODING_AGENT_SESSION_DIR", None)
    if "PIXY_PACKAGE_DIR" in os.environ:
        env["PIXY_PACKAGE_DIR"] = os.environ["PIXY_PACKAGE_DIR"]
    env["no_proxy"] = ",".join(filter(None, [env.get("no_proxy", env.get("NO_PROXY")), "127.0.0.1"]))
    log = root / "serve.log"
    with log.open("wb") as stderr:
        proc = subprocess.Popen(
            [binary, "serve"], cwd=work, env=env, stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL, stderr=stderr, start_new_session=True,
        )
    processes.append(proc)
    return home, str(agent / "serve.sock"), proc


def connect(endpoint, proc):
    deadline = time.monotonic() + 60
    while proc.poll() is None and time.monotonic() < deadline:
        try:
            return serve.Link(endpoint)
        except (FileNotFoundError, ConnectionRefusedError):
            time.sleep(0.02)
    raise SystemExit(f"pixy serve did not become ready at {endpoint}. See serve.log under the run root")


def prompt_text(turn):
    return f"E17 turn {turn:04d}. Run the check."


def run_turn(link, session, turn, conversation, key):
    request = f"p-{session}-{turn}"
    command = {"id": request, "type": "prompt", "session": session, "message": prompt_text(turn)}
    if key is not None:
        command["expected"] = key
    link.send(command)
    seq = tools = 0
    accepted = settled = finished = False
    deadline = time.monotonic() + 120
    while not (accepted and settled):
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise SystemExit(f"session {session} turn {turn} did not settle")
        link.sock.settimeout(remaining)
        event = link.recv()
        kind = event["type"]
        if kind == "response" and event.get("id") == request:
            if not event["success"]:
                raise SystemExit(f"session {session} turn {turn} failed: {event}")
            accepted = True
            continue
        if event.get("session") != session:
            continue
        seq = max(seq, event.get("seq", 0))
        if kind == "message_end":
            message = event["message"]
            if message["role"] == "assistant":
                finished |= any(
                    block["type"] == "text" and block["text"] == DONE for block in message["content"]
                )
        elif kind == "tool_execution_end":
            content = event["result"]["content"]
            if event["isError"] or event["toolName"] != "bash" or not any(
                PAYLOAD.rstrip() in block.get("text", "") for block in content
            ):
                raise SystemExit(f"session {session} turn {turn} did not produce the expected bash output")
            tools += 1
        elif kind == "agent_settled":
            if event.get("aborted") or not finished or tools != (conversation == "long"):
                raise SystemExit(f"session {session} turn {turn} settled without completing the workload")
            settled = True
        elif kind == "host.session_closed":
            raise SystemExit(f"session {session} closed on turn {turn}: {event}")
    return seq


def prepare_session(link, work, conversation):
    work.mkdir()
    if conversation == "long":
        (work / "payload.txt").write_text(PAYLOAD)
    data = link.request({"type": "host.create", "cwd": str(work), "args": ["--model", "mock/mock-1"]})["data"]
    session = data["session"]
    key = data.get("key")
    turns = events = 0
    if conversation == "ring":
        while events <= RING_SIZE:
            turns += 1
            seq = run_turn(link, session, turns, conversation, key)
            if seq <= events:
                raise SystemExit(f"session {session} stopped reporting new event sequence numbers")
            events = seq
    else:
        turns = LONG_TURNS if conversation == "long" else 5
        for turn in range(1, turns + 1):
            events = run_turn(link, session, turn, conversation, key)
    stats = link.request({"type": "get_session_stats", "session": session})["data"]
    if stats["userMessages"] != turns or not stats.get("sessionFile"):
        raise SystemExit(f"session {session} did not persist {turns} user turns")
    return {
        "session": session, "sessionFile": stats["sessionFile"],
        "turns": turns, "events": events, "messages": stats["totalMessages"],
    }


def process_tree(pid):
    out = subprocess.check_output(["ps", "-axo", "pid=,ppid=,rss=,stat="], text=True, env=PS_ENV)
    children = defaultdict(list)
    rss = {}
    for line in out.splitlines():
        process, parent, size, status = line.split()
        if "Z" not in status:
            children[int(parent)].append(int(process))
            rss[int(process)] = int(size)
    tree = {}
    stack = [pid] if pid in rss else []
    while stack:
        process = stack.pop()
        tree[process] = rss[process]
        stack.extend(children[process])
    return tree


def mac_footprint(pids):
    command = shutil.which("footprint")
    if not command:
        return None
    total = 0
    for pid in pids:
        out = subprocess.run([command, "-p", str(pid)], capture_output=True, text=True, env=PS_ENV)
        match = FOOTPRINT.search(out.stdout) if out.returncode == 0 else None
        if match is None:
            return None
        value, unit = match.groups()
        total += float(value) * 1024 ** ("B", "KB", "MB", "GB", "TB").index(unit)
    return total / MB


def linux_pss(root, pids):
    total = 0
    for pid in pids:
        path = Path(f"/proc/{pid}/smaps_rollup")
        try:
            with path.open() as smaps:
                pss = next((line for line in smaps if line.startswith("Pss:")), None)
        except (FileNotFoundError, ProcessLookupError):
            if pid != root and not path.parent.exists():
                continue
            raise
        if pss is None:
            raise SystemExit(f"no Pss value in {path}")
        total += int(pss.split()[1])
    return total / 1024


def memory(pid):
    tree = process_tree(pid)
    if not tree:
        raise SystemExit(f"pixy serve pid {pid} is no longer running")
    rss = sum(tree.values()) / 1024
    if platform.system() == "Linux":
        footprint, source = linux_pss(pid, tree), "pss"
    else:
        footprint, source = mac_footprint(tree), "physical_footprint"
        if footprint is None:
            footprint, source = rss, "rss"
    return {"footprint_mb": footprint, "footprint_source": source, "rss_mb": rss}


def process_start(pid):
    out = subprocess.run(
        ["ps", "-p", str(pid), "-o", "pgid=,stat=,lstart="], capture_output=True, text=True, env=PS_ENV,
    )
    if out.returncode != 0 and out.stderr:
        raise SystemExit(out.stderr.strip())
    parts = out.stdout.split(maxsplit=2)
    if len(parts) == 3 and parts[0] == str(pid) and "Z" not in parts[1]:
        return parts[2].strip()
    return None


def stop_tree(pid):
    descendants = list(process_tree(pid))[1:]
    try:
        os.killpg(pid, signal.SIGKILL)
    except ProcessLookupError:
        pass
    for child in reversed(descendants):
        try:
            os.kill(child, signal.SIGKILL)
        except ProcessLookupError:
            pass


def prepare(root, binary, count, conversation):
    processes = []
    ready = False
    try:
        port = start_mock(root, conversation, processes)
        home, endpoint, proc = start_serve(binary, root, port, processes)
        link = connect(endpoint, proc)
        with link.sock:
            sessions = [prepare_session(link, root / f"work-{i}", conversation) for i in range(count)]
        report = {
            "root": str(root), "home": home, "socket": endpoint, "pid": proc.pid, "sessions": sessions,
            **memory(proc.pid),
        }
        identities = {str(p.pid): process_start(p.pid) for p in reversed(processes)}
        if None in identities.values():
            raise SystemExit("pixy serve or mock-llm exited before preparation finished")
        write_json(root / "state.json", {"report": report, "processes": identities})
        ready = True
        return report
    finally:
        if not ready:
            for proc in reversed(processes):
                if proc.poll() is None:
                    try:
                        stop_tree(proc.pid)
                    except (OSError, subprocess.SubprocessError):
                        proc.kill()
                proc.wait()


def main():
    parser = argparse.ArgumentParser(description="Prepare or measure a Pixy serve for E17.")
    parser.add_argument("--bin", metavar="PATH", help="Pixy executable for a new run")
    parser.add_argument("--sessions", type=int, default=1, help="number of hosted sessions (default: 1)")
    parser.add_argument("--conversation", choices=("short", "long", "ring"), default="short",
                        help="5 text turns, 50 tool turns, or text turns past the 4096-event ring (default: short)")
    parser.add_argument("--root", type=Path, metavar="DIR", help="empty run directory or a root from an earlier run")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--keep", action="store_true", help="prepare and leave serve running (default)")
    mode.add_argument("--stop", action="store_true", help="stop serve and its mock for --root")
    mode.add_argument("--measure", action="store_true", help="sample the running serve for --root")
    args = parser.parse_args()
    if platform.system() not in ("Darwin", "Linux"):
        parser.error("E17 supports macOS and Linux")
    if args.sessions < 0:
        parser.error("--sessions must be nonnegative")
    root = args.root.expanduser().absolute() if args.root else None
    try:
        if args.stop or args.measure:
            if root is None:
                parser.error("--stop and --measure require --root")
            state = read_json(root / "state.json")
            report = state["report"]
            if args.stop:
                for pid, start in state["processes"].items():
                    if process_start(int(pid)) == start:
                        stop_tree(int(pid))
                report = {"root": str(root), "pid": report["pid"], "stopped": True}
            else:
                pid = report["pid"]
                if process_start(pid) != state["processes"][str(pid)]:
                    raise SystemExit(f"pixy serve for {root} is no longer running")
                report.update(memory(pid))
        else:
            if not args.bin:
                parser.error("--bin is required for a new run")
            binary = os.path.abspath(os.path.expanduser(args.bin))
            if not os.path.isfile(binary) or not os.access(binary, os.X_OK):
                parser.error(f"not an executable file: {binary}")
            os.umask(0o077)
            if root is None:
                root = Path(tempfile.mkdtemp(prefix="pixy-e17-", dir="/tmp"))
            else:
                root.mkdir(mode=0o700, parents=True, exist_ok=True)
                if any(root.iterdir()):
                    parser.error("--root must be empty for a new run")
            report = prepare(root, binary, args.sessions, args.conversation)
    except (OSError, subprocess.SubprocessError) as error:
        raise SystemExit(f"E17: {error}") from None
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
