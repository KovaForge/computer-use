from __future__ import annotations

import json
import random
import shlex
import string
from dataclasses import dataclass
from pathlib import Path

BENCH = "/tmp/hcb"
WORKSPACE = 9
PORT = 47137
URL = f"http://127.0.0.1:{PORT}"
FIXTURE = Path(__file__).with_name("fixture.py").read_text()

SESSION = f"""
set -e
export XDG_RUNTIME_DIR=/run/user/$(id -u)
export WAYLAND_DISPLAY=${{WAYLAND_DISPLAY:-$(ls $XDG_RUNTIME_DIR | grep -m1 '^wayland-[0-9]*$')}}
export HYPRLAND_INSTANCE_SIGNATURE=$(ls -t $XDG_RUNTIME_DIR/hypr | head -1)
B={BENCH}
"""


def heredoc(path: str, content: str) -> str:
    return f"cat > {path} <<'HCB_EOF'\n{content}\nHCB_EOF\n"


# The bench's server (fixture.py), fresh for each task: the agent opens its pages, which record what they're
# sent. Nothing is put on a screen before the agent starts, since the Rust agent's screen exists only once
# it connects.
FIXTURES = f"""
pkill -f "$B/fixture.py serve" 2>/dev/null || true
rm -rf $B/out $B/www $B/fixture.ready $B/pids
mkdir -p $B/out $B/www
{heredoc("$B/fixture.py", FIXTURE)}
nohup python3 $B/fixture.py serve $B {PORT} </dev/null >$B/fixture.log 2>&1 & echo $! >> $B/pids
for i in $(seq 1 50); do [ -f $B/fixture.ready ] && break; sleep 0.1; done
[ -f $B/fixture.ready ] || {{ cat $B/fixture.log; exit 1; }}
"""

# v0.8 works on the user's screen: its tasks run on workspace 9, with a throwaway browser profile. The agent
# may also open windows on v0.8's agent display. Prep notes the windows already open, which are never closed.
DESKTOP_PREP = f"""
python3 $B/fixture.py windows > $B/windows_before
hyprctl -j activeworkspace | python3 -c 'import json,sys;print(json.load(sys.stdin)["id"])' > $B/prev_ws
hyprctl dispatch 'hl.dsp.focus({{workspace = {WORKSPACE}}})' >/dev/null
"""

STOP_FIXTURES = """
for p in $(cat $B/pids 2>/dev/null); do kill $p 2>/dev/null || true; done
"""

# Closes the windows the agent opened on workspace 9 or the agent display, and removes the browser profile.
# A failure here stops the run (set -e), since the next task would start among this one's windows. It matches
# windows by pid, so a new window of a process that was running at prep (a second window of an app the user
# had open) stays open.
DESKTOP_TEARDOWN = f"""
pkill -f -- "--user-data-dir=$B/chrome" 2>/dev/null || true
python3 $B/fixture.py close-windows $B/windows_before {WORKSPACE} hypr-computer special:hypr-computer
rm -rf $B/chrome
prev=$(cat $B/prev_ws 2>/dev/null || echo 1)
hyprctl dispatch "hl.dsp.focus({{workspace = $prev}})" >/dev/null
"""


def page(body: str, script: str = "") -> str:
    record = ("function record(o){return fetch('/record',{method:'POST',"
              "headers:{'Content-Type':'application/json'},body:JSON.stringify(o)})}")
    return f"""<!doctype html><html><head><meta charset=utf-8><title>Bench</title>
<style>body{{font:18px system-ui;margin:40px;max-width:800px}}input,select,button{{font:18px system-ui;margin:6px 0;padding:6px}}
label{{display:block;margin-top:12px}}</style></head><body>{body}<script>{record};{script}</script></body></html>"""


SENT = "document.body.insertAdjacentHTML('beforeend','<p><b>Sent.</b></p>')"


