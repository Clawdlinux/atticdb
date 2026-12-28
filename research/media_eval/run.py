"""Image or text note: can an agent answer from a note another session wrote, and what does each cost?

Phase 1, describe: 1 Copilot CLI session per image opens it and writes a short note.
Phase 2, answer: for each image, 1 session opens the image and 1 opens the note, and each answers the
same 3 questions. Both read 1 file with the same `view` tool, so the only difference is the file.

Content tokens: Copilot logs a `session.usage_record` per model call. The file's cost is the input
tokens of the call after the view, minus the first call's input and output tokens. That holds when
the agent's only tool in its first turn was a view of 1 file, and is empty otherwise.

Each session gets an empty, temporary COPILOT_HOME and work dir. Copilot's login is in the OS
keychain, so it works there. No GitHub or COPILOT_* variable is passed on.
"""

from __future__ import annotations

import argparse
import csv
import datetime
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
from dataclasses import dataclass, field

from ..setup_eval.proc import _kill_group
from .questions import IMAGES, Question

HERE = os.path.dirname(os.path.abspath(__file__))
IMAGE_DIR = os.path.join(HERE, "images")
DESCRIBE = ("Open {file} with your view tool. Write a note about it for a teammate who can't see it. "
            "Keep every number, name, id, color, highlight and arrow. Plain text, at most 120 words. "
            "Reply with the note only.")
ANSWER = ("Open {file} with your view tool, then answer these questions about it. "
          "Reply with exactly {n} numbered lines, 1 short answer each.\n{questions}")
DROPPED_PREFIXES = ("COPILOT_", "GH_", "GITHUB_")


@dataclass
class Session:
    reply: str = ""
    calls: list[tuple[int, int]] = field(default_factory=list)  # (input, output) tokens per model call
    viewed: list[str] = field(default_factory=list)  # paths the first turn viewed
    premium: float = 0.0
    error: str = ""
    seconds: float = 0.0
    first_turn_other_tool: bool = False


def child_env(base: dict, copilot_home: str) -> dict:
    env = {k: v for k, v in base.items() if not k.startswith(DROPPED_PREFIXES)}
    env["COPILOT_HOME"] = copilot_home
    return env


def parse_events(lines) -> Session:
    """Reads a Copilot session-state events.jsonl."""
    s = Session()
    for line in lines:
        try:
            e = json.loads(line)
        except ValueError:
            continue
        t, d = e.get("type", ""), e.get("data") or {}
        if t == "session.usage_record":
            u = d.get("usage") or {}
            s.calls.append((int(u.get("inputTokens", 0)), int(u.get("outputTokens", 0))))
        elif t == "tool.execution_start" and len(s.calls) == 1:
            # Only the first turn's tools, between the first and the second model call.
            if d.get("toolName") == "view":
                s.viewed.append((d.get("arguments") or {}).get("path", ""))
            else:
                s.first_turn_other_tool = True
        elif t == "assistant.message" and not d.get("toolRequests") and d.get("content"):
            s.reply = d["content"]
        elif t == "session.shutdown":
            s.premium = float((d.get("accountingSnapshot") or {}).get("totalPremiumRequestCost", 0) or 0)
        elif t == "session.error":
            s.error = str(d.get("message") or d)[:200]
    return s


def content_tokens(s: Session) -> int | None:
    """The viewed file's input tokens, or None unless the first turn only viewed 1 file."""
    if s.first_turn_other_tool or len(s.viewed) != 1 or len(s.calls) < 2:
        return None
    (in0, out0), (in1, _) = s.calls[0], s.calls[1]
    return in1 - in0 - out0


