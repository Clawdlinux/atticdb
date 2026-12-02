"""Power-loss test on a real filesystem, through LazyFS.

LazyFS keeps unsynced writes in its own memory, so killing it loses them as a power
cut does. Each round mounts LazyFS, checks every write known to be durable, appends
from several writers, then cuts power: at a chosen syscall, or at a random moment.
About 1 round in 4 forgets durable turns instead, stops the server, and cuts power
during `atticdb purge --data-dir` (design 0011). A later purge round finishes an
interrupted one, and the last round finishes it with no cut. Forgotten turns come back
as placeholders, and after a finished purge their content is in no file.
After each cut, `atticdb verify` runs on the raw directory LazyFS left behind.

    python3 tests/crash/power_loss.py --lazyfs <lazyfs checkout> [--rounds N] [--seed S]

The seed fixes the cut choices and the written data, not thread timing. On failure the
data directory stays in --work.
"""

import argparse
import json
import os
import random
import shutil
import signal
import subprocess
import sys
import threading
import time

sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", "..", "clients", "python"))
from atticdb_client import Client, Error  # noqa: E402

TOKEN = "token-a-0123456789abcdefghijklmnopqrstuv"
WRITERS = 8
SIZES = [200] * 16 + [32 << 10] * 3 + [128 << 10]
# (timing, op, from, to). LazyFS kills itself when an op's path fully matches the regex.
CUTS = [
    ("before", "fsync", ".*/seg-.*", None),
    ("after", "fsync", ".*/seg-.*", None),
    ("before", "write", ".*/seg-.*", None),
    ("before", "rename", ".*/spare.zdb", ".*/seg-.*"),
    ("after", "rename", ".*/MANIFEST.tmp", ".*/MANIFEST"),
    ("after", "rename", ".*/SUPERBLOCK.tmp", ".*/SUPERBLOCK"),
    ("after", "fsync", ".*/ckpt-.*", None),
]
# During `atticdb purge`: before a segment copy is synced, around its rename over the
# segment, and after `PURGE` says running.
PURGE_CUTS = [
    ("before", "fsync", ".*/purge.tmp", None),
    ("before", "rename", ".*/purge.tmp", ".*/seg-.*"),
    ("after", "rename", ".*/purge.tmp", ".*/seg-.*"),
    ("after", "rename", ".*/PURGE.tmp", ".*/PURGE"),
]


def wait(check, what, timeout=60.0):
    deadline = time.monotonic() + timeout
    while not check():
        assert time.monotonic() < deadline, f"timed out waiting for {what}"
        time.sleep(0.02)


