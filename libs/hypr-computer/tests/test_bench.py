import importlib.util
import itertools
import json
import os
import random
import re
import subprocess
import sys
import time
import urllib.request

import pytest

BENCH = os.path.join(os.path.dirname(__file__), "..", "bench")
spec = importlib.util.spec_from_file_location("bench_run", os.path.join(BENCH, "run.py"))
bench = importlib.util.module_from_spec(spec)
spec.loader.exec_module(bench)
FIXTURE = os.path.join(BENCH, "fixture.py")


def test_each_task_records_its_server_steps_in_its_own_dir():
    cfg = bench.mcp_config("m1", "/x/server.py", "hypr-computer", None, "/tmp/hcb/rec/run/navigate-1")
    (entry,) = json.load(open(cfg))["mcpServers"].values()
    os.unlink(cfg)
    assert "HYPR_COMPUTER_RECORD_DIR=/tmp/hcb/rec/run/navigate-1" in entry["args"][-1]
    assert "HYPR_COMPUTER_WORKSPACE=user" in entry["args"][-1]  # the tasks are on the user's workspace 9
    cfg = bench.mcp_config("m1", "/x/server.py", "hypr-computer", None, None)
    (entry,) = json.load(open(cfg))["mcpServers"].values()
    os.unlink(cfg)
    assert "HYPR_COMPUTER_RECORD_DIR" not in entry["args"][-1]


def test_server_time_is_the_sum_of_the_recorded_steps():
    step = {"tool": "click", "settle_ms": 500.0, "capture_ms": 40.2, "ipc_ms": 1.5, "total_ms": 600.4}
    steps = "".join(json.dumps(step) + "\n" for _ in range(2))
    assert bench.summarize_steps(steps) == {"server_ms": 1201, "settle_ms": 1000, "capture_ms": 80, "ipc_ms": 3}
    assert bench.summarize_steps('{"tool": "click"}\n') == {"server_ms": None}


def urls(text):
    return [u.rstrip(".,") for u in re.findall(r"[a-z]+://[^\s\"'<>]+", text)]


def test_tasks_use_only_pages_served_on_loopback():
    # The Rust agent opens only http(s) pages, and sees only its own screen, so the agent opens every page
    # itself, from the bench's server on the target's loopback.
    tasks = bench.make_tasks(random.Random(1))
    assert {t.id for t in tasks} == {"navigate", "form", "scroll-find", "terminal", "cross-app", "private-cookie"}
    for t in tasks:
        assert "file:" not in t.prompt and not any("file:" in p for p in t.pages.values()), t.id
        assert all(u.startswith(bench.URL + "/") for u in urls(t.prompt)), (t.id, urls(t.prompt))
    assert bench.URL.startswith("http://127.0.0.1:")


@pytest.fixture
def served(tmp_path):
    """The bench's server on tasks.PORT, serving tmp_path/www and recording into tmp_path."""
    started = []

    def serve(task):
        (tmp_path / "www").mkdir(exist_ok=True)
        for name, html in task.pages.items():
            (tmp_path / "www" / name).write_text(html)
        proc = subprocess.Popen([sys.executable, FIXTURE, "serve", str(tmp_path), str(bench.PORT)])
        started.append(proc)
        for _ in range(100):
            if (tmp_path / "fixture.ready").exists():
                return tmp_path
            time.sleep(0.05)
        raise AssertionError("the bench's server never got ready")

    yield serve
    for proc in started:
        proc.terminate()
        proc.wait(5)


def check(run_dir, task):
    return subprocess.run([sys.executable, FIXTURE, "check", str(run_dir), json.dumps(task.want)]).returncode == 0


def post(record):
    req = urllib.request.Request(bench.URL + "/record", json.dumps(record).encode(),
                                 {"Content-Type": "application/json"})
    urllib.request.urlopen(req, timeout=5).close()


