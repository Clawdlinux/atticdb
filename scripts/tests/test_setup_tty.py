"""Drives `atticdb setup` through a real terminal, as a person would, against ATTICDB_BIN.

Each test gets a short temp HOME under /tmp, with a minimal PATH, so the real HOME is
never touched and detection finds only the apps the test creates. Removing the home stops
any server setup started, as `serve` exits when its LOCK is gone (D114).
"""

import os
import re
import select
import shutil
import subprocess
import tempfile
import time

import pytest

# Absolute, as each run changes into its own dir before it runs the binary.
BIN = os.path.abspath(os.environ["ATTICDB_BIN"]) if os.environ.get("ATTICDB_BIN") else ""

pytestmark = [
    pytest.mark.skipif(os.name == "nt", reason="pty is Unix only"),
    pytest.mark.skipif(not BIN or not os.path.isfile(BIN), reason="ATTICDB_BIN is unset or not a file"),
]

APPS = "Which apps? [claude-code,codex] "
HOOK = "Load memory at chat start, and save Claude Code's compaction summaries? [Y/n] "
HOOK_CODEX = "Load memory at the start of each chat? [Y/n] "
NOTES = "Save notes without asking? (Claude Code and Codex. Saving a rule always asks.) [Y/n] "
APPLY = "Apply? [Y/n] "
HANDOFF = "Turn on handoff? [y/N] "


@pytest.fixture
def home():
    # Short, so the server's socket path stays under the 104-byte sun_path limit on macOS.
    root = tempfile.mkdtemp(prefix="su", dir="/tmp")
    path = os.path.join(root, "h")
    os.mkdir(path, 0o700)
    # A config dir each, so setup finds exactly Claude Code and Codex.
    os.mkdir(os.path.join(path, ".claude"))
    os.mkdir(os.path.join(path, ".codex"))
    yield path
    shutil.rmtree(root, ignore_errors=True)
    deadline = time.time() + 10
    while time.time() < deadline and servers(root):
        time.sleep(0.2)
    assert not servers(root), "a server outlived its home"


def servers(root):
    ps = subprocess.run(["ps", "-eo", "args="], capture_output=True, text=True, check=True).stdout
    return [line for line in ps.splitlines() if root in line and " serve " in line]


def setup(home, answers, timeout=60, cwd=None):
    """Runs `atticdb setup` on a pty in `cwd`, else in `home`. Sends each answer once its
    prompt shows. Returns the exit code, the output without colors or CRs, and the prompts
    that weren't reached."""
    import pty

    env = {"PATH": "/usr/bin:/bin", "HOME": home, "TERM": "xterm-256color", "LANG": "C.UTF-8"}
    pid, fd = pty.fork()
    if pid == 0:
        os.chdir(cwd or home)
        os.execve(BIN, [BIN, "setup"], env)
    pending, out, seen = list(answers), "", 0
    deadline = time.time() + timeout
    while time.time() < deadline:
        ready, _, _ = select.select([fd], [], [], 0.2)
        if not ready:
            continue
        try:
            chunk = os.read(fd, 4096).decode(errors="replace")
        except OSError:
            break
        if not chunk:
            break
        out += chunk
        if pending and pending[0][0] in out[seen:]:
            seen = out.index(pending[0][0], seen) + len(pending[0][0])
            os.write(fd, (pending.pop(0)[1] + "\n").encode())
    else:
        os.kill(pid, 9)
    _, status = os.waitpid(pid, 0)
    os.close(fd)
    text = re.sub(r"\x1b\[[0-9;?]*[A-Za-z]", "", out).replace("\r", "")
    return os.waitstatus_to_exitcode(status), text, [prompt for prompt, _ in pending]