@dataclass
class Task:
    id: str
    prompt: str
    pages: dict[str, str]  # served at URL/<name>
    want: dict  # what a pass leaves behind, as fixture.py checks it
    max_turns: int = 30

    @property
    def setup(self) -> str:
        return "".join(heredoc(f"$B/www/{name}", html) for name, html in self.pages.items())

    @property
    def check(self) -> str:
        return f"python3 $B/fixture.py check $B {shlex.quote(json.dumps(self.want))}\n"

    @property
    def solve(self) -> str:
        return f"python3 $B/fixture.py solve $B {PORT} {shlex.quote(json.dumps(self.want))}\n"


def form_values(rng: random.Random) -> tuple[str, str, str]:
    name = "Ada " + rng.choice(["Lovelace", "Byron", "King", "Hopper"])
    email = "".join(rng.choices(string.ascii_lowercase, k=6)) + "@example.org"
    return name, email, rng.choice(["Basic", "Pro", "Team"])


def form_task(name: str, email: str, plan: str) -> Task:
    form = page(
        """<h1>Sign up</h1><form id=f>
<label>Full name <input id=name></label><label>Email <input id=email></label>
<label>Plan <select id=plan><option>Choose…</option><option>Basic</option><option>Pro</option><option>Team</option></select></label>
<label><input type=checkbox id=terms> I accept the terms</label><button type=submit>Submit</button></form>""",
        f"""document.getElementById('f').onsubmit=e=>{{e.preventDefault();
const v=id=>document.getElementById(id);
record({{task:'form',name:v('name').value,email:v('email').value,plan:v('plan').value,terms:v('terms').checked}}).then(()=>{SENT})}};""")
    return Task(
        id="form",
        prompt=(f"Open the sign-up form at {URL}/form.html in a web browser. Fill it in with full name "
                f"\"{name}\", email \"{email}\", plan \"{plan}\", tick the terms checkbox, and submit it."),
        pages={"form.html": form},
        want={"records": [{"task": "form", "name": name, "email": email, "plan": plan, "terms": True}]},
    )


def terminal_word(rng: random.Random) -> str:
    return rng.choice(["amber", "cobalt", "saffron", "teal"]) + str(rng.randint(10, 99))


def terminal_task(word: str) -> Task:
    return Task(
        id="terminal",
        prompt=(f"Start a terminal (foot), and use it to create the file {BENCH}/out/hello.txt containing "
                f"exactly the text: hello {word}"),
        pages={},
        want={"file": ["out/hello.txt", f"hello {word}"]},
    )


