import Link from "next/link";
import { DISCORD_URL, DOCS_URL, siteHref } from "@/lib/site";
import SiteMark from "./SiteMark";
import styles from "./SiteNav.module.css";

export default function SiteNav() {
  return (
    <header className={`container ${styles.header}`}>
      <Link className={styles.wordmark} href={siteHref("/")} aria-label="AtticDB home">
        <SiteMark />
        AtticDB
      </Link>
      <nav className={styles.links} aria-label="Main navigation">
        <Link href={siteHref("/pricing")}>Pricing</Link>
        <Link href={siteHref("/compare")}>Compare</Link>
        <Link href={siteHref("/benchmarks")}>Benchmarks</Link>
        <Link href={siteHref("/blog")}>Blog</Link>
        <a href={DOCS_URL}>Docs</a>
        <a className={styles.optional} href={DISCORD_URL}>
          Discord
        </a>
      </nav>
      <Link className="button button--ink" href={siteHref("/#install")}>
        Install
      </Link>
    </header>
  );
}