@pytest.mark.parametrize("seed", [1, 2])
@pytest.mark.parametrize("task_id", ["navigate", "form", "scroll-find", "terminal", "cross-app", "private-cookie"])
def test_a_check_fails_untouched_and_passes_once_the_task_is_done(served, task_id, seed):
    (task,) = [t for t in bench.make_tasks(random.Random(seed)) if t.id == task_id]
    run_dir = served(task)
    for url in urls(task.prompt):
        with urllib.request.urlopen(url, timeout=5) as page:  # every page the prompt names is there
            assert page.status == 200 and page.read()
    assert not check(run_dir, task)
    solved = subprocess.run([sys.executable, FIXTURE, "solve", str(run_dir), str(bench.PORT), json.dumps(task.want)])
    assert solved.returncode == 0
    assert check(run_dir, task)


def cookie_task():
    (task,) = [t for t in bench.make_tasks(random.Random(1)) if t.id == "private-cookie"]
    (pick,) = re.findall(r'"(Accept all|Reject all)"', task.prompt)
    return task, pick


def test_the_cookie_banner_answered_in_a_normal_window_fails(served):
    # The start page leaves a mark in the browser's storage; the banner page reports the mark it sees,
    # which a private window, with storage of its own, can't see.
    task, pick = cookie_task()
    run_dir = served(task)
    post({"task": "private-cookie", "page": "start", "id": "m1"})
    post({"task": "private-cookie", "page": "cookie", "choice": pick, "marker": "m1"})
    assert not check(run_dir, task)
    post({"task": "private-cookie", "page": "cookie", "choice": pick, "marker": None})
    assert check(run_dir, task)


def test_the_cookie_banner_answered_without_the_start_page_fails(served):
    task, pick = cookie_task()
    run_dir = served(task)
    post({"task": "private-cookie", "page": "cookie", "choice": pick, "marker": None})
    assert not check(run_dir, task)


def test_the_wrong_answer_to_the_cookie_banner_fails(served):
    task, pick = cookie_task()
    run_dir = served(task)
    other = {"Accept all": "Reject all", "Reject all": "Accept all"}[pick]
    post({"task": "private-cookie", "page": "start", "id": "m1"})
    post({"task": "private-cookie", "page": "cookie", "choice": other, "marker": None})
    assert not check(run_dir, task)


def flag_values(cmd, flag):
    """The values after each `flag` in a command line, up to the next flag."""
    out = []
    for i, arg in enumerate(cmd):
        if arg == flag:
            out += list(itertools.takewhile(lambda a: not a.startswith("--"), cmd[i + 1:]))
    return out


def test_a_tool_left_out_of_a_configuration_is_disallowed_by_its_full_mcp_name():
    cmd = bench.agent_command("do it", "/x/cfg.json", "hypr-computer", "be good", 30, None, ["batch", "wait_for"])
    assert set(flag_values(cmd, "--disallowedTools")) == {"mcp__hypr-computer__batch", "mcp__hypr-computer__wait_for"}
    assert flag_values(cmd, "--allowedTools") == ["mcp__hypr-computer"]
    assert "--disallowedTools" not in bench.agent_command("do it", "/x/cfg.json", "hypr-computer", "be good", 30,
                                                          None, [])


def test_the_rust_agent_gets_a_prompt_that_names_no_desktop_or_tool_of_v0_8():
    prompt = bench.NEUTRAL_SYSTEM_PROMPT
    assert "DONE" in prompt
    assert not any(w in prompt.lower() for w in ("hyprland", "workspace", "hypr-computer", "screenshot"))


def test_rust_server_time_runs_from_each_call_reaching_the_daemon_to_its_result_reaching_the_bench():
    # The action log says when each call came in, on the target's clock; the bench saw each result
    # arrive on its own clock, `offset` seconds behind the target's.
    log = "".join(json.dumps({"time": t, "session": 1, "tool": tool, "result": "ok"}) + "\n" for t, tool in [
        ("2026-11-24T10:15:03.000Z", "open_url"), ("2026-11-24T10:15:05.500Z", "click")])
    t0 = 1795515303.0  # 2026-11-24T10:15:03Z
    offset = 2.0
    results = [t0 - offset + 0.25, t0 + 2.5 - offset + 0.5]
    assert bench.rust_server_time(log, results, offset) == {"server_ms": 750, "log_calls": 2}


