export const SUPPORT_EMAIL = "support@atticdb.com";
export const LEGAL_UPDATED = "31 December 2026";

export type LegalPath = "/privacy" | "/terms" | "/refunds";
type LegalPage = { title: string; lead: string; sections: { title: string; items: string[] }[] };

export const LEGAL: Record<LegalPath, LegalPage> = {
  "/privacy": {
    title: "Privacy",
    lead: "AtticDB on your computer sends us nothing. AtticDB Cloud isn't open yet. The cloud parts apply from the day it opens.",
    sections: [
      {
        title: "On your computer",
        items: [
          "The local version keeps your memory on your own disk. It has no account and no tracking.",
          "Your coding app sends its memory block to the AI model you use. That company's privacy policy covers it.",
        ],
      },
      {
        title: "On this website",
        items: [
          "Vercel hosts the site and counts visits for us, without cookies.",
          "If you join the waitlist, Google Forms keeps your answers. If you book a call, Google Calendar keeps your booking.",
        ],
      },
      {
        title: "What Cloud keeps",
        items: [
          "Your account: email address, sign-in ID, and the names of your API keys. We store a hash of each key, not the key.",
          "Your memory: what you and your agents save.",
          "Your usage: account ID, tool name, size, result and time. These logs never hold your memory or your searches.",
          "Your payments: Polar takes them. We send Polar your email address and account ID. We see what you bought, but never your card number.",
        ],
      },
      {
        title: "Who can read it",
        items: [
          "Each customer has a separate store with its own encryption key. Other customers can't reach it.",
          "It isn't end-to-end encrypted. The server has to read memory to search it, so the person who runs our servers could read a store.",
          "We only look inside a store if you ask us to, or if the law makes us.",
          "We don't sell your data, show ads or train AI models on it.",
        ],
      },
      {
        title: "How long we keep it",
        items: [
          "Your memory stays until you delete it.",
          "When you delete 1 memory, it's hidden at once and erased within a day. Backups can hold it for up to 21 more days.",
          "When you delete your account, access stops at once. Within 7 days we erase your store and destroy its encryption key. After that, its backups can't be read. Backups can hold your email address for up to 21 more days. Traces of it can stay in unused disk space until that space is overwritten.",
          "If your trial or plan ends, you can still read and export for 90 days. We email you 3 times, then delete the store.",
          "We keep a hash of your email and sign-in ID after you leave. It stops repeat free trials.",
          "Usage logs are deleted after 30 days. Your credit history, which holds dates and amounts, stays until you delete your account. When you delete your account, we ask Polar to remove your details. It keeps past orders for as long as tax law requires, with your business name if you gave a tax ID.",
        ],
      },
      {
        title: "Companies we use",
        items: [
          "Microsoft Azure runs our servers, backups and key storage, in India.",
          "WorkOS handles sign-in. Polar handles payments.",
          "Cloudflare handles our domain and forwards support email. Google holds our support inbox, waitlist and bookings.",
          "Some of these companies handle data outside your country.",
        ],
      },
      {
        title: "Your choices",
        items: [
          "Export your memory or delete your account in the console at any time.",
          "Email us to see, correct or delete anything else we hold about you. We answer within 30 days.",
          "If someone gets into your data, we'll tell you within 72 hours of confirming it.",
          "You can also complain to your country's data protection authority.",
          "We'll email Cloud customers before we make a change that matters to them.",
        ],
      },
    ],
  },
  "/terms": {
    title: "Terms",
    lead: "These are the rules for AtticDB Cloud. It isn't open yet, so they apply from the day it opens. The local version has its own open-source license.",
    sections: [
      {
        title: "The service",
        items: [
          "AtticDB is run by Shreyansh Sancheti in India. “We” means him, and “you” means the person or company with the account.",
          "You must be 18 or older. If you sign up for a company, you must be allowed to agree for it.",
          "AtticDB Cloud stores memory for your AI agents. It's new, and we don't promise it's always up. Export anything you can't afford to lose.",
        ],
      },
      {
        title: "Your data",
        items: [
          "Your memory belongs to you. We use it only to run the service for you.",
          "You're responsible for what you and your agents save, and for keeping your API keys private.",
          "Don't store passwords, card numbers or health records.",
        ],
      },
      {
        title: "Not allowed",
        items: [
          "Breaking the law, or storing other people's private data without permission.",
          "Attacking the service, getting around its limits, or trying to reach another customer's store.",
          "Reselling access to your account.",
        ],
      },
      {
        title: "Credits and payment",
        items: [
          "1 credit saves up to 2 KB. Searching, reading, exporting and deleting are free.",
          "A new account gets 500 credits once, for 30 days.",
          "Cloud Pro costs $15 a month plus tax, for 10,000 credits a month. Unused monthly credits don't roll over.",
          "Pro customers can buy 10,000 more for $10 plus tax. If Pro ends, unused ones pause. They come back if you restart Pro within 90 days. Credits have no cash value.",
          "At 0 credits, new saves stop. We never charge you for going over.",
          "Polar is the seller and handles payment and tax. Pro renews each month until you cancel.",
          "We'll give you 30 days' notice before a price goes up.",
        ],
      },
      {
        title: "Ending it",
        items: [
          "Cancel at any time. Pro stays active until the end of the month you paid for.",
          "You can delete your account at any time. The privacy page says what happens to your data.",
          "We can suspend an account that breaks these rules. Unless the law or safety prevents it, we'll warn you first and let you export.",
          "If we close the service, we'll give you 30 days to export and refund any unused time.",
        ],
      },
      {
        title: "Our limits",
        items: [
          "We provide the service as it is, without a promise that it will suit every use.",
          "If something goes wrong, the most we owe you is what you paid us in the last 12 months.",
          "Nothing here limits rights the law doesn't let us limit.",
          "Indian law applies. You also keep the consumer rights you have where you live.",
          "We'll email you 30 days before we change these terms in a way that matters.",
        ],
      },
    ],
  },
  "/refunds": {
    title: "Refunds",
    lead: "You can get your first Cloud Pro payment back within 14 days, if you've used fewer than 1,000 credits.",
    sections: [
      {
        title: "What we refund",
        items: [
          "Your first Cloud Pro payment, in full. Ask within 14 days, with fewer than 1,000 credits used.",
          "Any payment taken twice or by mistake.",
          "We don't normally refund renewals or top-ups. If we caused the problem, write to us and we'll put it right.",
          "If the law where you live gives you more, you get that.",
        ],
      },
      {
        title: "How to ask",
        items: [
          "Email us from your account's address, with the order number from your receipt.",
          "We answer within 2 working days. Polar then sends the money back to the card or account you paid with.",
        ],
      },
      {
        title: "What happens next",
        items: [
          "We remove the refunded credits and end Pro.",
          "You can still read and export your memory for 90 days.",
        ],
      },
      {
        title: "Cancelling",
        items: [
          "You can cancel without asking for a refund. Pro stays active until the end of the month you paid for.",
          "Self-hosted customers agree refund terms with us before they start.",
        ],
      },
    ],
  },
};