class Rig:
    """LazyFS over `root`, mounted at `mnt`, and atticdb serving from `mnt/d`."""

    def __init__(self, args):
        self.args, w = args, args.work
        shutil.rmtree(w, ignore_errors=True)
        self.mnt, self.root, self.fifo, self.sock = f"{w}/mnt", f"{w}/root", f"{w}/f.fifo", f"{w}/s.sock"
        for d in (self.mnt, f"{self.root}/d", f"{w}/scratch"):
            os.makedirs(d, 0o700)
        with open(f"{w}/lazyfs.toml", "w") as f:
            f.write(f'[faults]\nfifo_path="{self.fifo}"\n[cache]\napply_eviction=false\n'
                    '[cache.simple]\ncustom_size="4GB"\nblocks_per_page=1\n'
                    f'[filesystem]\nlog_all_operations=false\nlogfile="{w}/lazyfs.log"\n')
        with os.fdopen(os.open(f"{w}/c.json", os.O_WRONLY | os.O_CREAT, 0o600), "w") as f:
            json.dump({"tenants": [{"name": "a", "token": TOKEN}]}, f)
        with os.fdopen(os.open(f"{w}/token", os.O_WRONLY | os.O_CREAT, 0o600), "w") as f:
            f.write(TOKEN)
        self.fs = self.db = None

    def start(self):
        w = self.args.work
        self.fs = subprocess.Popen(
            [f"{self.args.lazyfs}/lazyfs/build/lazyfs", self.mnt, "--config-path", f"{w}/lazyfs.toml",
             "-o", "allow_other", "-o", "modules=subdir", "-o", f"subdir={self.root}", "-f"],
            stdout=subprocess.DEVNULL, stderr=open(f"{w}/lazyfs.out", "ab"))
        wait(lambda: self.fs.poll() is not None or os.path.ismount(self.mnt), "LazyFS mount")
        assert os.path.ismount(self.mnt), f"LazyFS did not mount: {open(f'{w}/lazyfs.out').read()[-800:]}"
        log = open(f"{w}/serve.log", "ab")
        self.db = subprocess.Popen(
            [self.args.bin, "serve", "--config", f"{w}/c.json", "--data-dir", f"{self.mnt}/d",
             "--listen", "none", "--unix-socket", self.sock],
            stdin=subprocess.DEVNULL, stdout=log, stderr=log)
        wait(lambda: self.db.poll() is not None or os.path.exists(self.sock), "atticdb socket")
        assert self.db.poll() is None, f"atticdb exited: {open(f'{w}/serve.log').read()[-500:]}"

    def client(self):
        return Client(f"unix://{self.sock}", TOKEN, retry_deadline=5.0)

    def arm(self, cut):
        """Tells LazyFS to kill itself at `cut`, a row of CUTS or PURGE_CUTS."""
        timing, op, src, dst = cut
        with open(self.fifo, "w") as f:
            f.write(f"lazyfs::crash::timing={timing}::op={op}::from_rgx={src}"
                    + (f"::to_rgx={dst}" if dst else "") + "\n")

    def cut(self, rng):
        """Kills LazyFS, then atticdb. Returns the cut that happened."""
        cut = ("random",)
        if rng.random() < 0.5:
            timing, op, src, dst = rng.choice(CUTS)
            self.arm((timing, op, src, dst))
            try:
                self.fs.wait(timeout=rng.uniform(0.5, 3.0))
                cut = (timing, op, src)
            except subprocess.TimeoutExpired:
                cut = ("random", f"{timing} {op} {src} did not fire")
        self.stop()
        return cut

    def purge(self, rng, finish=False):
        """Stops the server, then runs `atticdb purge` and cuts power during it, unless
        `finish`. Returns the cut that happened."""
        self.db.send_signal(signal.SIGTERM)
        self.db.wait(timeout=60)
        args = [self.args.bin, "purge", "--data-dir", f"{self.mnt}/d"]
        log = open(f"{self.args.work}/purge.log", "ab")
        if finish:
            done = subprocess.run(args, stdin=subprocess.DEVNULL, stdout=log, stderr=log, timeout=600)
            assert done.returncode == 0, f"purge failed: {open(f'{self.args.work}/purge.log').read()[-600:]}"
            self.stop()
            return ("finished",)
        cut = ("random",)
        if rng.random() < 0.6:
            row = rng.choice(PURGE_CUTS)
            self.arm(row)
            cut = row[:3]
        run = subprocess.Popen(args, stdin=subprocess.DEVNULL, stdout=log, stderr=log)
        try:
            # A cut kills LazyFS, so the purge fails on its next call. Else it may finish.
            run.wait(timeout=rng.uniform(0.05, 2.0) if cut[0] == "random" else 120)
        except subprocess.TimeoutExpired:
            pass
        if cut[0] != "random" and self.fs.poll() is None:
            cut = ("random", f"{' '.join(cut)} did not fire")
        self.stop()
        if run.poll() is None:
            run.send_signal(signal.SIGKILL)
        run.wait()
        return cut + (f"purge exit {run.returncode}",)

    def forget(self, lsns):
        """Forgets `lsns` through the running server."""
        done = subprocess.run(
            [self.args.bin, "forget", "lsns", "--url", f"unix://{self.sock}", "--token-file",
             f"{self.args.work}/token", "--lsns", ",".join(map(str, lsns))],
            capture_output=True, text=True, timeout=60)
        assert done.returncode == 0, f"forget failed: {done.stderr.strip()}"

    def stop(self):
        for proc in (self.fs, self.db):
            if proc and proc.poll() is None:
                proc.send_signal(signal.SIGKILL)
                proc.wait()
        subprocess.run(["fusermount3", "-uz", self.mnt], check=False, capture_output=True)
        if os.path.exists(self.sock):
            os.remove(self.sock)


