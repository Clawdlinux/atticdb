import { BOOKING_URL, waitlistUrl } from "@/lib/site";

export type Plan = {
  name: string;
  price: string;
  unit: string;
  status: "Available" | "Planned";
  includes: string[];
} & (
  | { id: "local"; cta: { label: string; href?: never } }
  | { id: "pro" | "team" | "vpc"; cta: { label: string; href: string } }
);

export const PLANS: Plan[] = [
  {
    id: "local",
    name: "Local",
    price: "$0",
    unit: "forever",
    status: "Available",
    includes: [
      "Everything in the binary: sessions, facts, search, MCP, setup for 9 apps, secret redaction, studio.",
      "Apache-2.0 or MIT",
    ],
    cta: { label: "Install AtticDB" },
  },
  {
    id: "pro",
    name: "Cloud Pro",
    price: "$15",
    unit: "per month",
    status: "Planned",
    includes: [
      "A private, encrypted store for all your machines.",
      "10,000 credits a month. 1 credit saves up to 2 KB.",
      "Search, reading and export are free.",
    ],
    cta: { label: "Join the cloud waitlist", href: waitlistUrl("pro") },
  },
  {
    id: "team",
    name: "Cloud Team",
    price: "$29",
    unit: "per seat per month",
    status: "Planned",
    includes: [
      "Shared team memory, hosted by us.",
      "Scoped tokens per agent.",
      "Opens after Pro.",
    ],
    cta: { label: "Join the cloud waitlist", href: waitlistUrl("team") },
  },
  {
    id: "vpc",
    name: "Self-hosted pilot",
    price: "$500",
    unit: "per month, 3-month pilot",
    status: "Available",
    includes: [
      "Runs in your VPC or air-gapped.",
      "Early access to the commercial edition as it ships: SSO, chat-app connectors, audit.",
      "Direct support from the maintainers.",
    ],
    cta: { label: "Book a call", href: BOOKING_URL },
  },
];

export const PLAN_FEATURES: { feature: string; values: Record<Plan["id"], string> }[] = [
  {
    feature: "Status",
    values: Object.fromEntries(PLANS.map((plan) => [plan.id, plan.status])) as Record<Plan["id"], string>,
  },
  {
    feature: "Price",
    values: { local: "$0 forever", pro: "$15 per month", team: "$29 per seat per month", vpc: "$500 per month, 3-month pilot" },
  },
  {
    feature: "Where it runs",
    values: { local: "Your machine", pro: "Cloud", team: "Cloud", vpc: "Your VPC or air-gapped" },
  },
  {
    feature: "Sessions and facts",
    values: { local: "Yes", pro: "Yes", team: "Yes", vpc: "Yes" },
  },
  {
    feature: "MCP tools",
    values: { local: "9 tools", pro: "Same API and MCP", team: "Same API and MCP", vpc: "Same API and MCP" },
  },
  {
    feature: "Sync across machines",
    values: { local: "No", pro: "All your machines", team: "Shared team memory", vpc: "Across your network" },
  },
  {
    feature: "Saving",
    values: { local: "Unlimited", pro: "10,000 credits a month", team: "Credits, set at launch", vpc: "Unlimited" },
  },
  {
    feature: "Search, reading and export",
    values: { local: "Free", pro: "Free", team: "Free", vpc: "Free" },
  },
  {
    feature: "Extra credits",
    values: { local: "Not needed", pro: "$10 for 10,000", team: "Set at launch", vpc: "Not needed" },
  },
  {
    feature: "Backups",
    values: { local: "You manage backups", pro: "Daily, kept 7 days", team: "Daily, kept 7 days", vpc: "Your backup policy" },
  },
  {
    feature: "Team sharing",
    values: { local: "No cloud sharing", pro: "1 person", team: "Shared team memory", vpc: "Shared team memory" },
  },
  {
    feature: "SSO",
    values: { local: "Not included", pro: "Not included", team: "Not included", vpc: "Planned" },
  },
  {
    feature: "Per-agent tokens",
    values: { local: "Yes", pro: "Up to 10 keys", team: "Included", vpc: "Included" },
  },
  {
    feature: "Roles",
    values: { local: "No", pro: "No", team: "Planned", vpc: "Planned" },
  },
  {
    feature: "GitHub and Google sign-in",
    values: { local: "No", pro: "Planned", team: "Planned", vpc: "Planned" },
  },
  {
    feature: "Audit log",
    values: { local: "No", pro: "No", team: "Planned", vpc: "Planned" },
  },
  {
    feature: "Support",
    values: { local: "GitHub issues", pro: "Email", team: "Email", vpc: "Direct from the maintainers" },
  },
];
