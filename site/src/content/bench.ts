export type Disk = "nvme" | "premium-v2";
export type BenchRow = { disk: Disk; writers: number; acksPerSec: number; p50us: number };

// The 200-edit test: research/results/2026-12-05-team-memory.md, 8 agents, jittered schedule.
export const EDIT_TEST = { agents: 8, edits: 200, notes: 4, runs: 5, lost: 0, refused: 304 };

// AtticDB's closed-loop medians from bench/H2H.md. The home tape runs at these speeds.
export const BENCH_ROWS: BenchRow[] = [
  { disk: "premium-v2", writers: 1, acksPerSec: 1167, p50us: 817 },
  { disk: "premium-v2", writers: 4, acksPerSec: 2619, p50us: 1473 },
  { disk: "premium-v2", writers: 16, acksPerSec: 9328, p50us: 1618 },
  { disk: "nvme", writers: 1, acksPerSec: 9799, p50us: 94 },
  { disk: "nvme", writers: 4, acksPerSec: 24516, p50us: 146 },
  { disk: "nvme", writers: 16, acksPerSec: 48611, p50us: 305 },
];

export function ackFor(disk: Disk, writers: 1 | 4 | 16): { p50us: number; acksPerSec: number } {
  const row = BENCH_ROWS.find((row) => row.disk === disk && row.writers === writers);
  if (!row) throw new Error("Missing closed-loop benchmark row.");
  return { p50us: row.p50us, acksPerSec: row.acksPerSec };
}
