import Link from "next/link";
import EditWall from "@/components/EditWall";
import Reveal from "@/components/Reveal";
import { EDIT_TEST } from "@/content/bench";
import styles from "./Numbers.module.css";

export default function Numbers() {
  const { agents, edits, notes, runs, lost } = EDIT_TEST;
  return (
    <section className={`bleed ${styles.numbers}`} aria-labelledby="numbers-title">
      <div className={styles.side}>
        <Reveal>
          <h2 id="numbers-title">
            {agents} agents. <span className={styles.phrase}>{edits} edits.</span>{" "}
            <span className={styles.phrase}>{lost} lost.</span>
          </h2>
        </Reveal>
        <Reveal delay={0.075}>
          <p className={styles.more}>
            {agents} scripted agents changed the same {notes} notes at the same time. Every saved
            edit was kept, in all {runs} runs.
          </p>
          <Link href="/benchmarks" className={styles.link}>
            See how we tested it
          </Link>
        </Reveal>
      </div>
      <Reveal delay={0.15}>
        <EditWall />
      </Reveal>
    </section>
  );
}
