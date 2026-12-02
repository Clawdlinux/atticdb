# Head-to-head: durable appends

Local NVMe: run on 2026-11-30 at AtticDB `f025efe`. Premium SSD v2: run on 2026-10-24 at `02b43e5`, not rerun, since that disk no longer exists. Raw rows: [h2h-nvme.tsv](h2h-nvme.tsv), [h2h-premium-v2.tsv](h2h-premium-v2.tsv), and the agent-shaped `h2h-*-think5.tsv` and `h2h-*-think50.tsv`. Runbook: [h2h.sh](h2h.sh). Changes against 2026-10-24 are in [Since 2026-10-24](#since-2026-10-24).

The NVMe tables predate #286, which fixed an append throughput regression from #271. Closed-loop NVMe on main after the fix, run on 2026-12-02 at `ffd43be`, is in [Regression](#regression).

![Durable acks per second and p99 latency, by disk and writer count](h2h.svg)

Redraw with `python3 bench/h2h_chart.py`. The chart shows the closed-loop runs.

## The question

How fast can each system acknowledge a write that survives power loss? Every client has 1 request in flight, and every system acks only after `fsync`.

2 loads:
- **Closed loop.** Each writer sends its next append as soon as the last one is acked. This finds the ceiling.
- **Agent-shaped.** Agents call a model between writes. Each writer sleeps a uniform 0 to 2x the think time before every append. The sleep is seeded by the writer's index, so every system sees the same arrivals.

## Running it on the VM

Start the bench VM only through [vm.sh](vm.sh), with a budget in USD:

```sh
bench/vm.sh plan 1.50    # prints the time cap, changes nothing
bench/vm.sh start 1.50   # Azure deallocates it when the budget runs out
bench/vm.sh stop         # stop early
```

The budget becomes a time cap at the VM's hourly price. Azure's auto-shutdown deallocates the VM at the cap, even if your machine is off. A local watchdog does the same.
A cap over $10 is refused unless `ZDB_MAX_USD` is raised. The resource group also has a monthly cost budget with email alerts.

## Setup

- Azure Standard_L8s_v3 (8 vCPU, Xeon Platinum 8370C), Ubuntu 24.04.5, Linux 7.0.0-1017-azure, ext4.
- Local NVMe: the VM's 1.92 TB NVMe Direct Disk, `/dev/nvme0n1`. It's wiped on deallocate, so each session formats it with `mkfs.ext4 -E lazy_itable_init=0,lazy_journal_init=0` and mounts it `rw,relatime`.
- Premium SSD v2: a managed disk with 128 GiB, 3,000 IOPS, 125 MB/s and host caching off. Its tables are from 2026-10-24. The disk was deleted after that run.
- Closed loop: 5,000 appends of 256 bytes per writer, at 1, 4 and 16 writers.
- Agent-shaped: 1,000 appends per writer at 64 writers with 5 ms think. 100 per writer at 256 writers with 50 ms think.
- 7 reps, interleaved. Each rep runs all 5 systems, in a new random order, before the next rep starts. Every run gets a fresh data directory.
- Slow mode ([#48](https://github.com/Clawdlinux/atticdb/issues/48)): `h2h.sh` reruns a run under 0.7 of its median acks/s, up to 2 times. The TSVs keep each excluded run as a `# slow` line. On 2026-11-30 it excluded 4 of 105 closed-loop runs and none of the 70 agent-shaped runs. Every slow run's last rerun was fast. The 2026-10-24 run had no such check.
- Tables show medians over the 7 reps. "p99 range" is the lowest to the highest p99 across them.
- Docker and the [monitoring](monitoring/README.md) stack were stopped.
- AtticDB is built with `cargo build --release --locked`, Rust 1.99.1, and runs the config `atticdb init` writes. At `f025efe` that means turn compression `auto`, which compresses new turns. `02b43e5` had no turn compression.

| System | Version | Durability setting | Workload | Client |
|---|---|---|---|---|
| AtticDB | `f025efe` (NVMe), `02b43e5` (Premium SSD v2) | Always: group commit, ack after `fdatasync` | `POST /v1/append`, 1 session per writer | [h2h_paced.py](h2h_paced.py), HTTP over the Unix socket |
| Redis | 8.10.2 | `appendonly yes`, `appendfsync always` | `RPUSH`, 1 key per writer | [h2h_paced.py](h2h_paced.py), RESP over the Unix socket |
| Valkey | 9.1.2 | Same | Same | Same |
| DiceDB | 1.0.0 (Valkey 8.0.6 fork) | Same | Same | Same |
| SQLite | 3.45.1 | WAL, `synchronous=FULL`, 1 row per transaction | `INSERT` | [h2h_sqlite.py](h2h_sqlite.py), in process, 1 process and 1 connection per writer |

Dragonfly is not timed. It has no append-only file, so it cannot acknowledge a write after `fsync` ([docs](https://www.dragonflydb.io/docs/managing-dragonfly/aof)).

`h2h_paced.py` runs 1 process and 1 raw socket per writer. It speaks RESP to the Redis family and HTTP to AtticDB. So every server gets the same client. AtticDB's requests cost it slightly more, JSON and an HTTP head against 1 RESP line. Think 0 is the closed loop.

## Premium SSD v2

From 2026-10-24, AtticDB `02b43e5`. Not rerun.

| Writers | System | Acks/s | p50 µs | p99 µs | p99 range µs | p99.9 µs | max µs |
|---|---|---|---|---|---|---|---|
| 1 | atticdb | 1,167 | 817 | 1,514 | 1,509 to 1,636 | 2,097 | 2,590 |
| 1 | redis | 466 | 2,136 | 3,231 | 3,079 to 3,253 | 4,246 | 11,650 |
| 1 | valkey | 472 | 2,131 | 3,214 | 3,057 to 3,278 | 4,215 | 8,883 |
| 1 | dicedb | 473 | 2,128 | 3,204 | 3,133 to 3,250 | 4,222 | 7,982 |
| 1 | sqlite | 1,143 | 735 | 2,365 | 2,253 to 2,479 | 3,029 | 4,763 |
| 4 | atticdb | 2,619 | 1,473 | 2,366 | 2,246 to 2,404 | 2,875 | 4,026 |
| 4 | redis | 1,022 | 3,972 | 5,568 | 5,436 to 5,646 | 6,945 | 13,518 |
| 4 | valkey | 936 | 4,255 | 5,622 | 5,467 to 5,738 | 7,943 | 15,345 |
| 4 | dicedb | 932 | 4,273 | 5,691 | 5,418 to 5,810 | 8,424 | 16,121 |
| 4 | sqlite | 1,342 | 704 | 1,960 | 1,807 to 1,993 | 2,716 | 9,944,485 |
| 16 | atticdb | 9,328 | 1,618 | 2,734 | 2,394 to 2,937 | 3,323 | 4,173 |
| 16 | redis | 5,151 | 3,292 | 5,195 | 5,016 to 5,582 | 7,465 | 16,279 |
| 16 | valkey | 5,096 | 3,185 | 5,161 | 5,038 to 5,634 | 6,327 | 25,764 |
| 16 | dicedb | 5,086 | 3,513 | 5,063 | 4,988 to 5,785 | 6,072 | 11,252 |
| 16 | sqlite | 1,421 | 704 | 1,696 | 1,639 to 1,839 | 3,098 | 46,787,988 |

Agent-shaped:

| Load | System | Acks/s | p50 µs | p99 µs | p99 range µs | p99.9 µs | max µs |
|---|---|---|---|---|---|---|---|
| 64 writers, 5 ms | atticdb | 9,664 | 1,286 | 2,246 | 2,194 to 2,380 | 2,764 | 6,213 |
| 64 writers, 5 ms | redis | 7,779 | 2,916 | 4,693 | 4,526 to 5,059 | 6,545 | 13,334 |
| 64 writers, 5 ms | valkey | 7,796 | 2,901 | 4,597 | 4,442 to 5,139 | 6,992 | 11,483 |
| 64 writers, 5 ms | dicedb | 7,840 | 2,807 | 4,592 | 4,424 to 4,968 | 6,998 | 11,928 |
| 64 writers, 5 ms | sqlite | 1,105 | 3,860 | 830,031 | 829,880 to 830,422 | 1,730,934 | 3,731,498 |
| 256 writers, 50 ms | atticdb | 4,270 | 1,284 | 2,259 | 2,184 to 2,392 | 2,827 | 5,302 |
| 256 writers, 50 ms | redis | 4,151 | 3,070 | 4,955 | 4,700 to 5,433 | 12,560 | 33,249 |
| 256 writers, 50 ms | valkey | 4,154 | 3,072 | 4,860 | 4,694 to 9,744 | 8,071 | 28,153 |
| 256 writers, 50 ms | dicedb | 4,149 | 3,065 | 4,985 | 4,590 to 5,365 | 9,384 | 27,769 |
| 256 writers, 50 ms | sqlite | 1,038 | 9,405 | 2,130,899 | 1,830,926 to 2,131,252 | 3,732,598 | 6,534,968 |

AtticDB beats Redis, Valkey and DiceDB in every cell on this disk. It acks 1.8x to 2.8x as many writes in closed loop. In every run its worst p99 rep beats their best rep. Under agent load its p50 is 1.3 ms against 2.8 to 3.1 ms. In closed loop SQLite has a lower p50 at every writer count. Its p99 and p99.9 are lower at 4 and 16 writers.

## Local NVMe

From 2026-11-30, AtticDB `f025efe`. These tables predate #286. Against main now, AtticDB's 16-writer acks/s here is 5% low and its p99 1.8x high. See [Regression](#regression).

| Writers | System | Acks/s | p50 µs | p99 µs | p99 range µs | p99.9 µs | max µs |
|---|---|---|---|---|---|---|---|
| 1 | atticdb | 8,596 | 107 | 140 | 127 to 154 | 169 | 414 |
| 1 | redis | 8,627 | 108 | 169 | 161 to 180 | 205 | 362 |
| 1 | valkey | 8,556 | 109 | 172 | 164 to 183 | 208 | 329 |
| 1 | dicedb | 8,614 | 108 | 172 | 161 to 185 | 212 | 337 |
| 1 | sqlite | 19,414 | 32 | 156 | 154 to 171 | 419 | 768 |
| 4 | atticdb | 21,232 | 170 | 240 | 237 to 245 | 278 | 2,296 |
| 4 | redis | 17,247 | 224 | 309 | 287 to 326 | 353 | 460 |
| 4 | valkey | 18,215 | 212 | 295 | 277 to 322 | 334 | 440 |
| 4 | dicedb | 16,770 | 229 | 313 | 307 to 321 | 367 | 530 |
| 4 | sqlite | 22,116 | 32 | 137 | 136 to 152 | 631 | 729,708 |
| 16 | atticdb | 40,190 | 349 | 1,027 | 990 to 1,046 | 1,349 | 2,962 |
| 16 | redis | 43,464 | 305 | 564 | 540 to 1,429 | 614 | 991 |
| 16 | valkey | 43,577 | 306 | 566 | 548 to 1,431 | 614 | 954 |
| 16 | dicedb | 45,058 | 296 | 539 | 529 to 565 | 601 | 881 |
| 16 | sqlite | 24,685 | 32 | 125 | 123 to 131 | 688 | 2,931,747 |

Agent-shaped:

| Load | System | Acks/s | p50 µs | p99 µs | p99 range µs | p99.9 µs | max µs |
|---|---|---|---|---|---|---|---|
| 64 writers, 5 ms | atticdb | 11,593 | 187 | 344 | 319 to 520 | 939 | 4,181 |
| 64 writers, 5 ms | redis | 11,651 | 183 | 366 | 329 to 494 | 941 | 6,294 |
| 64 writers, 5 ms | valkey | 11,648 | 184 | 348 | 331 to 509 | 531 | 7,619 |
| 64 writers, 5 ms | dicedb | 11,659 | 183 | 338 | 330 to 491 | 498 | 5,457 |
| 64 writers, 5 ms | sqlite | 8,507 | 57 | 33,381 | 33,371 to 33,388 | 79,123 | 529,140 |
| 256 writers, 50 ms | atticdb | 4,348 | 181 | 294 | 289 to 665 | 638 | 10,484 |
| 256 writers, 50 ms | redis | 4,353 | 143 | 302 | 293 to 633 | 2,285 | 6,525 |
| 256 writers, 50 ms | valkey | 4,353 | 145 | 302 | 295 to 1,284 | 1,486 | 6,543 |
| 256 writers, 50 ms | dicedb | 4,353 | 143 | 442 | 293 to 1,322 | 2,837 | 8,609 |
| 256 writers, 50 ms | sqlite | 4,285 | 68 | 18,361 | 18,358 to 18,479 | 103,662 | 329,066 |

In closed loop AtticDB beats Redis, Valkey and DiceDB at 1 and 4 writers. At 1 writer acks/s tie: 8,596 against 8,556 to 8,627. Its p99 is lower: 140 µs against 169 to 172. At 4 writers it acks 21,232/s against 16,770 to 18,215. Its p99 is 240 µs against 295 to 313.

At 16 writers it loses on every column. It acks 40,190/s against 43,464 to 45,058. Its p99 is 1,027 µs against 539 to 566, and its p99.9 and max are the worst of the 4 servers. On 2026-10-24 it led on acks/s and p99 here. Most of the drop is 1 commit, see [Since 2026-10-24](#since-2026-10-24).

Under agent load the think time sets acks/s, so all 4 servers tie. AtticDB's p50 is now the highest of the 4: 187 µs at 64 writers against 183 to 184, and 181 at 256 against 143 to 145. At 64 writers its p99 is 344 µs against 338 to 366, and the ranges overlap. Valkey and DiceDB have a lower p99.9 there: 531 and 498 against 939. AtticDB's max is the best: 4,181 µs against 5,457 to 7,619. At 256 writers AtticDB has the lowest median p99, 294 µs against 302 to 442, and the lowest p99.9, 638 against 1,486 to 2,837. Its max there is the worst: 10,484 µs against 6,525 to 8,609.

## Since 2026-10-24

Local NVMe only. A cell is better or worse when the 2026-11-30 median falls outside the 2026-10-24 range across its 7 reps, in that direction. Otherwise it's within noise. Each cell shows the median and the range. The 2026-10-24 ranges include that run's slow-mode reps, so its 1-writer ranges are wide.

| Load | System | Acks/s 10-24 | Acks/s 11-30 | Acks/s | p99 µs 10-24 | p99 µs 11-30 | p99 |
|---|---|---|---|---|---|---|---|
| 1 | atticdb | 9,799 (4,404 to 10,639) | 8,596 (8,463 to 8,832) | noise | 128 (113 to 320) | 140 (127 to 154) | noise |
| 1 | redis | 8,110 (1,928 to 8,782) | 8,627 (8,525 to 8,815) | noise | 184 (171 to 708) | 169 (161 to 180) | better |
| 1 | valkey | 8,434 (5,512 to 8,771) | 8,556 (8,117 to 8,766) | noise | 172 (166 to 602) | 172 (164 to 183) | noise |
| 1 | dicedb | 8,436 (7,990 to 8,808) | 8,614 (7,824 to 8,827) | noise | 179 (166 to 186) | 172 (161 to 185) | noise |
| 1 | sqlite | 19,410 (18,616 to 19,916) | 19,414 (18,583 to 19,594) | noise | 157 (152 to 170) | 156 (154 to 171) | noise |
| 4 | atticdb | 24,516 (24,253 to 24,742) | 21,232 (20,951 to 21,626) | worse | 214 (213 to 218) | 240 (237 to 245) | worse |
| 4 | redis | 17,504 (16,774 to 18,230) | 17,247 (16,459 to 18,684) | noise | 304 (296 to 317) | 309 (287 to 326) | noise |
| 4 | valkey | 18,444 (16,390 to 18,948) | 18,215 (16,585 to 18,898) | noise | 298 (286 to 324) | 295 (277 to 322) | noise |
| 4 | dicedb | 18,149 (16,343 to 18,453) | 16,770 (16,520 to 17,072) | noise | 310 (298 to 327) | 313 (307 to 321) | noise |
| 4 | sqlite | 22,162 (21,327 to 23,252) | 22,116 (22,084 to 22,656) | noise | 143 (138 to 160) | 137 (136 to 152) | better |
| 16 | atticdb | 48,611 (47,567 to 48,829) | 40,190 (39,667 to 40,461) | worse | 502 (493 to 519) | 1,027 (990 to 1,046) | worse |
| 16 | redis | 44,572 (43,352 to 44,804) | 43,464 (34,374 to 45,104) | noise | 549 (543 to 564) | 564 (540 to 1,429) | noise |
| 16 | valkey | 42,928 (42,396 to 44,298) | 43,577 (33,679 to 44,276) | noise | 573 (546 to 580) | 566 (548 to 1,431) | noise |
| 16 | dicedb | 44,693 (43,284 to 45,007) | 45,058 (42,921 to 45,632) | better | 547 (537 to 572) | 539 (529 to 565) | noise |
| 16 | sqlite | 24,936 (23,963 to 25,861) | 24,685 (23,457 to 25,501) | noise | 124 (123 to 128) | 125 (123 to 131) | noise |

Agent-shaped:

| Load | System | Acks/s 10-24 | Acks/s 11-30 | Acks/s | p99 µs 10-24 | p99 µs 11-30 | p99 |
|---|---|---|---|---|---|---|---|
| 64 writers, 5 ms | atticdb | 11,687 (11,676 to 11,707) | 11,593 (11,579 to 11,604) | worse | 416 (273 to 521) | 344 (319 to 520) | noise |
| 64 writers, 5 ms | redis | 11,648 (11,639 to 11,657) | 11,651 (11,642 to 11,658) | noise | 382 (336 to 567) | 366 (329 to 494) | noise |
| 64 writers, 5 ms | valkey | 11,641 (11,620 to 11,660) | 11,648 (11,636 to 11,662) | noise | 506 (341 to 564) | 348 (331 to 509) | noise |
| 64 writers, 5 ms | dicedb | 11,644 (11,633 to 11,660) | 11,659 (11,646 to 11,670) | noise | 504 (334 to 547) | 338 (330 to 491) | noise |
| 64 writers, 5 ms | sqlite | 8,531 (8,388 to 8,689) | 8,507 (7,990 to 8,643) | noise | 33,381 (33,367 to 33,414) | 33,381 (33,371 to 33,388) | noise |
| 256 writers, 50 ms | atticdb | 4,351 (4,347 to 4,353) | 4,348 (4,346 to 4,349) | noise | 558 (225 to 636) | 294 (289 to 665) | noise |
| 256 writers, 50 ms | redis | 4,351 (4,350 to 4,353) | 4,353 (4,351 to 4,354) | noise | 612 (292 to 752) | 302 (293 to 633) | noise |
| 256 writers, 50 ms | valkey | 4,352 (4,313 to 4,353) | 4,353 (4,340 to 4,353) | noise | 496 (293 to 1,318) | 302 (295 to 1,284) | noise |
| 256 writers, 50 ms | dicedb | 4,352 (4,348 to 4,354) | 4,353 (4,320 to 4,353) | noise | 348 (289 to 1,078) | 442 (293 to 1,322) | noise |
| 256 writers, 50 ms | sqlite | 4,242 (4,234 to 4,315) | 4,285 (4,275 to 4,323) | noise | 18,489 (18,354 to 18,732) | 18,361 (18,358 to 18,479) | noise |

What moved:
- Redis, Valkey, DiceDB and SQLite stay within noise in all but 3 cells, and those 3 got better. So the 2 runs are comparable.
- AtticDB got worse at 4 and 16 writers in closed loop. At 16 writers acks/s fell from 48,611 to 40,190 and p99 rose from 502 to 1,027 µs.
- Most of it is `4ab6fca` (#271). It made the in-flight `Budget` first come, first served, with a `notify_all` on every take. Every append takes a slot in `PARSERS`, a budget of 2 JSON parses. A bisect on the VM, 32 writers with 8,000 appends each:
  - `8382317`, the commit before: 51,917 acks/s, 10.3 requests per sync group.
  - `4ab6fca`: 6,539 acks/s, 1.1 requests per group. `f025efe` gets 6,421 to 6,820.
  - At 16 writers, `8382317` against `f025efe`, 2 fast reps each: 43,423 and 43,729 against 40,668 and 40,440 acks/s. p99 553 and 546 against 932 and 974 µs.
  - A cpu-clock profile of `f025efe` at 32 writers spends 53% in the kernel's wakeup path (`_raw_spin_unlock_irqrestore`, `finish_task_switch`). #286 confirmed the mechanism and fixed it. See [Regression](#regression).
- Turn compression is new since 2026-10-24 and on by default. With it off, 16 writers ack 45,527 to 46,281/s against 39,891 to 40,473 with it on, 3 reps each. p99 stays about 950 to 1,050 µs either way. Turning the word index off gains about 4%.
- AtticDB's 64-writer acks/s counts as worse by the rule, but it moved 0.8%: 11,687 to 11,593. Think time sets that number.
- Under agent load AtticDB's p50 rose: 148 to 187 µs at 64 writers, and 138 to 181 at 256. Its p99 medians fell, 416 to 344 and 558 to 294, but stay inside the old ranges.

## Regression

AtticDB's durable appends on NVMe regressed after #271, and #286 fixed most of it. The 2026-11-30 run above found it. At 16 writers AtticDB fell from 48,611 to 40,190 acks/s, and p99 rose from 502 to 1,027 µs. At 32 writers it fell to about 6,500 acks/s. `8382317`, the commit before #271, got 51,917 there.

Cause. `4ab6fca` (#271) made `http::Budget` first come, first served. Every take got a ticket, and every take and free called `notify_all`. Every append takes a `PARSERS` slot, a budget of 2. So each free woke every waiting connection thread, and only the oldest could go. A free slot then sat idle until that thread got a CPU. Sync groups shrank: 32 writers went from 10.3 requests per group to 1.1.

Fix. `ffd43be` (#286, D127) makes the parse slots a counting semaphore with no queue. A free slot goes to whichever taker runs first, and a free wakes 1 waiter. The send budget stays first come, first served, but wakes only the oldest waiter.

### Rerun, 2026-12-02

Same VM and setup as above. Closed loop, 5,000 appends of 256 bytes per writer, a fresh data directory per run, Docker and monitoring stopped. Main at `ffd43be`, AtticDB and Redis at 16, 32 and 64 writers, 5 interleaved reps: [h2h-nvme-fix.tsv](h2h-nvme-fix.tsv). A same-day control at `d59bc03`, main just before #286, AtticDB at 16 and 32 writers, 3 reps: [h2h-nvme-pre-fix.tsv](h2h-nvme-pre-fix.tsv). Slow mode excluded 1 of 30 runs in the first (Redis, 16 writers, rep 1) and none in the control.

Medians, with the range across reps. Requests per sync group come from `/metrics`.

| Writers | Build | Runs | Acks/s | p99 µs | Requests per group |
|---|---|---|---|---|---|
| 16 | `f025efe`, before #286 | 2026-11-30, 7 reps | 40,190 (39,667 to 40,461) | 1,027 (990 to 1,046) | 4.0 to 4.1 |
| 16 | `d59bc03`, before #286 | 3 reps | 39,422 (39,060 to 39,578) | 1,031 (973 to 1,052) | 4.0 to 4.1 |
| 16 | `ffd43be`, after #286 | 5 reps | 42,130 (42,013 to 42,511) | 572 (568 to 581) | 4.6 |
| 16 | Redis | 5 reps | 43,716 (41,958 to 44,328) | 558 (547 to 584) | |
| 32 | `f025efe`, before #286 | 2026-11-30, 4 runs, 8,000 per writer | 6,621 (6,547 to 6,820) | 6,318 (6,165 to 6,428) | 1.1 |
| 32 | `d59bc03`, before #286 | 3 reps | 6,565 (6,366 to 6,930) | 6,320 (6,121 to 6,509) | 1.1 to 1.2 |
| 32 | `ffd43be`, after #286 | 5 reps | 50,093 (49,910 to 50,170) | 1,017 (995 to 1,031) | 10.2 to 10.3 |
| 32 | Redis | 5 reps | 60,224 (57,850 to 61,135) | 914 (900 to 957) | |
| 64 | `f025efe`, before #286 | 2026-11-30, 1 run, 8,000 per writer | 2,947 | 26,004 | |
| 64 | `ffd43be`, after #286 | 5 reps | 53,835 (53,451 to 53,950) | 1,932 (1,912 to 2,035) | 23.7 to 24.3 |
| 64 | Redis | 5 reps | 72,328 (71,865 to 76,024) | 1,651 (1,557 to 1,665) | |

What it shows:
- 32 writers: 7.6x the same-day control, 50,093 against 6,565 acks/s. Requests per group are back to 10.2, as before #271. It's within 4% of `8382317`'s 51,917, a single run at 8,000 per writer.
- 64 writers: 53,835 acks/s, against 2,947 before the fix.
- 16 writers: 7% more acks than the control, and p99 fell from 1,031 to 572 µs. `8382317` got 43,423 and 43,729 acks/s and a p99 of 546 and 553 µs on 2026-11-30.
- **16-writer AtticDB is still under 2026-10-24's 48,611 acks/s.** Main gets 42,130.
- The rest of the gap is turn compression. It's new since 2026-10-24 and `auto` in new configs. `02b43e5` had none. An ad hoc A/B on `ffd43be`, 3 interleaved reps each, `"compression": "off"` against the default:

| Writers | Compression | Acks/s | p99 µs | Requests per group |
|---|---|---|---|---|
| 16 | auto | 42,439 (42,369 to 42,440) | 573 (570 to 575) | 4.6 |
| 16 | off | 49,982 (49,754 to 50,199) | 473 (467 to 474) | 5.3 |
| 32 | auto | 50,293 (50,252 to 50,541) | 1,015 (985 to 1,040) | 10.1 to 10.2 |
| 32 | off | 61,088 (60,990 to 61,271) | 798 (797 to 816) | 11.4 to 11.5 |

- With compression off, main beats 48,611 at 16 writers, and Redis's 60,224 at 32.
- With the default config, Redis still leads past 16 writers. Per rep, AtticDB gets 0.96x Redis at 16 writers, 0.83x at 32 and 0.74x at 64. Host CPU was 68% to 83% busy for AtticDB runs and 19% to 32% for Redis, client included. [#52](https://github.com/Clawdlinux/atticdb/issues/52) tracks it.

The full closed-loop matrix on `ffd43be`, all 5 systems at 1, 4 and 16 writers with 7 reps, is in [h2h-nvme-fix-all.tsv](h2h-nvme-fix-all.tsv). Slow mode excluded 3 of 105 runs there. 1 stayed slow after 2 reruns: Valkey at 4 writers, rep 1. #286 didn't move AtticDB at 1 or 4 writers:
- 1 writer: 8,367 acks/s (6,846 to 8,959) against 8,596 on `f025efe`. p99 139 against 140 µs.
- 4 writers: 20,966 (20,887 to 21,225) against 21,232. p99 244 against 240 µs. The drop from 24,516 on 2026-10-24 is still there. We haven't measured its cause. Compression is a candidate.
- 16 writers: 42,487 (42,224 to 42,642), p99 565 µs. Redis, Valkey and DiceDB get 43,904 to 45,172, p99 538 to 557.

## Why

- **1 device round trip, not 2.** An append that grows a file makes `fdatasync` also commit the size change to the ext4 journal. Redis-family AOF grows on every write, so each ack costs about 2 round trips. On Premium SSD v2 their 1-writer p50 is 2.1 ms. AtticDB writes into zero-filled, preallocated segments (D78). SQLite mostly rewrites its WAL in place. Both pay 1 round trip: 0.8 and 0.7 ms.
- **Group commit.** AtticDB syncs once for all queued writers and never waits on a timer (D80). On Premium SSD v2, 16 writers ack 9,328/s. That's 8x its 1-writer rate. The Redis family groups too and grows 11x, from a lower base. But every group still pays 2 round trips, so it tops out at 5,086 to 5,151/s.
- **SQLite serializes writers.** Its writers take 1 lock, and a loser sleeps in the busy handler before it retries. So p50 stays low while throughput barely grows. From 1 to 16 writers it grows 1.3x on NVMe and 1.2x on Premium SSD v2. The max at 16 writers reaches 2.9 s on NVMe and 46.8 s on Premium SSD v2. The percentiles hide it: p99.9 at 16 writers on NVMe is still 688 µs. Under agent load the stalls reach p99. That's 33 ms at 64 writers on NVMe and 2.1 s at 256 writers on Premium SSD v2.
- **SQLite has no socket.** It runs in the writer's process. On NVMe with 1 writer that wins: 19,414 acks/s and a 32 µs p50. AtticDB gets 8,596 and 107 µs, including an HTTP round trip over the Unix socket. SQLite also keeps a lower p50 and p99 than AtticDB at 4 and 16 writers on NVMe. Its p99.9 is lower at 16 too. Under agent load on NVMe its p50 is lower as well: 57 and 68 µs. It acks fewer writes: 24,685/s against 40,190 at 16 writers.
- **Retry keys no longer stall the writer.** Each doubling of the per-tenant retry-key map used to rehash every key under the state lock. That stalled the writer and pushed up AtticDB's p99.9 under agent load. #43 shards the map 64 ways (D81). AtticDB's p99.9 under agent load on NVMe was 786 and 736 µs on 2026-10-24, and is 939 and 638 now. At 256 writers the Redis family gets 1,486 to 2,837 µs. At 64 writers Valkey and DiceDB now beat it: 531 and 498.
- **Thread handoffs.** Each append hops from a connection thread to the writer thread and back. Waking an idle vCPU costs a hypervisor exit. Pinning every server thread to 1 vCPU gives 1 writer a steady 71 µs p50 (D82). It also costs acks at 16 writers, so AtticDB doesn't pin. D82 saw 85 to 222 µs unpinned. On 2026-11-30 AtticDB's 1-writer p50 ranged 103 to 109 µs over 7 reps, after the slow-mode rerun. The excluded run had 243 µs.

## Run-to-run noise

Runs on this VM land in a fast or a slow mode at random. The 4 servers often move together. SQLite, in process, shows no slow reps in the published runs.

On 2026-11-30 `h2h.sh` caught 4 slow runs in 105 closed-loop runs, and none in 70 agent-shaped runs:
- Rep 5 at 1 writer: AtticDB 3,903 and DiceDB 1,871 acks/s, against medians of 8,596 and 8,614.
- Rep 7 at 16 writers: Valkey 16,171, then 17,432 on its first rerun, against a median of 43,577. The second rerun got 33,679.

What we learned about the mode ([#48](https://github.com/Clawdlinux/atticdb/issues/48)):
- Steal time stayed 0 through every phase, by `/proc/stat`.
- Slow runs burn more host CPU per ack. At 1 writer they showed 11% busy at under half the acks. Fast runs showed 5% to 10%. That points at the CPU side, not the disk.
- In short probes before the matrix, the first runs after the VM sat idle were often slow, SQLite included. Later runs in the same batch were fast.
- `perf stat` can't read CPU cycles on this VM: it reports no supported hardware events. So the frequency check #48 asks for can't run here. The cpufreq driver is `intel_cpufreq` with the `schedutil` governor.
- The NVMe has 7 I/O queues, each with its interrupt on 1 vCPU: 0 and 2 to 7. vCPU 1 gets none.

The 2026-10-24 run found the same mode. On NVMe at 256 writers with 50 ms think, reps 1 and 2 were fast for all 4 servers and rep 3 was slow for all 4. A per-append trace of AtticDB then found every stage slower together in slow runs. That included `fdatasync`, which went from 26 to 65 µs.

With 3 reps, the mode a run landed in decided p99. In 8 adjacent pairs at 256 writers with 50 ms think, AtticDB had the lower p99 in 6 ([#47](https://github.com/Clawdlinux/atticdb/issues/47)). So the harness runs 7 reps, interleaved. Per rep on 2026-11-30, AtticDB's 256-writer p99 beat Redis in 5 of 7 reps, Valkey in 6 and DiceDB in 5. At 64 writers it beat Redis in 3, and Valkey and DiceDB in 4.

Agent-shaped p99 medians still move a lot between runs. Read the p99 range next to the median.

The summary also gives each system's throughput as a ratio to Redis within the same rep, `H2H_CONTROL`, with its range across reps. When a slow mode slows every system in the rep by a similar share, the ratio stays put while the absolute numbers move. That doesn't always hold. In the 2026-10-24 client-isolation run, AtticDB's ratio still ranged 0.80 to 0.90 at 128 writers. Read the ratio next to the absolute numbers and its range.

## Client

Every server now gets the same client, `h2h_paced.py`. The 2026-10-23 run didn't. The Redis family got memtier_benchmark: 1 thread, 16 connections. AtticDB got `atticdb load`: 16 Rust threads. With those clients AtticDB had the worst p99 at 16 writers.

This comparison is from 2026-10-24. With 1 client AtticDB's 16-writer NVMe p99 beat Redis, Valkey and DiceDB in 7 of 7 reps. AtticDB got slower too, but the Redis family got slower by more:

| 16 writers, NVMe | Acks/s, 2026-10-23 | Acks/s, 2026-10-24 | p99 µs, 2026-10-23 | p99 µs, 2026-10-24 |
|---|---|---|---|---|
| atticdb | 54,784 | 48,611 | 462 | 502 |
| redis | 52,922 | 44,572 | 407 | 549 |
| valkey | 55,287 | 42,928 | 383 | 573 |
| dicedb | 57,439 | 44,693 | 367 | 547 |

The Python client likely costs more CPU than memtier on the same 8 vCPUs. We haven't measured why the Redis family loses more. The 2 runs are on different days and AtticDB revisions (`d40f048`, `02b43e5`), so treat these deltas as rough.

The client shares the server's vCPUs. On an L16s_v3 we pinned the server to vCPUs 0-7 and moved the client between 0-7 and 8-15 (`H2H_SERVER_CPUS`, `H2H_CLIENT_CPUS`). Its own vCPUs raised AtticDB by 19% and 28% at 64 and 128 writers, and Redis by 24% and 27%. The atticdb-to-Redis ratio stayed at 0.88 at 128 writers. So the shared client lowers every system's absolute numbers, but it doesn't explain AtticDB's gap to Redis. That gap is in the server ([#52](https://github.com/Clawdlinux/atticdb/issues/52)). Details are in [RESULTS.md](RESULTS.md).

## Not covered

PostgreSQL, Ultra Disk, replicated setups, reads, payloads other than 256 bytes, and writes without `fsync`. Past 16 writers on NVMe, AtticDB `f025efe` collapses. #286 fixed that, but Redis still leads there: see [Regression](#regression) and [#52](https://github.com/Clawdlinux/atticdb/issues/52). The 128-writer run is still missing.