def write(client, rng, session, stop, attempted, acked, committed, errors, crashes):
    """Appends until stopped or cut. Any unexpected exception goes to `crashes`."""
    try:
        while not stop.is_set():
            batch = f"{session}.{rng.getrandbits(48):x}"
            sizes = [rng.choice(SIZES) for _ in range(rng.randint(1, 4))]
            contents = [f"{batch}/{j}|".ljust(size, "x") for j, size in enumerate(sizes)]
            attempted[batch] = contents
            try:
                receipt = client.append("a", session, [{"role": "user", "content": c} for c in contents])
            except Error as error:
                errors.append(str(error))
                return
            # Durable, but the server could not rebuild the receipt: check the batch by name.
            if receipt["seqs"] is None:
                committed.add(batch)
            else:
                acked.extend(zip(receipt["seqs"], contents))
    except BaseException as error:  # noqa: BLE001
        crashes.append(f"{session}: {error!r}")


def check(client, attempted, durable, committed, forgotten, lsns, purged=False):
    """Durable turns are back at their sequences, sequences are dense, batches are whole.
    Every batch in `committed` is back, though its sequences are unknown. A forgotten turn
    is back as a placeholder, and only a forgotten one. With `purged`, each says so.
    Fills `lsns` with each turn's LSN."""
    for session, expected in durable.items():
        turns, since, was = [], 1, dict(expected)
        while page := client.window("a", session, since_seq=since, limit=1000, max_bytes=8 << 20)["turns"]:
            for t in page:
                seq = t["seq"]
                lsns[(session, seq)] = t["lsn"]
                if t.get("redacted"):
                    assert seq in forgotten[session], f"{session}: turn {seq} hidden, never forgotten"
                    assert not purged or t.get("purged"), f"{session}: turn {seq} not purged"
                    # Its content is gone from reads. It stands for the turn written.
                    turns.append((seq, was[seq]))
                else:
                    assert seq not in forgotten[session], f"{session}: forgotten turn {seq} came back"
                    turns.append((seq, t["content"]))
            since = page[-1]["seq"] + 1
        assert [s for s, _ in turns] == list(range(1, len(turns) + 1)), f"{session}: sequence gap"
        have = dict(turns)
        lost = [seq for seq, content in expected if have.get(seq) != content]
        assert not lost, f"{session}: {len(lost)} durable turns lost or changed, first seqs {lost[:5]}"
        batches = {}
        for seq, content in turns:
            batch = content.split("/", 1)[0]
            assert batch in attempted, f"{session}: turn {seq} was never written"
            assert batch.startswith(f"{session}."), f"{session}: turn {seq} belongs to {batch}"
            batches.setdefault(batch, []).append((seq, content))
        # Each batch is back whole, contiguous, and with its turns in the order written.
        for batch, got in batches.items():
            seqs = [seq for seq, _ in got]
            assert seqs == list(range(seqs[0], seqs[0] + len(got))), f"{session}: batch {batch} has gaps {seqs}"
            assert [c for _, c in got] == attempted[batch], f"{session}: batch {batch} differs at {seqs}"
        missing = sorted(b for b in committed if b.startswith(f"{session}.") and b not in batches)
        assert not missing, f"{session}: committed batches without receipts are gone: {missing[:3]}"
        # Reopen syncs what recovery keeps, so the next cut must keep it too.
        durable[session] = turns


def verify(args, rig):
    done = subprocess.run([args.bin, "verify", "--data-dir", f"{rig.root}/d", "--scratch",
                           f"{args.work}/scratch"], capture_output=True, text=True)
    assert done.returncode == 0, f"verify failed: {done.stderr.strip()} {done.stdout.strip()}"


def purge_round(args, rig, rng, durable, forgotten, lsns):
    """Forgets 1 to 4 durable turns of 1 session, then cuts power during a purge."""
    session = rng.choice([s for s, turns in durable.items() if turns])
    seqs = {seq for seq, _ in rng.sample(durable[session], min(4, len(durable[session])))}
    rig.forget(sorted(lsns[(session, seq)] for seq in seqs))
    forgotten[session] |= seqs
    cut = rig.purge(rng)
    verify(args, rig)
    return cut


