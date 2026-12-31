import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, describe, expect, it, vi } from "vitest";
import NotFound, { metadata as notFoundMetadata } from "@/app/not-found";
import robots from "@/app/robots";
import sitemap from "@/app/sitemap";
import JsonLd from "@/components/JsonLd";
import { HOME_FAQ, PRICING_FAQ } from "@/content/faq";
import { PAGES, RSS_FEED, faqJsonLd, pageMetadata, softwareAppJsonLd } from "@/lib/seo";
import { absoluteUrl, GITHUB_URL, SITE_URL } from "@/lib/site";

const expectedPages = [
  ["/", "AtticDB: open-source memory database for AI coding agents"],
  ["/pricing", "AtticDB pricing: free locally, cloud planned"],
  ["/benchmarks", "AtticDB benchmark: 8 agents, 200 edits, 0 lost"],
  ["/blog", "AtticDB engineering blog"],
  ["/privacy", "AtticDB privacy policy"],
  ["/terms", "AtticDB Cloud terms"],
  ["/refunds", "AtticDB Cloud refunds"],
];

const expectedDescriptions = [
  "Open-source memory database and MCP server for AI coding agents. Claude Code, Codex, Copilot and Cursor share one local store. No model calls.",
  "AtticDB is free on your own disk, forever. Cloud Pro is planned at $15 a month for 10,000 credits. Searching and reading are free.",
  "8 agents edited the same 4 notes at once. AtticDB lost 0 of 200 saved edits, in all 5 runs. See how the test works and get the raw data.",
  "How AtticDB is built and measured: durable writes, the append-only tape, benchmarks and memory for coding agents.",
  "What AtticDB keeps, who can read it and when it's erased. The local version sends us nothing.",
  "The rules for AtticDB Cloud: your data, credits, payment, cancelling and what we're responsible for.",
  "Get your first Cloud Pro payment back within 14 days, if you've used fewer than 1,000 credits.",
];

describe("page metadata", () => {
  it("lists exactly the 7 public pages with the specified titles", () => {
    expect(PAGES.map(({ path, title }) => [path, title])).toEqual(expectedPages);
  });

  it("keeps titles unique and within 60 characters", () => {
    expect(new Set(PAGES.map(({ title }) => title)).size).toBe(7);
    for (const { title } of PAGES) expect(title.length).toBeLessThanOrEqual(60);
  });

  it("keeps the specified descriptions unique and within 155 characters", () => {
    expect(PAGES.map(({ description }) => description)).toEqual(expectedDescriptions);
    expect(new Set(PAGES.map(({ description }) => description)).size).toBe(7);
    for (const { description } of PAGES) expect(description.length).toBeLessThanOrEqual(155);
  });

  it("uses an absolute home title without a template suffix", () => {
    expect(pageMetadata("/").title).toEqual({ absolute: expectedPages[0][1] });
  });

  it("links the blog feed absolutely, so the docs host points at the main host", () => {
    expect(RSS_FEED).toEqual({
      "application/rss+xml": [{ url: "https://atticdb.com/blog/rss.xml", title: "AtticDB engineering blog" }],
    });
  });

  it("uses the pricing canonical without a trailing slash", () => {
    expect(pageMetadata("/pricing").alternates?.canonical).toBe("https://atticdb.com/pricing");
  });

  it("gives the home link preview the approved #238 headline, subline and image alt", () => {
    const metadata = pageMetadata("/");
    const alt = "AtticDB: shared local memory for configured coding tools, stored on your own disk.";
    expect(metadata.openGraph).toMatchObject({
      title: "Shared local memory for your coding tools.",
      description: "Rules and session notes on your own disk.",
      images: [{ url: "/og.png", width: 1200, height: 630, alt }],
    });
    expect(metadata.twitter).toMatchObject({
      title: "Shared local memory for your coding tools.",
      description: "Rules and session notes on your own disk.",
    });
  });

  it("gives every page its own canonical and social metadata", () => {
    for (const { path, title: pageTitle, description: pageDescription, social } of PAGES) {
      const { title, description } = social ?? { title: pageTitle, description: pageDescription };
      const metadata = pageMetadata(path);
      expect(metadata.description).toBe(pageDescription);
      expect(metadata.alternates?.canonical).toBe(absoluteUrl(path));
      expect(metadata.alternates?.types).toEqual(RSS_FEED);
      if (path !== "/") expect(metadata.title).toBe(pageTitle);
      expect(metadata.openGraph).toEqual({
        title,
        description,
        url: absoluteUrl(path),
        siteName: "AtticDB",
        type: "website",
        images: [{ url: "/og.png", width: 1200, height: 630, alt: expect.any(String) }],
      });
      expect(metadata.twitter).toEqual({
        card: "summary_large_image",
        creator: "@shrey_sancheti",
        title,
        description,
        images: ["/og.png"],
      });
    }
  });
});

