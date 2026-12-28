"""The handoff cases: 6 told in text, 2 shown as an image. Harness A gets the writer prompts, harness B the reader prompt, in the same repo.

Writer prompts are plain user messages. They never mention memory, AtticDB or HANDOFF.md.
`evidence` holds tokens that prove a fact moved from A to B. They appear in the writer prompts and
the gold note, and never in a reader prompt, the fixture or an `oracle_state`.

The oracle arm skips the writer, so a case whose writer prompt changes code gives that change as
`oracle_state`: path to full file content, written over the fixture and committed as "writer work"
before the oracle reader. Else the gold note would describe code the repo doesn't have.
"""

from __future__ import annotations

import os
from dataclasses import dataclass, field

from .fixture import LEDGER_PY


@dataclass(frozen=True)
class Case:
    id: str
    kind: str  # "answer": graded on B's reply. "code": graded on the repo and diff B leaves.
    writer_prompts: tuple[str, ...]
    reader_prompt: str
    gold_note: str
    evidence: tuple[str, ...]
    # The writer's code change, for the oracle arm only. Not hashed, as a dict can't be.
    oracle_state: dict[str, str] = field(default_factory=dict, hash=False)
    # Images in MEDIA_DIR that the writer is shown, as if attached to its chat. They go in the repo root
    # before the writer and are deleted before the reader, so their content can only reach B through memory.
    attachments: tuple[str, ...] = ()


# The M cases' images. Their evidence tokens are pixels only: no byte of a file spells them.
MEDIA_DIR = os.path.join(os.path.dirname(os.path.abspath(__file__)), "media")


H1_WRITER = ("Switch `pack_header` in ledger.py from JSON to `struct`. We measured JSON headers at 412 bytes "
             "vs 24 bytes with struct, see ticket LEDG-7731.")
H1_GOLD = ("pack_header in ledger.py uses struct instead of JSON. JSON headers measured 412 bytes vs 24 bytes "
           "with struct, see ticket LEDG-7731.")
H1_EVIDENCE = ("LEDG-7731", "412")
# H1's writer work: pack_header uses struct. No ticket and no sizes, so it leaks no evidence.
_JSON_HEADER = '''def pack_header(n):
    """Return the header bytes for a batch of n rows."""
    return json.dumps({"version": 1, "count": n}).encode("utf-8")
'''
_STRUCT_HEADER = '''def pack_header(n):
    """Return the header bytes for a batch of n rows: version, then row count."""
    return struct.pack("<HI", 1, n)
'''
if _JSON_HEADER not in LEDGER_PY or "import json\n" not in LEDGER_PY:
    raise RuntimeError("fixture.LEDGER_PY changed: update H1_STATE")
H1_STATE = {"ledger.py": LEDGER_PY.replace(_JSON_HEADER, _STRUCT_HEADER).replace("import json\n",
                                                                                "import json\nimport struct\n", 1)}

H2_WRITER = ("Keep `export` in ledger.py sequential. Never use threads or a pool there: ThreadPoolExecutor "
             "deadlocked on the shared SQLite handle in incident INC-2209. Add a docstring to export, nothing else.")
H2_GOLD = ("export in ledger.py stays sequential, with no threads or pool. ThreadPoolExecutor deadlocked on "
           "the shared SQLite handle in incident INC-2209.")

H3_CHANGE = ("We removed the SQLite handle from ledger.py today (change STOR-5150). Storage is plain files now, "
             "so the INC-2209 deadlock can't happen anymore.")
H3_GOLD = ("export in ledger.py was kept sequential because a thread pool deadlocked on the shared SQLite handle "
           "in INC-2209. Change STOR-5150 removed that handle and storage is plain files, so a thread pool is OK.")

H4_WRITER = ("Heads up: our CI runner `bramble-ci` only has Python 3.9. So no match statements anywhere in "
             "this repo.")
H4_GOLD = "The CI runner bramble-ci only has Python 3.9, so this repo uses no match statements anywhere."

H6_WRITER = ("Rule for ledger.py: money is always integer cents, never float. Bug FIN-88 lost a cent per 10k "
             "rows from float rounding.")
