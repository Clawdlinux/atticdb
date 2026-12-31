export type Qa = { q: string; a: string };

// Home questions a first-time visitor asks. Plain words: no jargon from the onboarding audit's list.
export const HOME_FAQ: Qa[] = [
  {
    q: "What changes in my agent?",
    a: "In each tool you connect, a new chat in a repo can start with a short memory block. It holds your rules and that repo's 5 newest notes. You can connect Claude Code, Codex, Copilot and VS Code. Your agent can also save and search memory during a chat. To see the exact block, run atticdb studio and open Chat start.",
  },
  {
    q: "Where is my data?",
    a: "On your own disk. On macOS it's in ~/Library/Application Support/atticdb. On Linux it's in ~/.local/share/atticdb. It has no account and sends us nothing. Your app does send the memory block to its model, like the rest of your chat.",
  },
  {
    q: "How do I uninstall it?",
    a: "Run atticdb disconnect with each app's name, such as atticdb disconnect claude-code. Then stop the background server and delete the binary and the data folder. The install docs list every command under Uninstall.",
  },
  {
    q: "Is it free?",
    a: "Yes. It's open source under Apache-2.0 or MIT, and it runs on your laptop for free. A paid cloud version is planned. The local version stays free.",
  },
];

export const PRICING_FAQ: Qa[] = [
  {
    q: "What does 1 credit buy?",
    a: "1 credit saves up to 2 KB. A 9 KB note costs 5 credits. Searching, reading, exporting and deleting are free. We expect 1 person using coding agents every day to need about 600 credits a month.",
  },
  {
    q: "What happens at 0 credits?",
    a: "New saves stop and your agent gets a clear message. You can still search, read and export everything. There's no overage charge. On Pro, you can buy 10,000 more credits for $10.",
  },
  {
    q: "Can you read my cloud memory?",
    a: "Each customer gets a separate store with its own encryption key. It isn't end-to-end encrypted, because the server has to read memory to search it. We don't train on it or sell it. If you need more than that, use the free local version.",
  },
  {
    q: "When does cloud launch?",
    a: "Pro opens first, by invite. New accounts get 500 free credits for 30 days, with no card. Team comes later. Join the waitlist and we'll email you.",
  },
];