def finish_purge(args, rig, attempted, durable, committed, forgotten, lsns):
    """Finishes the purge with no cut. No forgotten content is left in any file, and every
    placeholder says purged."""
    rig.purge(None, finish=True)
    # Turns of 256 bytes or more are deflated, so only shorter ones are stored as written.
    gone = [content for s, turns in durable.items() for seq, content in turns
            if seq in forgotten[s] and len(content.encode()) < 256]
    for name in os.listdir(f"{rig.root}/d"):
        with open(f"{rig.root}/d/{name}", "rb") as f:
            body = f.read()
        left = [c[:24] for c in gone if c.encode() in body]
        assert not left, f"{name} still holds forgotten turns: {left[:3]}"
    verify(args, rig)
    rig.start()
    check(rig.client(), attempted, durable, committed, forgotten, lsns, purged=True)
    rig.stop()
    print(f"purge finished: {len(gone)} plain forgotten turns erased from every file", flush=True)


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--lazyfs", required=True)
    p.add_argument("--bin", default="target/release/atticdb")
    p.add_argument("--work", default="target/power-loss")
    p.add_argument("--rounds", type=int, default=int(os.environ.get("ATTICDB_CRASH_ROUNDS") or 20))
    p.add_argument("--seed", type=int, default=int(os.environ.get("ATTICDB_CRASH_SEED") or time.time_ns() % 2**32))
    args = p.parse_args()
    if args.rounds < 1:
        p.error("--rounds must be at least 1")
    args.lazyfs, args.bin, args.work = map(os.path.abspath, (args.lazyfs, args.bin, args.work))
    rng, rig = random.Random(args.seed), Rig(args)
    attempted, durable, committed, cuts = {}, {f"w{i}": [] for i in range(WRITERS)}, set(), []
    forgotten, lsns = {s: set() for s in durable}, {}
    print(f"seed={args.seed} rounds={args.rounds}", flush=True)
    try:
        for round_ in range(args.rounds + 1):
            rig.start()
            check(rig.client(), attempted, durable, committed, forgotten, lsns)
            if round_ == args.rounds:
                if any(forgotten.values()):
                    finish_purge(args, rig, attempted, durable, committed, forgotten, lsns)
                break
            if round_ > 0 and rng.random() < 0.25 and any(durable.values()):
                cuts.append(purge_round(args, rig, rng, durable, forgotten, lsns))
                print(f"round {round_}: purge cut {cuts[-1]}, forgotten "
                      f"{sum(map(len, forgotten.values()))}", flush=True)
                continue
            stop, acked, errors, crashes = threading.Event(), {s: [] for s in durable}, [], []
            threads = [threading.Thread(target=write, args=(rig.client(), random.Random(rng.getrandbits(64)), s,
                                                            stop, attempted, acked[s], committed, errors, crashes))
                       for s in durable]
            for t in threads:
                t.start()
            time.sleep(rng.uniform(0.2, 1.5))
            cuts.append(rig.cut(rng))
            stop.set()
            for t in threads:
                t.join()
            assert not crashes, f"writer thread failed: {crashes[0]}"
            # A round without acks proves nothing, so it fails.
            assert any(acked.values()), f"no write acknowledged: {errors[:1]} " \
                f"{open(f'{args.work}/serve.log').read()[-600:]}"
            for s, turns in acked.items():
                durable[s] = sorted(set(durable[s]) | set(turns))
            verify(args, rig)
            print(f"round {round_}: cut {cuts[-1]}, acked {sum(map(len, acked.values()))}, "
                  f"durable {sum(map(len, durable.values()))}", flush=True)
    except AssertionError as error:
        sys.exit(f"FAILED seed={args.seed} round={len(cuts)} last cut={cuts[-1:]}: {error}")
    finally:
        rig.stop()
    fired = sum(c[0] != "random" for c in cuts)
    print(f"passed seed={args.seed}: {len(cuts)} power cuts, {fired} at a chosen syscall")


if __name__ == "__main__":
    main()
