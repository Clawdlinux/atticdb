import type { CSSProperties } from "react";
import EditWall from "@/components/EditWall";
import Reveal from "@/components/Reveal";
import { EDIT_TEST } from "@/content/bench";
import { pageMetadata } from "@/lib/seo";
import { GITHUB_URL } from "@/lib/site";
import styles from "./benchmarks.module.css";

export const metadata = pageMetadata("/benchmarks");

const { agents, edits, notes, runs, lost, refused } = EDIT_TEST;

const SECTIONS = [
  {
    id: "method",
    title: "How the test works",
    items: [
      `${agents} scripted agents start at the same moment. Each makes ${edits / agents} edits to ${notes} shared notes.`,
      "For each edit, an agent reads a note, waits 10 to 30 ms, then writes a new version of what it read.",
      "Each edit names the one it was built on. At the end, we follow those links back to the start.",
      "A saved edit that isn't in that chain counts as lost.",
      `We ran it ${runs} times on 5 December 2026, each time with an empty store, on an Apple M4.`,
      "Runs with 2 and 4 agents also lost 0.",
    ],
  },
  {
    id: "why",
    title: "Why nothing gets lost",
    items: [
      "Agent A and agent B read the same note. A saves first. Now B's version is out of date.",
      "AtticDB refuses B's edit and hands back A's version. B merges the 2 and saves again.",
      "You don't add anything to your prompts. AtticDB checks every save made through its MCP tools.",
    ],
  },
  {
    id: "limits",
    title: "What it doesn't show",
    items: [
      `Retries aren't free. AtticDB refused about ${refused} out-of-date edits per run to save ${edits}.`,
      "These are scripts, not real coding agents. Real agents pause for longer, so they'd likely collide less.",
      "Checking for out-of-date writes isn't new. Any store that does it can pass this test.",
      "It says nothing about whether an agent merges well. That part is up to the agent.",
    ],
  },
];

const LINKS = [
  { label: "Full results and method", href: `${GITHUB_URL}/blob/main/research/results/2026-12-05-team-memory.md` },
  { label: "Raw data", href: `${GITHUB_URL}/blob/main/research/results/2026-12-05-team-memory.json` },
  { label: "Test script", href: `${GITHUB_URL}/blob/main/research/team_memory_eval.py` },
];

function step(i: number): CSSProperties {
  return { "--i": i } as CSSProperties;
}

export default function BenchmarksPage() {
  return (
    <>
      <section className={styles.hero} aria-labelledby="bench-hero-title">
        <div>
          <h1 id="bench-hero-title" className={styles.title}>
            <span className={styles.line}>
              <span className={styles.rise} style={step(0)}>
                {edits} edits.
              </span>
            </span>{" "}
            <span className={styles.line}>
              <span className={styles.rise} style={step(1)}>
                {lost} lost.
              </span>
            </span>
          </h1>
          <p className={styles.lead}>
            {agents} scripted agents changed the same {notes} notes at the same time. Every saved
            edit was kept, in all {runs} runs.
          </p>
        </div>
        <EditWall />
      </section>

      {SECTIONS.map(({ id, title, items }) => (
        <section key={id} className={styles.splitSection} aria-labelledby={`${id}-title`}>
          <Reveal className={styles.splitHead}>
            <h2 id={`${id}-title`} className={styles.sectionTitle}>
              {title}
            </h2>
          </Reveal>
          <ul className={`${styles.splitBody} ${styles.methodGrid}`}>
            {items.map((item, i) => (
              <Reveal as="li" key={item} delay={0.06 * (i + 1)} className={styles.methodItem}>
                {item}
              </Reveal>
            ))}
          </ul>
        </section>
      ))}

      <section className={styles.splitSection} aria-labelledby="raw-title">
        <Reveal className={styles.splitHead}>
          <h2 id="raw-title" className={styles.sectionTitle}>
            Check it yourself
          </h2>
        </Reveal>
        <ul className={`${styles.splitBody} ${styles.linksList}`}>
          {LINKS.map(({ label, href }, i) => (
            <Reveal as="li" key={href} delay={0.075 * (i + 1)} className={styles.linkItem}>
              <a href={href} className={styles.artifactLink}>
                {label}
              </a>
            </Reveal>
          ))}
        </ul>
      </section>
    </>
  );
}