@pytest.mark.parametrize("answer", ["y", "", "YeS"])
def test_setup_asks_then_connects_and_checks(home, answer):
    # Codex only: Claude Code's MCP entry needs the claude CLI, which CI doesn't have.
    answers = [(APPS, "codex"), (HOOK_CODEX, ""), (NOTES, ""), (HANDOFF, ""), (APPLY, answer)]
    code, out, missed = setup(home, answers)
    assert missed == [], out
    assert code == 0, out
    # The prompts come in this order, and the plan shows before anything is written.
    order = [out.index(text) for text in (APPS, HOOK_CODEX, NOTES, HANDOFF, "Plan:\n", APPLY, "Applying:\n")]
    assert order == sorted(order), out
    assert "\n1 connected, 0 with skipped parts.\n" in out, out
    assert "\n  Codex: ok\n" in out, out
    assert "\nNext:\n" in out and "\nTry it: " in out, out
    assert os.path.isfile(os.path.join(home, ".codex", "config.toml"))
    with open(os.path.join(home, ".codex", "hooks.json")) as hooks:
        assert "--handoff" not in hooks.read()  # Enter keeps handoff off.
    assert not os.path.exists(os.path.join(home, ".claude.json"))


@pytest.mark.parametrize("answer", ["n", "NO"])
def test_setup_writes_nothing_when_declined(home, answer):
    before = sorted(os.listdir(home))
    code, out, missed = setup(home, [(APPS, "codex"), (HOOK_CODEX, "n"), (NOTES, "n"), (APPLY, answer)])
    assert missed == [], out
    assert code == 0, out
    assert f"Nothing changed. To set it up later, run: {BIN} setup\n" in out, out
    assert sorted(os.listdir(home)) == before
    assert os.listdir(os.path.join(home, ".codex")) == []


def test_setup_asks_again_after_a_bad_answer(home):
    code, out, missed = setup(home, [(APPS, "aider"), (APPS, "codex"), (HOOK_CODEX, "maybe"),
                                     ("Answer y or n.", ""), (NOTES, ""), (HANDOFF, ""), (APPLY, "maybe"), (APPLY, "n")])
    assert missed == [], out
    assert code == 0, out
    assert "Answer with a comma list of copilot, vscode, claude-code, codex" in out, out
    assert out.count("Answer y or n.") == 2, out
    assert f"Nothing changed. To set it up later, run: {BIN} setup\n" in out, out


@pytest.fixture
def repo(home):
    """A git repo `rp` next to the home, with an AGENTS.md of 2 sections."""
    path = os.path.join(os.path.dirname(home), "rp")
    os.makedirs(os.path.join(path, ".git"))
    with open(os.path.join(path, "AGENTS.md"), "w") as file:
        file.write("# rp\n\nUse pnpm, not npm.\n\n## Testing\n\nRun pnpm test.\n")
    return path


IMPORT = "Import 2 sections of AGENTS.md as facts under repo/rp/imported/? [Y/n] "


def agents_md(repo):
    with open(os.path.join(repo, "AGENTS.md"), "rb") as file:
        return file.read()


def test_setup_imports_repo_rules_after_a_yes(home, repo):
    before = agents_md(repo)
    answers = [(APPS, "codex"), (HOOK_CODEX, ""), (NOTES, ""), (HANDOFF, ""), (IMPORT, ""), (APPLY, "y")]
    code, out, missed = setup(home, answers, cwd=repo)
    assert missed == [], out
    assert code == 0, out
    order = [out.index(text) for text in (NOTES, IMPORT, "Plan:\n", "  repo/rp/imported/agents-md: Use pnpm",
                                          APPLY, "Applying:\n", "\nFacts:\n", "Checks:\n")]
    assert order == sorted(order), out
    assert "\n  repo/rp/imported/agents-md/testing: added\n" in out, out
    assert "\n  2 added, 0 updated, 0 unchanged, 0 kept.\n" in out, out
    assert agents_md(repo) == before


def test_setup_imports_nothing_after_a_no(home, repo):
    before = agents_md(repo)
    answers = [(APPS, "codex"), (HOOK_CODEX, ""), (NOTES, ""), (HANDOFF, ""), (IMPORT, "n"), (APPLY, "y")]
    code, out, missed = setup(home, answers, cwd=repo)
    assert missed == [], out
    assert code == 0, out
    assert "repo/rp/imported/agents-md" not in out and "Facts" not in out, out
    assert agents_md(repo) == before