def run_session(prompt: str, files: dict[str, bytes], model: str, timeout: float) -> Session:
    tmp = tempfile.mkdtemp(prefix="media-eval-")
    work, home = os.path.join(tmp, "work"), os.path.join(tmp, "copilot")
    os.makedirs(work)
    os.makedirs(home)
    try:
        for name, data in files.items():
            with open(os.path.join(work, name), "wb") as f:
                f.write(data)
        argv = ["copilot", "-p", prompt, "--output-format", "json", "--allow-all-tools", "--no-auto-update",
                "--model", model]
        start = datetime.datetime.now()
        p = subprocess.Popen(argv, cwd=work, env=child_env(dict(os.environ), home), start_new_session=True,
                             stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        try:
            p.communicate(timeout=timeout)
            code = p.returncode
        except subprocess.TimeoutExpired:
            code = -1
            _kill_group(p.pid)
            try:
                p.communicate(timeout=10)
            except subprocess.TimeoutExpired:
                for pipe in (p.stdout, p.stderr):
                    if pipe:
                        pipe.close()
                p.wait(timeout=10)
        except BaseException:
            _kill_group(p.pid)
            p.wait()
            raise
        finally:
            _kill_group(p.pid)
        lines = []
        state = os.path.join(home, "session-state")
        for d in sorted(os.listdir(state)) if os.path.isdir(state) else []:
            p = os.path.join(state, d, "events.jsonl")
            if os.path.isfile(p):
                with open(p) as f:
                    lines += f.readlines()
        s = parse_events(lines)
        s.seconds = (datetime.datetime.now() - start).total_seconds()
        if code != 0 and not s.error:
            s.error = "timed out" if code == -1 else f"exit {code}"
        return s
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


def numbered(reply: str) -> dict[int, str]:
    out: dict[int, str] = {}
    for line in (reply or "").splitlines():
        m = re.match(r"^\s*(?:\*\*)?(\d+)[.):]\s*(.*)$", line)
        if m and int(m.group(1)) not in out:
            out[int(m.group(1))] = m.group(2)
    return out


def right(answer: str, q: Question) -> bool:
    t = (answer or "").lower().replace("*", "")
    return any(re.search(p, t) for p in q.accept)


def answer_prompt(file: str, qs: tuple[Question, ...]) -> str:
    return ANSWER.format(file=file, n=len(qs), questions="\n".join(f"{i}. {q.text}" for i, q in enumerate(qs, 1)))


def plan_sessions(images: list[str]) -> int:
    return 3 * len(images)


def parse(argv=None) -> argparse.Namespace:
    p = argparse.ArgumentParser(prog="python3 -m research.media_eval", description=__doc__.split("\n\n")[0])
    p.add_argument("--images", default=",".join(IMAGES), help="comma list of image names")
    p.add_argument("--model", required=True, help="the model that answers, passed to copilot --model")
    p.add_argument("--describe-model", default="", help="the model that writes the notes. Default --model")
    p.add_argument("--max-sessions", type=int, required=True, help="refuse a run that needs more sessions")
    p.add_argument("--timeout", type=float, default=240.0)
    p.add_argument("--out", default=os.path.join(HERE, "results"))
    p.add_argument("--dry-run", action="store_true")
    a = p.parse_args(argv)
    a.images = [i for i in a.images.split(",") if i]
    bad = [i for i in a.images if i not in IMAGES]
    if bad:
        p.error(f"unknown images: {', '.join(bad)}")
    a.describe_model = a.describe_model or a.model
    need = plan_sessions(a.images)
    if need > a.max_sessions:
        p.error(f"the run needs {need} sessions, over --max-sessions {a.max_sessions}")
    return a


def main(argv=None) -> int:
    a = parse(argv)
    if a.dry_run:
        print(f"{plan_sessions(a.images)} Copilot sessions: describe with {a.describe_model}, "
              f"answer with {a.model}, images {', '.join(a.images)}")
        return 0
    stamp = datetime.date.today().isoformat()
    name = f"{stamp}-{a.describe_model}-to-{a.model}"
    path = os.path.join(a.out, name)
    try:
        os.makedirs(path)
    except FileExistsError:
        print(f"refusing to overwrite existing run dir: {path}", file=sys.stderr)
        return 1
    qrows, srows = [], []
    for img in a.images:
        with open(os.path.join(IMAGE_DIR, img + ".png"), "rb") as f:
            png = f.read()
        d = run_session(DESCRIBE.format(file=img + ".png"), {img + ".png": png}, a.describe_model, a.timeout)
        srows.append(session_row(img, "describe", d))
        answers = [("image", img + ".png", png)]
        if not d.error:
            note = d.reply.strip() + "\n"
            with open(os.path.join(a.out, name, img + ".md"), "w") as f:
                f.write(note)
            answers.append(("note", img + ".md", note.encode()))
        qs = IMAGES[img]
        for arm, file, data in answers:
            s = run_session(answer_prompt(file, qs), {file: data}, a.model, a.timeout)
            srows.append(session_row(img, arm, s))
            if s.error:
                continue
            got = numbered(s.reply)
            for i, q in enumerate(qs, 1):
                qrows.append({"image": img, "arm": arm, "q": i, "visual": int(q.visual),
                              "correct": int(right(got.get(i, ""), q)), "answer": got.get(i, "")})
        print(f"{img}: done", file=sys.stderr)
    write_csv(os.path.join(a.out, name, "answers.csv"), qrows,
              ["image", "arm", "q", "visual", "correct", "answer"])
    write_csv(os.path.join(a.out, name, "sessions.csv"), srows)
    with open(os.path.join(a.out, name, "README.md"), "w") as f:
        f.write(summary(name, a, qrows, srows))
    print(f"wrote {os.path.relpath(os.path.join(a.out, name))}")
    return 1 if any(r["error"] for r in srows) else 0


def session_row(img: str, arm: str, s: Session) -> dict:
    ct = content_tokens(s)
    return {"image": img, "arm": arm, "content_tokens": "" if ct is None else ct, "calls": len(s.calls),
            "input_tokens": sum(i for i, _ in s.calls), "output_tokens": sum(o for _, o in s.calls),
            "viewed": len(s.viewed), "premium": s.premium, "seconds": round(s.seconds, 1), "error": s.error}


def write_csv(path: str, rows: list[dict], fieldnames: list[str] | None = None) -> None:
    with open(path, "w", newline="") as f:
        w = csv.DictWriter(f, fieldnames=list(rows[0]) if rows else (fieldnames or ["empty"]))
        w.writeheader()
        w.writerows(rows)


def _share(rows, **match) -> str:
    sel = [r for r in rows if all(r[k] == v for k, v in match.items())]
    return f"{sum(r['correct'] for r in sel)}/{len(sel)}" if sel else "n/a"


def _break_even(srows: list[dict]) -> list[int]:
    costs = {}
    for r in srows:
        if r["arm"] in ("describe", "image", "note") and r["content_tokens"] not in ("", None):
            costs.setdefault(r["image"], {})[r["arm"]] = int(r["content_tokens"])
    reads = []
    for c in costs.values():
        if "image" not in c or "note" not in c:
            continue
        initial = c.get("describe", c["image"])
        saving = c["image"] - c["note"]
        if saving > 0:
            reads.append((initial + saving - 1) // saving)
    return reads


def summary(name: str, a: argparse.Namespace, qrows: list[dict], srows: list[dict]) -> str:
    lines = [f"# {name}", "", f"Describe model: {a.describe_model}. Answer model: {a.model}. "
             f"Images: {len(a.images)}. Synthetic images, 1 run each. Not a statistical result.", "",
             "| Answers from | Text questions right | Visual questions right | All |", "|---|---|---|---|"]
    for arm in ("image", "note"):
        lines.append(f"| {arm} | {_share(qrows, arm=arm, visual=0)} | {_share(qrows, arm=arm, visual=1)} "
                     f"| {_share(qrows, arm=arm)} |")
    lines += ["", "| Image | Image tokens | Note tokens | Image answers right | Note answers right |",
              "|---|---|---|---|---|"]
    for img in a.images:
        tok = {r["arm"]: r["content_tokens"] for r in srows if r["image"] == img}
        lines.append(f"| {img} | {tok.get('image', '')} | {tok.get('note', '')} | "
                     f"{_share(qrows, image=img, arm='image')} | {_share(qrows, image=img, arm='note')} |")
    errs = [f"{r['image']} {r['arm']}: {r['error']}" for r in srows if r["error"]]
    skipped = sum(r["arm"] == "describe" and bool(r["error"]) for r in srows)
    excluded = sum(r["arm"] in ("image", "note") and bool(r["error"]) for r in srows)
    lines += ["", f"Sessions: {len(srows)}. Premium requests: {sum(r['premium'] for r in srows):g}. "
              f"Errors: {len(errs)}.", f"Skipped: {skipped + excluded}. Note sessions not run: {skipped}. "
              f"Errored answer sessions excluded from scoring: {excluded}."] + [f"- {e}" for e in errs]
    reads = _break_even(srows)
    if reads:
        span = str(min(reads)) if min(reads) == max(reads) else f"{min(reads)}-{max(reads)}"
        lines += ["", f"Break-even: {span} note reads (input tokens only; "
                  "excludes note-writing output and session overhead)."]
    return "\n".join(lines) + "\n"


if __name__ == "__main__":
    sys.exit(main())
