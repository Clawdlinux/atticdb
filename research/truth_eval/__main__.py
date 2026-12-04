"""python -m research.truth_eval run --atticdb <bin> --semantic-model <dir> [--spike] [--page 10] [--mem0]"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(prog="python -m research.truth_eval",
                                     description="Does search return the current value of a decision?")
    sub = parser.add_subparsers(dest="cmd", required=True)
    r = sub.add_parser("run", help="run every arm and print the tables")
    r.add_argument("--atticdb", required=True, help="an atticdb binary built with --features semantic")
    r.add_argument("--semantic-model", required=True, type=Path, help="the potion-base-8M model dir")
    r.add_argument("--spike", action="store_true", help="the spike's data, to reproduce its numbers")
    r.add_argument("--page", type=int, default=10, help="page size, 1 to 100. Page size 5 is always scored too")
    r.add_argument("--seed", type=int, default=7)
    r.add_argument("--mem0", action="store_true", help="add the Mem0 arm. Skipped when Ollama or mem0 is absent")
    r.add_argument("--json", type=Path, help="also write the full result, rows included, as JSON here")
    child = sub.add_parser("mem0-child")  # Internal: the Mem0 arm's child process.
    child.add_argument("root")
    child.add_argument("--seed", type=int, required=True)
    child.add_argument("--pages", type=int, nargs="+", required=True)
    child.add_argument("--spike", action="store_true")
    args = parser.parse_args(argv)

    from . import arms, run

    if args.cmd == "mem0-child":
        print(json.dumps(arms.mem0_child(args.root, args.seed, args.spike, args.pages)))
        return 0
    if not 1 <= args.page <= arms.SEARCH_CAP:
        parser.error(f"--page must be 1 to {arms.SEARCH_CAP}")
    try:
        # The server runs from a temp dir, so both paths must be absolute.
        atticdb = str(Path(args.atticdb).resolve(strict=True))
        model = args.semantic_model.resolve(strict=True)
        result = run.run(atticdb, model, args.seed, args.page, args.mem0, spike=args.spike)
    except (OSError, run.lr.RunError, arms.SearchError) as e:
        print(f"truth_eval: {e}", file=sys.stderr)
        return 1
    if args.json:
        args.json.write_text(json.dumps(result, indent=1) + "\n", encoding="utf-8")
    print(run.report(result))
    return 0


if __name__ == "__main__":
    sys.exit(main())