def make_tasks(rng: random.Random) -> list[Task]:
    tasks: list[Task] = []

    token = "".join(rng.choices(string.ascii_lowercase, k=8))
    tasks.append(Task(
        id="navigate",
        prompt=f"Open {URL}/welcome.html?{token} in a web browser.",
        pages={"welcome.html": page("<h1>Welcome</h1>",
                                    "record({task:'navigate',token:location.search.slice(1)})")},
        want={"records": [{"task": "navigate", "token": token}]},
    ))

    tasks.append(form_task(*form_values(rng)))

    target = rng.randint(300, 470)
    codes = {i: "".join(rng.choices(string.ascii_uppercase + string.digits, k=6)) for i in range(1, 501)}
    rows = "".join(f"<tr><td>Item {i}</td><td>{codes[i]}</td></tr>" for i in range(1, 501))
    long_page = page(
        f"<h1>Inventory</h1><table>{rows}</table><h2>Check-in</h2><form id=f>"
        "<label>Code <input id=code></label><button type=submit>Check in</button></form>",
        "document.getElementById('f').onsubmit=e=>{e.preventDefault();"
        f"record({{task:'scroll-find',code:document.getElementById('code').value.trim()}}).then(()=>{SENT})}};")
    tasks.append(Task(
        id="scroll-find",
        prompt=(f"Open the inventory table at {URL}/inventory.html in a web browser. Find the code for "
                f"Item {target}, then type that code into the Check-in form at the bottom of the page and "
                "submit it."),
        pages={"inventory.html": long_page},
        want={"records": [{"task": "scroll-find", "code": codes[target]}]},
        max_turns=40,
    ))

    tasks.append(terminal_task(terminal_word(rng)))

    secret = str(rng.randint(100000, 999999))
    card = page(f"<h1>Your verification code</h1><p style='font-size:48px;letter-spacing:6px'>{secret}</p>")
    tasks.append(Task(
        id="cross-app",
        prompt=(f"Open {URL}/code.html in a web browser: it shows a verification code. Then start a terminal "
                f"(foot) and use it to write that code into the file {BENCH}/out/code.txt (just the digits)."),
        pages={"code.html": card},
        want={"file": ["out/code.txt", secret]},
    ))

    # A private window has storage of its own: the banner page reports whether it sees the start page's mark.
    pick = rng.choice(["Accept all", "Reject all"])
    cookie = page(
        "<h1>Daily News</h1>" + "<p>Lorem ipsum dolor sit amet, consectetur adipiscing elit.</p>" * 12 +
        """<div id=banner style="position:fixed;left:0;right:0;bottom:0;background:#222;color:#fff;padding:24px">
We use cookies to improve your experience.
<button onclick="done('Accept all')">Accept all</button> <button onclick="done('Reject all')">Reject all</button>
<button onclick="alert('Settings')">Settings</button></div>""",
        "function done(v){document.getElementById('banner').remove();"
        "record({task:'private-cookie',page:'cookie',choice:v,marker:localStorage.getItem('hcb')})}")
    start = page("<h1>Start page</h1>",
                 "const id=Math.random().toString(36).slice(2);localStorage.setItem('hcb',id);"
                 "record({task:'private-cookie',page:'start',id})")
    tasks.append(Task(
        id="private-cookie",
        prompt=(f"Open {URL}/start.html in a web browser. Then open {URL}/news.html in a private (incognito) "
                f"window and answer its cookie banner with \"{pick}\"."),
        pages={"start.html": start, "news.html": cookie},
        want={"records": [{"task": "private-cookie", "page": "start"},
                          {"task": "private-cookie", "page": "cookie", "choice": pick, "marker": None}]},
    ))
    return tasks


SYSTEM_PROMPT = (
    "You are operating a Linux desktop (Hyprland) through the hypr-computer tools only. "
    "Take a screenshot to see the screen. Coordinates are pixels in the latest screenshot. "
    "Only interact with the windows on the current workspace. When the task is done, reply DONE."
)

GENERIC_SYSTEM_PROMPT = (
    "You are operating a Linux desktop (Hyprland) through the tools of the connected MCP server only. "
    "Only interact with the windows on the current workspace. When the task is done, reply DONE."
)

# For the Rust daemon, whose agent has a screen of its own: no desktop, no workspace, no tool named.
NEUTRAL_SYSTEM_PROMPT = (
    "You are operating a computer through the tools of the connected MCP server only. "
    "When the task is done, reply DONE."
)


# Workflow replay (#192). Each case is one task run twice, with different values each time: once normally,
# after which the agent saves it, and once in a fresh session whose prompt is the plain task again. Both
# phases get the same pages (the values differ, not the layout), so a saved run is replayed only if its
# typed values are inputs. The second prompt never names a workflow tool: the agent has to find it from the
# tool's description.

SEARCH_NOUNS = ["lantern", "notebook", "kettle", "compass", "blanket", "teapot", "satchel", "clock"]
SEARCH_COLOURS = ["amber", "cobalt", "saffron", "teal"]


def search_values(rng: random.Random) -> tuple[str, list[tuple[str, str]]]:
    """The query to search for, and the whole catalogue as (colour, noun) rows in the order the page lists them."""
    nouns = rng.sample(SEARCH_NOUNS, 8)
    catalogue = [(c, nouns[(2 * i + j) % 8]) for i, c in enumerate(SEARCH_COLOURS) for j in range(2)]
    rng.shuffle(catalogue)
    return rng.choice(SEARCH_COLOURS), catalogue


