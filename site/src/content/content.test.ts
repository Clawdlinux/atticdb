import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { BOOKING_URL, waitlistUrl } from "@/lib/site";
import * as bench from "./bench";
import * as pricing from "./pricing";
import * as faq from "./faq";
import * as hero from "./hero";

const { ackFor, BENCH_ROWS } = bench;
const { PLANS, PLAN_FEATURES } = pricing;
const { PRICING_FAQ } = faq;

describe("benchmark content", () => {
  it("returns the published AtticDB closed-loop ack values", () => {
    expect(ackFor("nvme", 1)).toEqual({ p50us: 94, acksPerSec: 9799 });
    expect(ackFor("premium-v2", 1)).toEqual({ p50us: 817, acksPerSec: 1167 });
    expect(ackFor("premium-v2", 16).acksPerSec).toBe(9328);
  });

  it("copies AtticDB's 6 closed-loop rows from H2H.md", () => {
    const rows = [];
    let disk = "";
    let closed = false;
    for (const line of readFileSync("../bench/H2H.md", "utf8").split("\n")) {
      if (line === "## Premium SSD v2") [disk, closed] = ["premium-v2", true];
      if (line === "## Local NVMe") [disk, closed] = ["nvme", true];
      if (line === "Agent-shaped:") closed = false;
      if (!closed || !/^\| \d[^|]*\| atticdb \|/.test(line)) continue;
      const [writers, , acks, p50] = line.split("|").slice(1, -1).map((cell) => cell.trim().replaceAll(",", ""));
      rows.push({ disk, writers: Number(writers), acksPerSec: Number(acks), p50us: Number(p50) });
    }
    expect(rows).toHaveLength(6);
    expect(BENCH_ROWS).toEqual(rows);
  });
});

describe("pricing content", () => {
  it("uses the planned prices, availability, and destination URLs", () => {
    expect(PLANS.map((plan) => plan.price)).toEqual(["$0", "$15", "$29", "$500"]);
    expect(PLANS.map((plan) => plan.status)).toEqual(["Available", "Planned", "Planned", "Available"]);
    expect(PLANS.find((plan) => plan.id === "pro")?.cta.href).toBe(waitlistUrl("pro"));
    expect(PLANS.find((plan) => plan.id === "team")?.cta.href).toBe(waitlistUrl("team"));
    expect(PLANS.find((plan) => plan.id === "vpc")?.cta.href).toBe(BOOKING_URL);
    expect(PLANS.find((plan) => plan.id === "local")?.cta).toEqual({ label: "Install AtticDB" });
  });

  it("covers each plan in the full feature table", () => {
    expect(PLAN_FEATURES).toHaveLength(15);
    expect(PLAN_FEATURES[0]).toEqual({
      feature: "Status",
      values: { local: "Available", pro: "Planned", team: "Planned", vpc: "Available" },
    });
    for (const row of PLAN_FEATURES) {
      expect(Object.keys(row.values).sort()).toEqual(["local", "pro", "team", "vpc"]);
      for (const value of Object.values(row.values)) {
        expect(value).not.toMatch(/Not (specified|announced)/);
      }
    }
  });

  it("does not describe Team social sign-in as SSO", () => {
    expect(PLAN_FEATURES.find((row) => row.feature === "SSO")?.values.team).toBe("Not included");
    expect(PLAN_FEATURES.find((row) => row.feature === "GitHub and Google sign-in")?.values.team).toBe("Planned");
  });
});

describe("FAQ content", () => {
  it("provides 4 pricing answers", () => {
    expect(PRICING_FAQ).toHaveLength(4);
    expect(PRICING_FAQ.map((item) => item.a)).toEqual([
      "The bytes of your turns, facts and fact history on disk. Forgotten records stop counting after compaction.",
      "That's the plan. Same API and MCP tools, so your agents won't notice. The import tool ships with cloud.",
      "Planned: $1 per extra GB per month. Nothing is deleted and writes never stop for billing.",
      "Team opens first. We'll host your store and set it up for you. Pro for 1 person comes later. Join the waitlist and we'll email you.",
    ]);
  });

  it("has no em dashes in any content module string", () => {
    for (const content of [bench, pricing, faq, hero]) {
      expect(JSON.stringify(content)).not.toContain("\u2014");
    }
  });
});
