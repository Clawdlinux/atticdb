import type { Metadata } from "next";
import { BLOG_DESCRIPTION, BLOG_TITLE, type Post } from "@/content/blog";
import { docCanonical, findDoc } from "@/content/docs";
import type { Qa } from "@/content/faq";
import type { LegalPath } from "@/content/legal";
import { absoluteUrl, GITHUB_URL, SITE_URL } from "@/lib/site";

type PagePath = "/" | "/pricing" | "/benchmarks" | "/blog" | LegalPath;
type PageSeo = {
  path: PagePath;
  title: string;
  description: string;
  // Link previews can carry their own words. They fall back to the title and description.
  social?: { title: string; description: string };
};

export const PAGES: PageSeo[] = [
  {
    path: "/",
    title: "AtticDB: open-source memory database for AI coding agents",
    description:
      "Open-source memory database and MCP server for AI coding agents. Claude Code, Codex, Copilot and Cursor share one local store. No model calls.",
    // The approved link-preview copy from #238.
    social: {
      title: "Shared local memory for your coding tools.",
      description: "Rules and session notes on your own disk.",
    },
  },
  {
    path: "/pricing",
    title: "AtticDB pricing: free locally, cloud planned",
    description:
      "AtticDB is free on your own disk, forever. Cloud Pro is planned at $15 a month for 10,000 credits. Searching and reading are free.",
  },
  {
    path: "/benchmarks",
    title: "AtticDB benchmark: 8 agents, 200 edits, 0 lost",
    description:
      "8 agents edited the same 4 notes at once. AtticDB lost 0 of 200 saved edits, in all 5 runs. See how the test works and get the raw data.",
  },
  {
    path: "/blog",
    title: BLOG_TITLE,
    description: BLOG_DESCRIPTION,
  },
  {
    path: "/privacy",
    title: "AtticDB privacy policy",
    description:
      "What AtticDB keeps, who can read it and when it's erased. The local version sends us nothing.",
  },
  {
    path: "/terms",
    title: "AtticDB Cloud terms",
    description:
      "The rules for AtticDB Cloud: your data, credits, payment, cancelling and what we're responsible for.",
  },
  {
    path: "/refunds",
    title: "AtticDB Cloud refunds",
    description:
      "Get your first Cloud Pro payment back within 14 days, if you've used fewer than 1,000 credits.",
  },
];

const OG_IMAGE = {
  url: "/og.png",
  width: 1200,
  height: 630,
  alt: "AtticDB: shared local memory for configured coding tools, stored on your own disk.",
};

// Next replaces a layout's alternates with a page's, so every page repeats the feed link.
export const RSS_FEED = {
  "application/rss+xml": [{ url: absoluteUrl("/blog/rss.xml"), title: BLOG_TITLE }],
};

export function pageMetadata(path: PagePath): Metadata {
  const page = PAGES.find((page) => page.path === path);
  if (!page) throw new Error(`No metadata for ${path}`);
  const { title, description } = page;
  const social = page.social ?? { title, description };

  return {
    title: path === "/" ? { absolute: title } : title,
    description,
    alternates: { canonical: absoluteUrl(path), types: RSS_FEED },
    openGraph: {
      title: social.title,
      description: social.description,
      url: absoluteUrl(path),
      siteName: "AtticDB",
      images: [OG_IMAGE],
      type: "website",
    },
    twitter: {
      card: "summary_large_image",
      creator: "@shrey_sancheti",
      title: social.title,
      description: social.description,
      images: ["/og.png"],
    },
  };
}

// Docs pages live on their own host, so the canonical and og:url point there.
export function docMetadata(slug: string): Metadata {
  const page = findDoc(slug);
  if (!page) throw new Error(`No docs page for ${JSON.stringify(slug)}`);
  const title = `${page.title} · AtticDB docs`;
  const { description } = page;
  const url = docCanonical(slug);

  return {
    title: { absolute: title },
    description,
    alternates: { canonical: url, types: RSS_FEED },
    openGraph: {
      title,
      description,
      url,
      siteName: "AtticDB",
      images: [OG_IMAGE],
      type: "website",
    },
    twitter: {
      card: "summary_large_image",
      title,
      description,
      images: ["/og.png"],
    },
  };
}

export function blogPostUrl(slug: string): string {
  return absoluteUrl(`/blog/${slug}`);
}

export function blogPostMetadata(post: Post): Metadata {
  const title = `${post.title} · AtticDB blog`;
  const { description } = post;
  const url = blogPostUrl(post.slug);
  const image = post.image ? { url: absoluteUrl(post.image), alt: post.title } : OG_IMAGE;

  return {
    title: { absolute: title },
    description,
    alternates: { canonical: url, types: RSS_FEED },
    openGraph: {
      title,
      description,
      url,
      siteName: "AtticDB",
      images: [image],
      type: "article",
      publishedTime: post.date,
      authors: [post.author],
      tags: post.tags,
    },
    twitter: {
      card: "summary_large_image",
      title,
      description,
      images: [image.url],
    },
  };
}

export function blogPostingJsonLd(post: Post) {
  const url = blogPostUrl(post.slug);
  return {
    "@context": "https://schema.org",
    "@type": "BlogPosting",
    headline: post.title,
    description: post.description,
    datePublished: post.date,
    author: { "@type": "Person", name: post.author },
    publisher: { "@type": "Organization", name: "AtticDB", url: SITE_URL },
    url,
    mainEntityOfPage: url,
    keywords: post.tags.join(", "),
    ...(post.image ? { image: absoluteUrl(post.image) } : {}),
  };
}

export function softwareAppJsonLd() {
  return {
    "@context": "https://schema.org",
    "@type": "SoftwareApplication",
    name: "AtticDB",
    applicationCategory: "DeveloperApplication",
    operatingSystem: "macOS, Linux, Windows",
    url: SITE_URL,
    downloadUrl: `${GITHUB_URL}/releases/latest`,
    license: "Apache-2.0 OR MIT",
    offers: { "@type": "Offer", price: "0", priceCurrency: "USD" },
  };
}

export function faqJsonLd(items: Qa[]) {
  return {
    "@context": "https://schema.org",
    "@type": "FAQPage",
    mainEntity: items.map(({ q, a }) => ({
      "@type": "Question",
      name: q,
      acceptedAnswer: { "@type": "Answer", text: a },
    })),
  };
}