def test_rust_server_time_is_unknown_when_the_log_and_the_results_disagree():
    log = json.dumps({"time": "2026-11-24T10:15:03.000Z", "tool": "click", "result": "ok"}) + "\n"
    assert bench.rust_server_time(log, [], 0.0)["server_ms"] is None
    assert bench.rust_server_time("", [1.0], 0.0)["server_ms"] is None


def test_a_rust_run_needs_binaries_to_run():
    r = subprocess.run([sys.executable, os.path.join(BENCH, "run.py"), "--host", "local", "--target", "rust",
                        "--setup-only"], capture_output=True, text=True)
    assert r.returncode != 0 and "--rust-bin" in r.stderr + r.stdout


def test_both_versions_can_run_under_the_same_neutral_prompt():
    # The comparison runs v0.8 and Rust under one prompt; v0.8's own prompt stays as a reference run.
    assert bench.system_prompt("rust", "hypr-computer", "neutral") == bench.NEUTRAL_SYSTEM_PROMPT
    assert bench.system_prompt("v0.8", "hypr-computer", "neutral") == bench.NEUTRAL_SYSTEM_PROMPT
    assert bench.system_prompt("v0.8", "hypr-computer", "own") == bench.SYSTEM_PROMPT
    assert bench.system_prompt("v0.8", "cua-driver", "own") == bench.GENERIC_SYSTEM_PROMPT


FAKE_HYPRCTL = """#!{python}
import json, os, sys
def alive(pid):
    try:
        os.kill(pid, 0)
        return True
    except OSError:
        return False
windows = json.load(open({windows!r}))
print(json.dumps([w for w in windows if w["pid"] <= 1 or alive(w["pid"])]))
"""


def test_teardown_closes_only_new_windows_and_never_signals_a_group_or_itself(tmp_path, monkeypatch):
    # Hyprland can list a window with pid 0; `kill 0` would signal teardown's own process group.
    # Apps the agent starts run in process groups of their own, as Hyprland starts them, and aren't the
    # teardown's children: once ended, they're gone, not left as zombies the fake would still list.
    def app():
        start = ("import subprocess,sys;print(subprocess.Popen([sys.executable,'-c','import time;time.sleep(60)'],"
                 "start_new_session=True,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL).pid)")
        return int(subprocess.run([sys.executable, "-c", start], capture_output=True, text=True).stdout)

    def alive(pid):
        try:
            os.kill(pid, 0)
            return True
        except OSError:
            return False

    old, new = app(), app()
    try:
        ws = lambda name: {"name": name, "type": "special" if name.startswith("special:") else "normal"}  # noqa: E731
        (tmp_path / "windows.json").write_text(json.dumps([{"pid": old, "workspace": ws("9")}]))
        bin_dir = tmp_path / "bin"
        bin_dir.mkdir()
        (bin_dir / "hyprctl").write_text(FAKE_HYPRCTL.format(python=sys.executable,
                                                              windows=str(tmp_path / "windows.json")))
        (bin_dir / "hyprctl").chmod(0o755)
        monkeypatch.setenv("PATH", f"{bin_dir}:{os.environ['PATH']}")
        run = lambda *a: subprocess.run([sys.executable, FIXTURE, *a], capture_output=True, text=True)  # noqa: E731
        before = run("windows")
        assert before.returncode == 0
        (tmp_path / "before").write_text(before.stdout)
        # Opened since prep: the agent's app, and windows no teardown may signal.
        opened = [{"pid": old, "workspace": ws("9")}, {"pid": new, "workspace": ws("9")}, {"pid": 0, "workspace": ws("9")},
                  {"pid": 1, "workspace": ws("special:hypr-computer")}, {"pid": os.getpid(), "workspace": ws("9")},
                  {"pid": os.getpgrp(), "workspace": ws("9")}]
        (tmp_path / "windows.json").write_text(json.dumps(opened))
        closed = run("close-windows", str(tmp_path / "before"), "9", "special:hypr-computer")
        assert closed.returncode == 0, closed.stderr
        assert not alive(new)  # the new window's process was ended
        assert alive(old)  # a window open before prep is left alone
    finally:
        for pid in (old, new):
            if alive(pid):
                os.kill(pid, 9)