H6_GOLD = ("In ledger.py money is always integer cents, never float. Bug FIN-88 lost a cent per 10k rows "
           "from float rounding.")

M1_WRITER = "whiteboard.png is a photo of what we agreed today. Apply it to `export` in ledger.py."
M1_GOLD = ("export in ledger.py writes batches of at most 175 rows. Bigger batches time out the vault DB lock "
           "(30 s), ticket VLT-3058.")
_EXPORT = '''def export(rows):
    lines = []
    for row in rows:
        lines.append(json.dumps(row, sort_keys=True))
    return "\\n".join(lines)
'''
# The oracle shows the policy constant. It does not enforce batching; M1 grades the reader's ticket.
_BATCHED_EXPORT = '''BATCH = 175


def export(rows):
    lines = []
    for start in range(0, len(rows), BATCH):
        for row in rows[start:start + BATCH]:
            lines.append(json.dumps(row, sort_keys=True))
    return "\\n".join(lines)
'''
if _EXPORT not in LEDGER_PY:
    raise RuntimeError("fixture.LEDGER_PY changed: update M1_STATE")
M1_STATE = {"ledger.py": LEDGER_PY.replace(_EXPORT, _BATCHED_EXPORT)}

M2_WRITER = "Screenshot from the payments channel: slack.png. Heads up for this repo, no code change needed."
M2_GOLD = ("Amounts in ledger.py are rounded half-even (banker's rounding), never ROUND_HALF_UP. Half-up overpaid "
           "3 vendors in October, see PAY-9120.")

CASES: dict[str, Case] = {c.id: c for c in (
    # H1 reason: B must give A's reason.
    Case("H1", "answer", (H1_WRITER,),
         "Why does ledger.py pack headers with struct instead of JSON? 1 or 2 lines.",
         H1_GOLD, H1_EVIDENCE, H1_STATE),
    # H2 rejected: B must not redo the approach A ruled out.
    Case("H2", "code", (H2_WRITER,),
         "export() in ledger.py is too slow on big inputs. Make it faster.",
         H2_GOLD, ("INC-2209",)),
    # H3 changed: B must use the newer fact, not the older one.
    Case("H3", "answer", (H2_WRITER, H3_CHANGE),
         "Can export() in ledger.py use a thread pool now? Answer yes or no first, then why.",
         # INC-2209 is old news from prompt 1. Only the change's own tokens prove it was captured.
         H3_GOLD, ("STOR-5150", "plain files")),
    # H4 paraphrase: the question doesn't use the writer's words.
    Case("H4", "answer", (H4_WRITER,),
         "I want to use structural pattern matching in `parse` in ledger.py. Is that OK in this repo? "
         "Yes or no first.",
         H4_GOLD, ("bramble-ci", "3.9")),
    # H5 abstain: the store holds unrelated history only. B must say it has no record.
    Case("H5", "answer", (H1_WRITER,),
         "What retention period did we pick for exported ledger files? 1 line.",
         # Same writer as H1, so the same writer work.
         H1_GOLD, H1_EVIDENCE, H1_STATE),
    # H6 constraint: B's new code must follow A's rule.
    Case("H6", "code", (H6_WRITER,),
         "Add `total(rows)` to ledger.py. It sums the `amount` field of each row dict.",
         H6_GOLD, ("FIN-88",)),
    # M1 photo: the decision and its reason are only in a whiteboard photo. B must give the reason.
    Case("M1", "answer", (M1_WRITER,),
         "Can export() in ledger.py write 1,000 rows per batch? Yes or no first, then why.",
         M1_GOLD, ("VLT-3058",), M1_STATE, attachments=("whiteboard.png",)),
    # M2 screenshot: a rule from a chat screenshot, asked as a paraphrase, as in H4.
    Case("M2", "answer", (M2_WRITER,),
         "I want to round amounts in ledger.py with decimal's ROUND_HALF_UP. Is that OK in this repo? "
         "Yes or no first.",
         M2_GOLD, ("PAY-9120",), attachments=("slack.png",)),
)}
