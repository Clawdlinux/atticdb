import styles from "@/app/benchmarks/benchmarks.module.css";
import { LEGAL, LEGAL_UPDATED, type LegalPath, SUPPORT_EMAIL } from "@/content/legal";

export default function LegalPage({ path }: { path: LegalPath }) {
  const { title, lead, sections } = LEGAL[path];
  return (
    <>
      <section className={styles.hero} aria-labelledby="legal-title">
        <div>
          <h1 id="legal-title" className={styles.title}>
            {title}
          </h1>
          <p className={styles.lead}>{lead}</p>
        </div>
      </section>

      {sections.map(({ title, items }, i) => (
        <section key={title} className={styles.splitSection} aria-labelledby={`legal-${i}`}>
          <div className={styles.splitHead}>
            <h2 id={`legal-${i}`} className={styles.sectionTitle}>
              {title}
            </h2>
          </div>
          <ul className={`${styles.splitBody} ${styles.methodGrid}`}>
            {items.map((item) => (
              <li key={item} className={styles.methodItem}>
                {item}
              </li>
            ))}
          </ul>
        </section>
      ))}

      <section className={styles.splitSection} aria-labelledby="legal-contact">
        <div className={styles.splitHead}>
          <h2 id="legal-contact" className={styles.sectionTitle}>
            Contact
          </h2>
        </div>
        <div className={styles.splitBody}>
          <a className={styles.artifactLink} href={`mailto:${SUPPORT_EMAIL}`}>
            {SUPPORT_EMAIL}
          </a>
          <p>Last updated {LEGAL_UPDATED}.</p>
        </div>
      </section>
    </>
  );
}