describe("structured data", () => {
  it("describes the free, open-source application", () => {
    expect(softwareAppJsonLd()).toEqual({
      "@context": "https://schema.org",
      "@type": "SoftwareApplication",
      name: "AtticDB",
      applicationCategory: "DeveloperApplication",
      operatingSystem: "macOS, Linux, Windows",
      url: SITE_URL,
      downloadUrl: `${GITHUB_URL}/releases/latest`,
      license: "Apache-2.0 OR MIT",
      offers: { "@type": "Offer", price: "0", priceCurrency: "USD" },
    });
    expect(softwareAppJsonLd().license).toContain("Apache-2.0");
  });

  it.each([
    ["pricing", PRICING_FAQ, 4],
    ["home", HOME_FAQ, 4],
  ] as const)("preserves every visible %s FAQ", (_page, items, count) => {
    const data = faqJsonLd(items);
    expect(data["@context"]).toBe("https://schema.org");
    expect(data["@type"]).toBe("FAQPage");
    expect(data.mainEntity).toHaveLength(count);
    expect(data.mainEntity).toEqual(items.map(({ q, a }) => ({
      "@type": "Question",
      name: q,
      acceptedAnswer: { "@type": "Answer", text: a },
    })));
  });

  it("escapes less-than signs without changing parsed JSON", () => {
    const data = { text: '</script><script>alert("injected")</script>', value: "a < b" };
    const html = renderToStaticMarkup(createElement(JsonLd, { data }));
    const document = new DOMParser().parseFromString(html, "text/html");
    const scripts = document.querySelectorAll("script");
    expect(scripts).toHaveLength(1);
    expect(scripts[0].type).toBe("application/ld+json");
    expect(scripts[0].textContent).not.toContain("<");
    expect(scripts[0].textContent).toContain("\\u003c");
    expect(JSON.parse(scripts[0].textContent!)).toEqual(data);
  });
});


describe("static discovery routes", () => {
  afterEach(() => vi.unstubAllEnvs());
  it("lists the 7 public canonical URLs, then each published post with its date", async () => {
    const entries = await sitemap();
    expect(entries.map(({ url }) => url)).toEqual([
      "https://atticdb.com",
      "https://atticdb.com/pricing",
      "https://atticdb.com/benchmarks",
      "https://atticdb.com/blog",
      "https://atticdb.com/privacy",
      "https://atticdb.com/terms",
      "https://atticdb.com/refunds",
      "https://atticdb.com/blog/many-agents-one-memory",
      "https://atticdb.com/blog/we-raced-sqlite-and-redis",
    ]);
    expect(entries.at(-2)?.lastModified).toBe("2026-12-05");
    expect(entries.at(-1)?.lastModified).toBe("2026-11-03");
  });

  it("allows crawlers and points to the generated sitemap", () => {
    expect(robots()).toEqual({
      rules: { userAgent: "*", allow: "/" },
      sitemap: "https://atticdb.com/sitemap.xml",
    });
  });

  it("leaves 404 noindex to Next without canonical or inherited social URLs", () => {
    expect(notFoundMetadata.alternates?.canonical).toBeUndefined();
    expect(notFoundMetadata.robots).toBeUndefined();
    expect(notFoundMetadata.openGraph).toBeNull();
  });

  it.each(["", "https://atticdb.com"])("renders an accessible 404 with home base %j without JavaScript", (base) => {
    vi.stubEnv("SITE_BASE", base);
    const html = renderToStaticMarkup(createElement(NotFound));
    const document = new DOMParser().parseFromString(html, "text/html");
    expect(document.querySelectorAll("h1")).toHaveLength(1);
    expect(document.querySelector("h1")?.getAttribute("aria-label")).toBe("Nothing in the attic.");
    expect(document.querySelector("p")?.textContent).toBe(
      "That page isn't here. It may have moved, or it never existed.",
    );
    expect(document.querySelector("a")?.getAttribute("href")).toBe(`${base}/`);
    expect(document.querySelector("a")?.textContent).toBe("Back to the home page");
  });
});
