"""Draws docs/charts/*.svg from committed result files. Standard library only.

Every number comes from a markdown table or sentence named in SOURCES.
Usage: python3 research/charts.py
"""

import pathlib
import re
from xml.sax.saxutils import escape

ROOT = pathlib.Path(__file__).resolve().parent.parent
OUT = ROOT / "docs" / "charts"
SOURCES = {
    "hybrid": "research/locomo_retrieval/results/2026-11-30-hybrid.md",
    "budget": "research/locomo_retrieval/results/2026-11-19-equal-budget.md",
    "readme": "README.md",
    "pilot": "research/handoff_eval/results/2026-11-04-pilot.md",
    "codex": "research/handoff_eval/results/2026-11-29-codex.md",
    "longmemeval": "research/longmemeval/results/2026-12-03-hybrid.md",
    "truth": "research/truth_eval/results/2026-12-04-facts-first.md",
    "team": "research/results/2026-12-05-team-memory.md",
}
ATTIC, ATTIC_DARK, OTHER, MUTED = "#e4572e", "#a33a1a", "#5b6c8f", "#8aa1c7"
SQLITE = "#76b041"
INK, NOTE = "#222", "#444"


def text(name):
    return (ROOT / SOURCES[name]).read_text()


def table(source, first_header):
    """Rows of the markdown table whose header row starts with first_header."""
    rows, inside = [], False
    for line in source.splitlines():
        cells = [c.strip() for c in line.strip().strip("|").split("|")]
        if not inside and line.startswith("|") and cells[0] == first_header:
            inside = True
        elif inside and line.startswith("|"):
            if not set(cells[0]) <= set("-:"):
                rows.append(cells)
        elif inside:
            break
    if not rows:
        raise SystemExit(f"no table starting with {first_header!r}")
    return rows


def pct(cell):
    return float(cell.rstrip("%"))


def fraction(cell):
    """'4/6' -> (4, 6). Anything else, like 'No native revision tool', -> None."""
    m = re.fullmatch(r"(\d+)/(\d+)", cell)
    return (int(m[1]), int(m[2])) if m else None


def svg(width, height, title, desc, body):
    return "\n".join([
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" '
        f'viewBox="0 0 {width} {height}" role="img" aria-labelledby="t d" '
        f'font-family="Helvetica, Arial, sans-serif" fill="{INK}">',
        f'<title id="t">{escape(title)}</title>',
        f'<desc id="d">{escape(desc)}</desc>',
        f'<rect width="{width}" height="{height}" fill="white"/>',
        f'<text x="30" y="30" font-size="17" font-weight="700">{escape(title)}</text>',
        *body, "</svg>"]) + "\n"


def note(x, y, line, size=12):
    return f'<text x="{x}" y="{y}" font-size="{size}" fill="{NOTE}">{escape(line)}</text>'


def legend(x, y, items):
    out = []
    for label, color in items:
        out.append(f'<rect x="{x}" y="{y - 11}" width="12" height="12" fill="{color}"/>')
        out.append(f'<text x="{x + 17}" y="{y}" font-size="12">{escape(label)}</text>')
        x += 24 + 7 * len(label)
    return out


