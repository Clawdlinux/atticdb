import Link from "next/link";
import { DISCORD_URL, DOCS_URL, GITHUB_URL, SITE_URL, siteHref } from "@/lib/site";
import styles from "./SiteFooter.module.css";

const LINKS = [
  { label: "GitHub", href: GITHUB_URL },
  { label: "Discord", href: DISCORD_URL },
  { label: "Docs", href: DOCS_URL },
  { label: "Pricing", href: "/pricing" },
  { label: "Benchmarks", href: "/benchmarks" },
  { label: "Blog", href: "/blog" },
  { label: "Issues", href: `${GITHUB_URL}/issues` },
  { label: "Privacy", href: "/privacy" },
  { label: "Terms", href: "/terms" },
  { label: "Refunds", href: "/refunds" },
];

export default function SiteFooter() {
  return (
    <footer className={styles.footer}>
      <div className={`container ${styles.inner}`}>
        <div className={styles.top}>
          <p className={styles.notes}>
            <span>AtticDB is an open-source memory database for coding agents.</span>{" "}
            <span>It&apos;s early. Don&apos;t run it in production.</span>
          </p>
          <a className={styles.back} href="#main">
            Back to top
          </a>
        </div>

        <p className={styles.display}>
          <a href={GITHUB_URL} aria-label="AtticDB on GitHub">
            AtticDB
          </a>
        </p>

        <div className={styles.meta}>
          <nav aria-label="Footer">
            <ul className={styles.links}>
              {LINKS.map(({ label, href }) => (
                <li key={label}>
                  {href.startsWith("/") ? (
                    <Link href={siteHref(href)}>{label}</Link>
                  ) : (
                    <a href={href}>{label}</a>
                  )}
                </li>
              ))}
            </ul>
          </nav>

          <p className={styles.licence}>
            <span>AtticDB is Apache-2.0 or MIT.</span>{" "}
            <span>
              For agents: <a href={`${SITE_URL}/llms.txt`}>llms.txt</a>
            </span>
          </p>
        </div>
      </div>
    </footer>
  );
}
