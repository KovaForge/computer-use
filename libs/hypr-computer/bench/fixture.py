#!/usr/bin/env python3
"""The bench's web server and checks, run on the target. Standard library only.

    fixture.py serve DIR PORT        serve DIR/www on 127.0.0.1:PORT; a page's POST /record (a JSON object)
                                     is added to DIR/out/records.jsonl. Writes DIR/fixture.ready once listening.
    fixture.py check DIR WANT        exit 0 iff WANT is met (see met)
    fixture.py solve DIR PORT WANT   do what a correct agent leaves behind: post WANT's records, write its file
    fixture.py windows               print the pid of every open window (hyprctl), one a line
    fixture.py close-windows BEFORE WORKSPACE...
                                     end the windows on those workspaces whose pid isn't in the file BEFORE
                                     (from `windows`); exit 1 if any is still open after 5 s

WANT is JSON: {"records": [...]}, each one a record some page must have posted (every key and value in it),
and/or {"file": [path under DIR, text]}, a file whose text, stripped, must be exactly that.
"""
from __future__ import annotations

import json
import os
import signal
import subprocess
import sys
import threading
import time
import urllib.request
from functools import partial
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path


def records(run_dir: Path) -> list[dict]:
    path = run_dir / "out" / "records.jsonl"
    lines = path.read_text().splitlines() if path.exists() else []
    return [json.loads(line) for line in lines if line.strip()]


def met(run_dir: Path, want: dict) -> bool:
    seen = records(run_dir)
    for wanted in want.get("records", []):
        if not any(all(k in r and r[k] == v for k, v in wanted.items()) for r in seen):
            return False
    if "file" in want:
        path, text = want["file"]
        f = run_dir / path
        if not f.is_file() or f.read_text().strip() != text:
            return False
    return True


def serve(run_dir: Path, port: int) -> None:
    out = run_dir / "out"
    out.mkdir(parents=True, exist_ok=True)
    lock = threading.Lock()

    class Handler(SimpleHTTPRequestHandler):
        def end_headers(self):
            self.send_header("Cache-Control", "no-store")
            super().end_headers()

        def do_POST(self):
            try:
                record = json.loads(self.rfile.read(int(self.headers.get("Content-Length", 0))))
            except ValueError:
                record = None
            if self.path != "/record" or not isinstance(record, dict):
                self.send_error(400)
                return
            with lock, (out / "records.jsonl").open("a") as f:
                f.write(json.dumps(record) + "\n")
            self.send_response(204)
            self.end_headers()

        def log_message(self, *_):
            pass

    ThreadingHTTPServer.allow_reuse_address = True
    server = ThreadingHTTPServer(("127.0.0.1", port), partial(Handler, directory=str(run_dir / "www")))
    (run_dir / "fixture.ready").write_text(str(port))
    server.serve_forever()


def solve(run_dir: Path, port: int, want: dict) -> None:
    for record in want.get("records", []):
        req = urllib.request.Request(f"http://127.0.0.1:{port}/record", json.dumps(record).encode(),
                                     {"Content-Type": "application/json"})
        urllib.request.urlopen(req, timeout=5).close()
    if "file" in want:
        path, text = want["file"]
        (run_dir / path).parent.mkdir(parents=True, exist_ok=True)
        (run_dir / path).write_text(text + "\n")


def windows() -> list[dict]:
    return json.loads(subprocess.run(["hyprctl", "-j", "clients"], capture_output=True, text=True, check=True).stdout)


def ours(pid: int) -> bool:
    """Whether `pid` is this process's group (teardown's), or can't be told apart from it."""
    try:
        return os.getpgid(pid) == os.getpgrp()
    except OSError:
        return False


def close_windows(before: set[str], workspaces: set[str]) -> bool:
    """Ends the windows opened since `before` on `workspaces`. A pid of 0 or 1, or one in teardown's own
    process group, is never signalled: kill(0) would signal that group, and kill(1) init."""
    def opened() -> set[int]:
        return {w["pid"] for w in windows() if w["workspace"].get("name") in workspaces
                and str(w["pid"]) not in before and w["pid"] > 1 and not ours(w["pid"])}
    for pid in opened():
        try:
            os.kill(pid, signal.SIGTERM)
        except OSError:
            pass
    for _ in range(50):
        if not opened():
            return True
        time.sleep(0.1)
    left = opened()
    print(f"windows the agent opened are still open: pids {sorted(left)}", file=sys.stderr)
    return not left


def main(argv: list[str]) -> int:
    command, args = (argv[0], argv[1:]) if argv else ("", [])
    if command == "serve" and len(args) == 2:
        serve(Path(args[0]), int(args[1]))
    elif command == "check" and len(args) == 2:
        return 0 if met(Path(args[0]), json.loads(args[1])) else 1
    elif command == "solve" and len(args) == 3:
        solve(Path(args[0]), int(args[1]), json.loads(args[2]))
    elif command == "windows" and not args:
        print("\n".join(str(w["pid"]) for w in windows()))
    elif command == "close-windows" and len(args) >= 2:
        return 0 if close_windows(set(Path(args[0]).read_text().split()), set(args[1:])) else 1
    else:
        print(__doc__, file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