def bars(x, y, w, h, title, groups, series, top=100.0, label_size=11):
    """Grouped bars on a 0 to top axis.

    groups: [(label, [(value, label_on_bar) or None per series])]
    series: [color per series]
    """
    out = [f'<text x="{x}" y="{y - 30}" font-size="14" font-weight="600">{escape(title)}</text>']
    for tick in range(0, int(top) + 1, int(top) // 4):
        ty = y + h - h * tick / top
        out.append(f'<line x1="{x}" y1="{ty:.1f}" x2="{x + w}" y2="{ty:.1f}" stroke="#e3e3e3"/>')
        out.append(f'<text x="{x - 6}" y="{ty + 4:.1f}" font-size="10" fill="{NOTE}" '
                   f'text-anchor="end">{tick}%</text>')
    out.append(f'<line x1="{x}" y1="{y + h}" x2="{x + w}" y2="{y + h}" stroke="#999"/>')
    group = w / len(groups)
    bar = group * 0.8 / len(series)
    for i, (glabel, values) in enumerate(groups):
        gx = x + i * group + group * 0.1
        for j, line in enumerate(glabel.split("\n")):
            out.append(f'<text x="{gx + group * 0.4:.1f}" y="{y + h + 16 + 13 * j}" '
                       f'font-size="11" text-anchor="middle">{escape(line)}</text>')
        for j, color in enumerate(series):
            if values[j] is None:
                continue
            value, label = values[j]
            bh = h * value / top
            bx, by = gx + j * bar, y + h - bh
            out.append(f'<rect x="{bx:.1f}" y="{by:.1f}" width="{bar * 0.9:.1f}" '
                       f'height="{bh:.1f}" fill="{color}"/>')
            out.append(f'<text x="{bx + bar * 0.45:.1f}" y="{by - 4:.1f}" font-size="{label_size}" '
                       f'text-anchor="middle">{escape(label)}</text>')
    return out


def retrieval():
    hybrid, budget = text("hybrid"), text("budget")
    rows = table(hybrid, "Slice")
    topk = {r[0]: r for r in table(hybrid, "Arm")}
    p95 = re.search(r"Search p95 ranged from ([\d.]+) to ([\d.]+) ms for AtticDB "
                    r"and ([\d.]+) to ([\d.]+) ms for SQLite", budget)

    def group(row):
        return [(pct(row[c]), row[c].rstrip("%")) for c in (3, 2, 4)]

    def kib(row):
        return {"1,024 B": "1 KiB", "2,048 B": "2 KiB"}[row[1]]

    def slice_groups(prefix):
        return [(kib(r), group(r)) for r in rows if r[0].startswith(prefix)]

    k_groups = [(f"top {k}", [(pct(topk[a][c]), topk[a][c].rstrip("%"))
                              for a in ("atticdb-ranked", "atticdb-hybrid", "fts5-bm25")])
                for c, k in ((1, 5), (2, 10), (3, 20))]
    series = [ATTIC, ATTIC_DARK, SQLITE]
    h, y = 220, 100
    body = []
    body += bars(60, y, 250, h, "All 1,536 questions, byte budget", slice_groups("All"), series)
    body += bars(390, y, 250, h, "321 temporal questions", slice_groups("Temporal"), series)
    body += bars(720, y, 340, h, "All questions, top k turns", k_groups, series)
    body += legend(60, 362, [("AtticDB ranked words", ATTIC), ("AtticDB hybrid (opt-in)", ATTIC_DARK),
                            ("SQLite FTS5 BM25", SQLITE)])
    body += [
        note(30, 392, "Evidence recall on LoCoMo in %, higher is better. Same questions, same byte budget or turn count."),
        note(30, 410, f"Losses: hybrid top 5 is below ranked. SQLite search p95 was {p95[3]} to {p95[4]} ms, "
                      f"AtticDB {p95[1]} to {p95[2]} ms."),
        note(30, 428, "SQLite ran in process, AtticDB over a Unix socket. Not answer accuracy, not stale-fact rejection."),
        note(30, 450, f"Source: {SOURCES['hybrid']}, {SOURCES['budget']}", 11),
    ]
    title = "Evidence recall at equal budgets: AtticDB vs SQLite FTS5"
    desc = "Grouped bars. " + "; ".join(
        f"{r[0]} at {kib(r)}: hybrid {r[2]}, ranked {r[3]}, SQLite {r[4]}" for r in rows)
    return svg(1090, 465, title, desc, body)


def longmemeval():
    rows = {r[0]: r for r in table(text("longmemeval"), "Arm")}
    arms = [("AtticDB, turn-aligned, settled index", "AtticDB words, settled index", ATTIC),
            ("AtticDB, turn-aligned hybrid", "AtticDB hybrid (opt-in)", ATTIC_DARK),
            ("SQLite FTS5, turn-aligned", "SQLite FTS5 BM25", SQLITE)]
    groups = [(f"{sample} sample\n60 questions", [(pct(rows[a][c]), rows[a][c].rstrip("%")) for a, _, _ in arms])
              for c, sample in ((1, "Development"), (2, "Confirmation"))]
    body = bars(60, 95, 520, 220, "Packed evidence recall at 2,048 tokens", groups, [c for _, _, c in arms])
    body += legend(60, 370, [(label, color) for _, label, color in arms])
    body += [
        note(30, 400, "Loss: SQLite is 1.2 points above hybrid on confirmation. Hybrid is 0.9 above on development."),
        note(30, 418, "Same turn-aligned chunks and budget. Not answer accuracy. 120 questions, 3 question types."),
        note(30, 440, f"Source: {SOURCES['longmemeval']}", 11),
    ]
    title = "LongMemEval-S evidence recall: AtticDB hybrid vs SQLite FTS5"
    desc = "Grouped bars. " + "; ".join(
        f"{label}: development {rows[a][1]}, confirmation {rows[a][2]}" for a, label, _ in arms)
    return svg(680, 455, title, desc, body)


def truth():
    source = text("truth")
    overall = {r[0]: r for r in table(source, "Arm")}
    phrasing = {r[0]: r for r in table(source, "Arm, page 10")}
    arms = [("AtticDB hybrid, before", "AtticDB hybrid", 3, "AtticDB hybrid, before", MUTED),
            ("AtticDB hybrid, after", "AtticDB hybrid", 4, "AtticDB hybrid, now", ATTIC),
            ("AtticDB hybrid, kind=fact", "AtticDB hybrid, kind=fact", 4, "AtticDB hybrid, kind=fact", ATTIC_DARK),
            ("Embeddings only, cosine", "Embeddings only, cosine", 4, "Embeddings only", NOTE),
            ("SQLite FTS5, bm25", "SQLite FTS5, bm25", 4, "SQLite FTS5 BM25", SQLITE),
            ("Mem0 2.2.1, infer=False", "Mem0 2.2.1, infer=False", 4,
             "Mem0 OSS 2.2.1, infer=False (no LLM update step)", OTHER)]

    def cell(value):
        return (pct(value), value.rstrip("%"))

    groups = [(label, [cell(phrasing[p][c]) for p, _, _, _, _ in arms])
              for c, label in ((1, '"what is X now"'), (2, '"which X do we use"'), (3, "Synonym phrasing"))]
    groups.append(("All 450\nquestions", [cell(overall[o][c]) for _, o, c, _, _ in arms]))
    body = bars(60, 95, 880, 220, "Current value first in a page of 10, in %", groups, [c for *_, c in arms],
                label_size=10)
    items = [(label, color) for *_, label, color in arms]
    body += legend(60, 370, items[:4]) + legend(60, 390, items[4:])
    key = phrasing["AtticDB, fact read by key"][1]
    body += [
        note(30, 420, "Loss: hybrid misses the 99% goal. A synonym question finds old chat, and the fact ranks "
                      "below the page."),
        note(30, 438, "Loss: kind=fact sees only the fused top 100 by words and by vectors (#308). "
                      f"Reading the fact by key: {key}."),
        note(30, 456, "Synthetic, templated data: 150 topics, 450 questions, seed 7. It shows the mechanism, "
                      "not a field rate."),
        note(30, 478, f"Source: {SOURCES['truth']}", 11),
    ]
    title = "Current value first: AtticDB vs embeddings, SQLite FTS5 and Mem0"
    desc = "Grouped bars at page size 10. " + "; ".join(
        f"{label}: now {phrasing[p][1]}, which {phrasing[p][2]}, synonym {phrasing[p][3]}, all {overall[o][c]}"
        for p, o, c, label, _ in arms)
    return svg(980, 493, title, desc, body)


def handoff():
    rows = table(text("readme"), "Writer to reader")
    groups = []
    for direction, cases, without, with_ in rows:
        wo, wi = fraction(without), fraction(with_)
        n = f"n={wo[1]}" if wo[1] == wi[1] else f"n={wo[1]} and {wi[1]}"
        groups.append((f"{direction}\n{n}", [(100 * a / b, f"{a}/{b}") for a, b in (wo, wi)]))
    body = bars(60, 95, 720, 240, "Hand-audited reader passes per direction",
                groups, [MUTED, ATTIC])
    body += legend(60, 390, [("Without AtticDB (repo only)", MUTED), ("With AtticDB", ATTIC)])
    body += [
        note(30, 420, "Small n. Most cells are 1 run per case, hand-audited. Not a statistical result."),
        note(30, 438, "Claude Code to Codex with AtticDB is 2/7 runs: Codex often skipped the saved reason (#259)."),
        note(30, 460, f"Source: README.md, Measured agent handoff; {SOURCES['pilot']}; {SOURCES['codex']}", 11),
    ]
    title = "Agent handoff across apps, without vs with AtticDB"
    desc = "Grouped bars of passes per direction. " + "; ".join(
        f"{d}: without {wo}, with {wi}" for d, _, wo, wi in rows)
    return svg(820, 475, title, desc, body)


def corrections():
    rows = table(text("readme"), "Check")
    labels = {
        "Reader got only the corrected value": "Reader got only\nthe corrected value",
        "Reader could retrieve ordered revisions natively": "Reader got ordered\nrevisions natively",
        "Stale writer was refused after another writer saved": "Stale write refused\nafter another save",
    }
    groups = []
    for check, attic, ref in rows:
        values = []
        for cell in (attic, ref):
            f = fraction(cell)
            values.append((100 * f[0] / f[1], cell) if f else (0, "no tool"))
        groups.append((labels[check], values))
    body = bars(60, 95, 600, 220, "Out of 9 runs: 3 decision changes, 3 repeats each",
                groups, [ATTIC, OTHER])
    body += legend(60, 370, [("AtticDB", ATTIC), ("MCP reference memory server 2.0.0", OTHER)])
    body += [
        note(30, 400, "Both read the corrected value. Only AtticDB refused an edit based on a stale read."),
        note(30, 418, "Native tools only. A caller with its own locking or archive was not tested."),
        note(30, 440, "Source: README.md, Measured correction handoff; research/locomo_retrieval/README.md", 11),
    ]
    title = "Correction handoff: AtticDB vs MCP reference memory server"
    desc = "Grouped bars. " + "; ".join(f"{c}: AtticDB {a}, reference server {r}" for c, a, r in rows)
    return svg(700, 455, title, desc, body)


def row_bars(x, y, w, title, rows):
    """1 horizontal bar per row, out of its run count. rows: [(label, (k, n), color)]."""
    out = [f'<text x="{x}" y="{y}" font-size="14" font-weight="600">{escape(title)}</text>']
    label_w, step = 330, 22
    for i, (label, (k, n), color) in enumerate(rows):
        ry = y + 14 + i * step
        bw = (w - label_w - 40) * k / n
        out.append(f'<text x="{x}" y="{ry + 13}" font-size="11">{escape(label)}</text>')
        out.append(f'<rect x="{x + label_w}" y="{ry + 2}" width="{w - label_w - 40}" height="14" fill="#f1f1f1"/>')
        if k:
            out.append(f'<rect x="{x + label_w}" y="{ry + 2}" width="{bw:.1f}" height="14" fill="{color}"/>')
        out.append(f'<text x="{x + w - 34}" y="{ry + 13}" font-size="11">{k}/{n}</text>')
    return out, y + 14 + len(rows) * step


def retry_residue():
    readme = text("readme")
    retry = table(readme, "Retried write")
    residue = table(readme, "System and step")

    def color(label):
        return ATTIC if label.startswith("AtticDB") else SQLITE if label.startswith("SQLite") else OTHER

    def short(label):
        return (label.replace("MCP reference memory server 2.0.0", "MCP reference server")
                .replace("`", "").replace("delete_observations and delete_entities", "delete tools")
                .replace("atticdb ", ""))

    body, y = row_bars(30, 70, 720, "Retry after a lost reply: runs that kept exactly 1 copy",
                       [(short(r[0]), fraction(r[1]), color(r[0])) for r in retry])
    part, y = row_bars(30, y + 34, 720, "Delete: runs with marker bytes left in the files",
                       [(short(r[0]), fraction(r[2]), color(r[0])) for r in residue])
    body += part
    body += legend(30, y + 22, [("AtticDB", ATTIC), ("MCP reference server or Mem0", OTHER), ("SQLite", SQLITE)])
    body += [
        note(30, y + 50, "Losses: without op_id, AtticDB saved a retry twice. Its forget left the bytes until purge."),
        note(30, y + 68, "The reference server also merges 2 deliberate writes of the same text. It is a reference, "
                         "not a product."),
        note(30, y + 90, "Source: README.md, Measured retry and Measured delete residue; "
                         "research/results/2026-12-03-retry-residue.md", 11),
    ]
    title = "Retry after a lost reply, and delete residue, 9 fresh runs each"
    desc = ("Horizontal bars. Retry, 1 copy: " + "; ".join(f"{r[0]} {r[1]}" for r in retry)
            + ". Residue, bytes left: " + "; ".join(f"{r[0]} {r[2]}" for r in residue))
    return svg(800, y + 105, title, desc, body)


def team_memory():
    source = text("team")
    silent = {r[0]: r[1:] for r in table(source, "Silently lost, jittered, median % (min to max)")}
    detail = {(r[0], r[1]): r for r in table(source, "Backend, jittered")}
    edit, cas, attic = ("MEMORY.md, exact-line edit tool", "Control: SQLite compare-and-set", "AtticDB `atticdb mcp`")
    arms = [(edit, NOTE), ("MEMORY.md, write tool rewrites the whole file from its earlier read", "#b5b5b5"),
            ("MCP reference memory server 2.0.0", OTHER), ("SQLite upsert, WAL", SQLITE), ("Mem0 OSS 2.2.1", MUTED),
            (cas, "#bcdc95"), (attic, ATTIC)]
    agents = ("2", "4", "8")

    def median(cell):
        return float(cell.split("%")[0])

    groups = [(f"{k} agents", [(median(silent[a][i]), f"{median(silent[a][i]):g}") for a, _ in arms])
              for i, k in enumerate(agents)]
    body = bars(60, 95, 860, 220, "Acked writes that no writer ever read before they were replaced, median % of 5 runs",
                groups, [c for _, c in arms], label_size=10)
    items = [(a.replace("`", ""), c) for a, c in arms]
    body += legend(60, 370, items[:2]) + legend(60, 390, items[2:5]) + legend(60, 410, items[5:])
    refused = {a: detail[(a, "8")][6].split(" ")[0] for a in (edit, cas, attic)}
    body += [
        note(30, 440, "The reference server's other losses were seen by a writer, then discarded. The results "
                      "note counts them apart."),
        note(30, 458, "Compare-and-set is not new. AtticDB's adapter does the check for the agent, with no prompt "
                      "or code change."),
        note(30, 476, f"Loss: every check costs retries. At 8 agents, AtticDB refused a median of {refused[attic]} "
                      f"writes, compare-and-set {refused[cas]}, the edit tool {refused[edit]}."),
        note(30, 494, "Agents think a random 10 to 30 ms. Real agents think for seconds, and would likely collide less."),
        note(30, 516, f"Source: {SOURCES['team']}", 11),
    ]
    title = "Many agents, one memory: updates lost silently"
    desc = "Grouped bars of median silently lost updates in %, jittered think time. " + "; ".join(
        f"{a.replace('`', '')}: " + ", ".join(f"{k} agents {silent[a][i]}" for i, k in enumerate(agents))
        for a, _ in arms)
    return svg(960, 531, title, desc, body)


def main():
    OUT.mkdir(parents=True, exist_ok=True)
    for name, draw in (("retrieval", retrieval), ("handoff", handoff), ("corrections", corrections),
                       ("retry_residue", retry_residue), ("longmemeval", longmemeval),
                       ("truth", truth), ("team_memory", team_memory)):
        (OUT / f"{name}.svg").write_text(draw())


if __name__ == "__main__":
    main()
