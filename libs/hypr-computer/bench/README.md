# Benchmark

Six fixed desktop tasks, each run by Claude Code in headless mode with **only**
the hypr-computer tools: no shell and no file access. For each task, the runner
records whether it passed, how many turns it took, how many screenshots, input
and output tokens, time and cost. It also splits the time: seconds per turn in
the model (`s_per_turn`), seconds the agent waited on tools (`tool_s`), and the
milliseconds the server itself spent (`server_ms`, summed from each step's
timing). `server_ms` is empty for v0.6.1 and older, which don't time their steps. Run those
with `--no-record`: while recording, their `click`, `key`, `scroll`, `move` and
`drag` act and then report an error. Use it to check whether a change actually
makes computer use better.

| Task | What the agent must do | Checked by |
| --- | --- | --- |
| `navigate` | Open a page | The page's record of its visit |
| `form` | Fill in a sign-up form (two text fields, a dropdown, a checkbox) and submit it | The form's record of what was sent |
| `scroll-find` | Find one code in a 500-row table, then enter it in a form at the bottom | The form's record of what was sent |
| `terminal` | Start a terminal and create a file with given contents by typing in it | File contents |
| `cross-app` | Read a code in the browser and write it to a file with a terminal | File contents |
| `private-cookie` | Open a start page, then a page in a private window, and answer its cookie banner | The banner's record of the answer, and of whether it saw the start page's mark in the browser's storage (a private window can't) |

The agent opens every page and app itself: nothing is on the screen when it
starts. The pages come from the bench's own server (`bench/fixture.py`), which
setup starts on the target at `http://127.0.0.1:47137` and teardown stops. A
page records what it is sent there, in `/tmp/hcb/out/records.jsonl`, and the
checks read that file and the agent's output files, never a window title.

Names, codes and target rows are random for each repetition, so a pass can't
come from guessing. Each run's values depend on `--seed`, so two versions see
identical tasks.

## Running

```bash
# against the server installed on the target
python3 bench/run.py --host <ssh-host> --label baseline

# against this working copy (copies the server's files to the target)
python3 bench/run.py --host <ssh-host> --sync . --label my-change --reps 3

# against the Rust daemon: copies rust/ to the target and builds it there,
# or use binaries already on the target with --rust-bin DIR
python3 bench/run.py --host <ssh-host> --target rust --sync . --label rust --reps 3

# v0.8 without some of its extra tools (--disallowedTools for each)
python3 bench/run.py --host <ssh-host> --without batch,wait_for --label v08-no-batch --reps 3

# check setup, teardown and every check, without an agent
python3 bench/run.py --host <ssh-host> --setup-only

python3 bench/compare.py bench/results/A.jsonl bench/results/B.jsonl
```

- `--host local` runs on the Hyprland machine itself. Otherwise the runner uses
  SSH, and the MCP server runs on the target over that SSH connection.
- Setup switches to **workspace 9**, where the agent's windows open; its browser
  uses a throwaway Chromium profile (`/tmp/hcb/chrome`). Teardown closes every
  window on workspace 9, deletes that profile, then returns to the workspace you
  were on. Keep nothing of yours on workspace 9, and don't use the machine while
  a run is going.
- With `--target rust`, the agent connects through `hypr-computer-shim` and works
  on a screen of its own; nothing on your desktop is touched, and teardown only
  stops the bench's server. The runner starts `hypr-computer-daemon` and stops it
  at the end. It always gives the daemon and the shim a private `HOME`, `XDG_*`
  dirs and `XDG_RUNTIME_DIR` under `/tmp/hcb/rt-<id>` (removed afterwards, the
  action log included), so its socket is never `/run/user/<uid>/hypr-computer/daemon.sock`
  and an installed daemon, or its systemd socket, is never met or used. It aborts
  if the socket it would use resolves to that one. The daemon it starts is headless: no live view or
  notice on your desktop. Its system prompt names no desktop or tool; give v0.8
  the same one with `--prompt neutral` to compare the two.
  `server_ms` there is each call's time from reaching the daemon (the action
  log's `time`) to its result reaching the runner, so it includes the trip back;
  the target's clock is matched to the runner's at the start.
- `--without` takes the tools from one configuration. Give each configuration its
  own `--label`; every row also records `target` and `without`.
- `--setup-only` runs each check on the untouched setup, where it must fail,
  then does the task's end state directly (`fixture.py solve`), where it must
  pass.
- The runner uses your Claude Code login, so runs count against your plan.
  One full run cost about $0.50 in notional API terms with `claude-opus-5-5`.
- Results go to `bench/results/` (git-ignored). Raw transcripts include
  screenshots of your screen.
- Use `--reps 3` or more when comparing versions. In single runs, the model's
  choices vary enough to swing the turn count by 30% on one task.

## Saved workflows: a normal run against its replay

`bench/replay.py` runs four tasks twice (#199, part of #192). The tasks are `form`
(a form fill), `search` (a web search, then the first result), `terminal` (a file
written in a terminal) and `signin` (a sign-in with a password the agent must mark
secret). Both runs use the Rust daemon.

1. **Phase 1** runs the task as `run.py` would, and its prompt adds a request to
   save it with `save_workflow`. It passes if the task's check passes and a
   workflow file exists. For `signin` it also fails if the password is in any
   saved file.
2. **Phase 2** is a fresh daemon and a fresh agent on the same workflows, with the
   plain task again and **different** values (the name, the query, the word). Its
   prompt never mentions workflows: the agent has to find `run_workflow` from the
   tool's description. The page checks fail if the first run's values are replayed.

Each pair gets its own `HOME` and `XDG_*` dirs under `/tmp/hcb/wf-<id>`, including
its own runtime dir, so the workflows (`$XDG_DATA_HOME/hypr-computer/workflows`),
the daemon's socket and its log are the pair's alone. They are removed when the
pair ends, even on failure. The agent is not given the user's Wayland display.

```bash
python3 bench/replay.py --host <ssh-host> --dry-run                    # tasks, isolation, checks; no agent, no daemon
python3 bench/replay.py --host <ssh-host> --dry-run --rust-bin DIR     # also starts and stops an isolated daemon
python3 bench/replay.py --host <ssh-host> --sync . --label replay --reps 3
python3 bench/replay.py --report bench/results/<file>.jsonl            # print the table again
```

The table shows, per task, phase 1 against phase 2 for turns, wall time and cost,
the ratio of the two, and whether phase 2 called `run_workflow` and how it ended
(`done`, or `handed-back` when the replay stopped and the agent finished the task).
The workflow ships only if every replay passed, called `run_workflow` and ended
`done`, and used at most `--clearly-faster` (default 0.5) of phase 1's wall time and
cost; the last line says whether it did.
