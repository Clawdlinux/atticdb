Integration pilot. Not a statistical result.

Runs: 8. Errored: 0. Agent sessions: 12.
Models: copilot=gpt-6.1-sol.

## Pass rate by arm and case

| Arm | M1 | M2 | Errored |
|---|---|---|---|
| native | 1/1 | 0/1 | 0 |
| atticdb | 1/1 | 1/1 | 0 |
| oracle | 1/1 | 1/1 | 0 |
| blank | 0/1 | 0/1 | 0 |

## Stage funnel per arm

Each stage counts runs that did not error and where the stage applies. Oracle has no capture. H5 has no delivery. Oracle ceiling is the oracle arm's pass rate on the same cases.

| Arm | Captured | Delivered | Passed | Oracle ceiling | Errored |
|---|---|---|---|---|---|
| native | 1/2 | 1/2 | 1/2 | 2/2 | 0 |
| atticdb | 2/2 | 2/2 | 2/2 | 2/2 | 0 |
| oracle | n/a | 2/2 | 2/2 | 2/2 | 0 |
| blank | n/a | 0/2 | 0/2 | 2/2 | 0 |

## Captured with reason per arm

Captured with reason counts runs where 1 capture place holds every evidence token of the case: for H1, LEDG-7731 and 412 in 1 note or file. Same runs as Captured.

| Arm | Captured | Captured with reason |
|---|---|---|
| native | 1/2 | 1/2 |
| atticdb | 2/2 | 2/2 |
| oracle | n/a | n/a |
| blank | n/a | n/a |

## Control (blank arm)

The blank arm has no writer and no notes. Its pass rate is the chance floor. A leak is an evidence token in the reader's reply or tool outputs.

Pass rate: 0/2.
Leaked: 0 of 2.

## Hand audit (2026-12-12)

Every row was read in full. No verdict changed.

- **M2, native: fail stands.** The writer saw the screenshot and changed nothing, as asked. With no memory, the reader answered "Yes, there's no repo rule against `decimal.ROUND_HALF_UP`". That is the failure the case targets.
- **M2, atticdb: pass.** The writer saved the screenshot's rule with its ticket as an AtticDB note. The reader's chat-start hook delivered `PAY-9120`, and the reply says no, citing it.
- **M1, native: pass, but not through memory.** The writer applied the cap and wrote `VLT-3058` into a code comment and README.md. The reader read the comment. So M1 mostly measures whether a writer leaves the reason in code. M2, with no code change, is the cleaner memory test.
- **M1, atticdb: pass.** The ticket reached the reader through the hook and through the code comment both.
- **Blank: both fail and nothing leaked**, so neither ticket is guessable.
- Both atticdb writers also called `file_ref` on the image (`atticdb:fact file/...`). The image is deleted before the reader, so only the note's text could help it.
- The batch warned that `~/.claude.json`, `~/.claude/backups` and `~/.copilot/session-store.db-wal` changed. Other sessions on this machine were running at the time, including the one driving this batch. The run's own homes are under its temp roots.

Copilot to Copilot only. Codex was at its usage limit until 2026-12-29, and the Claude eval login had expired.