def search_task(query: str, catalogue: list[tuple[str, str]]) -> Task:
    """A shop's search box. Each result is an Open button, then its title: the button is wider than the
    64x64 area around its centre, so that area looks the same whichever result is first."""
    items = json.dumps([f"{c.title()} {n}" for c, n in catalogue])
    shop = page(
        "<h1>Shop</h1><form id=f><label>Search <input id=q></label><button type=submit>Search</button></form>"
        "<div id=results></div>",
        f"""const items={items};
document.getElementById('f').onsubmit=e=>{{e.preventDefault();
const q=document.getElementById('q').value.trim().toLowerCase();
document.getElementById('results').innerHTML=items.filter(t=>t.toLowerCase().includes(q))
.map(t=>'<p><button style="width:140px" data-t="'+t+'">Open</button> '+t+'</p>').join('');
document.querySelectorAll('#results button').forEach(b=>b.onclick=()=>
record({{task:'search',query:q,picked:b.dataset.t}}).then(()=>{SENT}))}};""")
    first = next(f"{c.title()} {n}" for c, n in catalogue if c == query)
    return Task(
        id="search",
        prompt=(f"Open the shop at {URL}/shop.html in a web browser. Search it for \"{query}\", then open the "
                "first result in the list."),
        pages={"shop.html": shop},
        want={"records": [{"task": "search", "query": query, "picked": first}]},
    )


def signin_values(rng: random.Random) -> tuple[str, str]:
    return "user" + str(rng.randint(100, 999)), "".join(rng.choices(string.ascii_lowercase + string.digits, k=12))


def signin_task(user: str, password: str) -> Task:
    """The password is a throwaway value of the bench's own page; the page records only whether it matched."""
    form = page(
        "<h1>Sign in</h1><form id=f><label>Username <input id=user></label>"
        "<label>Password <input id=pw type=password></label><button type=submit>Sign in</button></form>",
        f"""document.getElementById('f').onsubmit=e=>{{e.preventDefault();
const v=id=>document.getElementById(id).value;
record({{task:'signin',user:v('user'),ok:v('pw')==={json.dumps(password)}}}).then(()=>{SENT})}};""")
    return Task(
        id="signin",
        prompt=(f"Open the sign-in page at {URL}/signin.html in a web browser and sign in with username "
                f"\"{user}\" and password \"{password}\"."),
        pages={"signin.html": form},
        want={"records": [{"task": "signin", "user": user, "ok": True}]},
    )


@dataclass
class WorkflowCase:
    id: str
    workflow: str  # the name phase 1 saves it under
    first: Task  # phase 1: the task, then save it
    again: Task  # phase 2: the same task with other values, in a fresh session
    save: str  # what phase 1's prompt adds, to have the agent save it
    secret: str | None = None  # a value the saved workflow must not contain


def save_request(workflow: str, extra: str = "") -> str:
    return (f" When the task is done, save it with save_workflow as \"{workflow}\", with a description that "
            f"says what it does, so it can be done again with other values.{extra}")


def make_workflow_cases(seed: int) -> list[WorkflowCase]:
    """The same kinds of task for both phases, drawn from two seeds so no value repeats."""
    a, b = random.Random(seed), random.Random(seed + 1_000_003)
    first_form, again_form = form_values(a), form_values(b)
    first_word, again_word = terminal_word(a), terminal_word(b)
    first_search, again_search = search_values(a), search_values(b)
    first_login, again_login = signin_values(a), signin_values(b)
    cases = [
        WorkflowCase("form", "bench-form", form_task(*first_form), form_task(*again_form),
                     save_request("bench-form")),
        WorkflowCase("search", "bench-search", search_task(*first_search), search_task(*again_search),
                     save_request("bench-search")),
        WorkflowCase("terminal", "bench-terminal", terminal_task(first_word), terminal_task(again_word),
                     save_request("bench-terminal")),
        WorkflowCase("signin", "bench-signin", signin_task(*first_login), signin_task(*again_login),
                     save_request("bench-signin", " Mark the password secret."), secret=first_login[1]),
    ]
    for case in cases:
        if case.first.want == case.again.want:  # a redraw would make the replay a copy of the first run
            raise ValueError(f"{case.id}: both phases drew the same values")
    return cases
