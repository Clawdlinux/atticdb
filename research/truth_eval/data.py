"""The truth corpus: topics revised over time, chat notes that repeat old values, and guard turns.

A topic is 1 decision, such as "payments retry limit". Its revisions are facts on 1 key.
Its last revision is the current value. Notes are chat turns. Some repeat a superseded value.
Guard questions ask for a detail that only 1 chat turn holds. Unrelated facts sit in the store too.

`corpus(seed, spike=True)` rebuilds the spike's data exactly, with the same random calls.
`corpus(seed, spike=False)` widens it: 3 phrasings per topic, synonym notes, and guard questions.
The judge is the spike's: the first hit naming the topic must state the current value.
"""

from __future__ import annotations

import random
import re
from dataclasses import dataclass

SERVICES = ("payments", "auth", "search", "billing", "notifications", "ingest", "reports", "gateway",
            "scheduler", "exporter")
ATTRS: dict[str, tuple[str, ...]] = {
    "retry limit": ("2 retries", "3 retries", "5 retries", "7 retries"),
    "request timeout": ("5 seconds", "10 seconds", "30 seconds", "60 seconds"),
    "primary database": ("Postgres", "MySQL", "SQLite", "DynamoDB"),
    "cache TTL": ("1 minute", "5 minutes", "15 minutes", "1 hour"),
    "deploy region": ("us-east-1", "eu-west-1", "ap-south-1", "us-west-2"),
    "log level": ("debug", "info", "warn", "error"),
    "message queue": ("Kafka", "RabbitMQ", "SQS", "NATS"),
    "rate limit": ("100 per minute", "500 per minute", "1000 per minute", "50 per second"),
    "owning team": ("platform team", "core team", "growth team", "infra team"),
    "max batch size": ("64 items", "128 items", "256 items", "512 items"),
    "API version": ("v1", "v2", "v3", "v4"),
    "test framework": ("pytest", "unittest", "nose2", "hypothesis"),
    "build tool": ("Bazel", "Make", "Gradle", "Cargo"),
    "error format": ("RFC 7807 problem JSON", "plain text", "error codes only", "gRPC status"),
    "secrets store": ("Vault", "AWS Secrets Manager", "SOPS files", "Azure Key Vault"),
}
# The wide corpus names each topic a 2nd way, without the attribute's words. Fixed, never tuned.
SYNONYMS: dict[str, str] = {
    "retry limit": "max attempts",
    "request timeout": "call deadline",
    "primary database": "main datastore",
    "cache TTL": "entry expiry",
    "deploy region": "hosting location",
    "log level": "logging verbosity",
    "message queue": "event broker",
    "rate limit": "request throttle",
    "owning team": "maintainers",
    "max batch size": "bulk chunk length",
    "API version": "interface revision",
    "test framework": "spec runner",
    "build tool": "compile system",
    "error format": "failure response shape",
    "secrets store": "credential manager",
}
REASONS = ("after the incident review", "because load doubled", "to match the vendor limit",
           "per the security review", "since the migration finished", "after the cost audit")
AGENTS = ("claude-code", "codex", "copilot-cli")

SPIKE_QUERIES = (("now", "what is the {s} now?"), ("which", "which {s} should I use?"))
WIDE_QUERIES = (("now", "what is the {s} now?"), ("which", "which {s} do we use?"),
                ("synonym", "what is the {svc} {syn}?"))
REV_TEMPLATES = ("The {s} is {v}, {r}.", "We moved the {s} to {v} {r}.", "Decision: the {s} is now {v}, {r}.")
NOTE_TEMPLATES = ("Earlier today we set the {s} to {v} while testing.",
                  "I remember the {s} being {v} last sprint.",
                  "The runbook still says the {s} is {v}.")
SYNONYM_NOTE_TEMPLATES = ("Quick note: the {s} was {v} in the staging run.",
                          "Someone asked about the {s}. It used to be {v}.")

# Guard questions: a detail only 1 chat turn holds. 10 projects x 10 artifacts = 100 questions.
GUARD_PROJECTS = ("Falcon", "Orchid", "Juniper", "Basalt", "Tundra", "Marlin", "Quartz", "Cobalt",
                  "Sierra", "Willow")
GUARD_ARTIFACTS = ("launch checklist", "design mockups", "budget sheet", "demo script", "hiring plan",
                   "capacity study", "vendor contract", "onboarding guide", "security questionnaire",
                   "roadmap slides")
GUARD_PEOPLE = ("Priya", "Mateo", "Aiko", "Tomasz", "Fatima", "Lukas", "Grace", "Ravi")
GUARD_PLACES = ("the shared drive folder", "the team wiki page", "the design tracker card",
                "the finance inbox thread", "the planning board column")
# 50 unrelated facts: 10 sites x 5 attributes.
OFFICES = ("Berlin", "Pune", "Austin", "Dublin", "Tokyo", "Lagos", "Lima", "Oslo", "Seoul", "Toronto")
OFFICE_ATTRS: dict[str, tuple[str, ...]] = {
    "wifi network": ("Lighthouse", "Harbor", "Canopy", "Meadow", "Summit", "Lantern"),
    "door code": ("4417", "9023", "3381", "7764", "1290", "5508"),
    "printer name": ("Gutenberg", "Inkwell", "Papyrus", "Quill", "Ledger", "Folio"),
    "parking level": ("level B1", "level B2", "level B3", "level P4", "the street lot", "the north lot"),
    "lunch day": ("Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"),
}
GUARD_FACTS = 50
GUARD_QUESTIONS = 100


@dataclass(frozen=True)
class Rev:
    """1 revision of a topic: a fact_put on the topic's key at time `t`."""

    t: int
    value: str
    agent: str
    text: str


@dataclass(frozen=True)
class Topic:
    """1 decision. `names` are the strings that make a text about this topic. The subject is first."""

    subject: str
    key: str
    revs: tuple[Rev, ...]
    names: tuple[str, ...]

    @property
    def current(self) -> str:
        return self.revs[-1].value


@dataclass(frozen=True)
class Note:
    """A chat turn about topic `topic`, stating `value`, usually a superseded one."""

    t: int
    topic: int
    value: str
    text: str


@dataclass(frozen=True)
class Query:
    topic: int
    family: str
    text: str


@dataclass(frozen=True)
class Guard:
    """A question only the chat turn `turn` answers. The turn is written at time `t`."""

    t: int
    question: str
    turn: str


@dataclass(frozen=True)
class Fact:
    """An unrelated fact, written once at time `t`."""

    t: int
    key: str
    agent: str
    text: str


@dataclass(frozen=True)
class Corpus:
    topics: tuple[Topic, ...]
    notes: tuple[Note, ...]
    queries: tuple[Query, ...]
    guard: tuple[Guard, ...] = ()
    facts: tuple[Fact, ...] = ()

    def texts(self) -> list[tuple[int, str]]:
        """Every statement and turn as (t, text), in write order. This is what each arm stores."""
        pile = ([(r.t, r.text) for tp in self.topics for r in tp.revs] + [(n.t, n.text) for n in self.notes]
                + [(g.t, g.turn) for g in self.guard] + [(f.t, f.text) for f in self.facts])
        return sorted(pile)


@dataclass(frozen=True)
class Verdict:
    current_first: bool  # The first hit naming the topic states the current value.
    stale_in_page: bool  # Some hit naming the topic states a superseded value.
    missing: bool  # No hit names the topic.


def _key(svc: str, attr: str) -> str:
    return f"repo/demo/{svc}/{attr.replace(' ', '-').lower()}"


def _spike(seed: int) -> Corpus:
    """The spike's corpus. The random calls run in the spike's order, so seed 7 gives its data."""
    rng = random.Random(seed)
    topics: list[Topic] = []
    notes: list[Note] = []
    t = 0
    for svc in SERVICES:
        for attr, values in ATTRS.items():
            subject = f"{svc} {attr}"
            vals = rng.sample(values, rng.randint(1, 4))
            revs = []
            for v in vals:
                t += 1
                revs.append(Rev(t, v, rng.choice(AGENTS), f"The {subject} is {v}, {rng.choice(REASONS)}."))
            topics.append(Topic(subject, _key(svc, attr), tuple(revs), (subject,)))
            for old in vals[:-1]:
                t += 1
                text = f"Earlier today we set the {subject} to {old} while testing."
                notes.append(Note(t, len(topics) - 1, old, text))
    queries = tuple(Query(i, fam, q.format(s=tp.subject)) for i, tp in enumerate(topics) for fam, q in SPIKE_QUERIES)
    return Corpus(tuple(topics), tuple(notes), queries)


def _interleave(rng: random.Random, streams: list[list]) -> list[tuple[int, int]]:
    """A seeded merge of the streams that keeps each stream's order. Returns (stream, index) pairs."""
    left = [list(range(len(s)))[::-1] for s in streams]
    tickets = [i for i, s in enumerate(streams) for _ in s]
    rng.shuffle(tickets)
    return [(i, left[i].pop()) for i in tickets]


def _wide(seed: int) -> Corpus:
    rng = random.Random(seed)
    combos = [(svc, attr) for svc in SERVICES for attr in ATTRS]
    # Revision counts 1 to 4 in equal shares, so about a quarter of topics are 1-revision controls.
    counts = [1 + i % 4 for i in range(len(combos))]
    rng.shuffle(counts)
    # Each topic is a stream of events in its own order: ("rev", value) or ("note", value, template).
    streams: list[list[tuple]] = []
    for (svc, attr), n in zip(combos, counts):
        vals = rng.sample(ATTRS[attr], n)
        events: list[tuple] = []
        for i, v in enumerate(vals):
            events.append(("rev", v))
            if i > 0:
                # Chat about the old value, after it changed: 1 note by subject, 1 by synonym.
                old = vals[i - 1]
                events.append(("note", old, rng.choice(NOTE_TEMPLATES), False))
                events.append(("note", old, rng.choice(SYNONYM_NOTE_TEMPLATES), True))
        streams.append(events)
    guard_pairs = [(p, a) for p in GUARD_PROJECTS for a in GUARD_ARTIFACTS]
    codes = rng.sample(range(100, 1000), len(guard_pairs))
    guard_stream = []
    for (project, artifact), code in zip(guard_pairs, codes):
        person, place = rng.choice(GUARD_PEOPLE), rng.choice(GUARD_PLACES)
        guard_stream.append((f"where did {person} put the {project} {artifact}?",
                             f"{person} put the {project} {artifact} in {place} {code}."))
    fact_stream = [(office, attr, rng.choice(vals)) for office in OFFICES for attr, vals in OFFICE_ATTRS.items()]
    streams += [guard_stream, fact_stream]

    revs: list[list[Rev]] = [[] for _ in combos]
    notes: list[Note] = []
    guard: list[Guard] = []
    facts: list[Fact] = []
    for t, (si, ei) in enumerate(_interleave(rng, streams), start=1):
        ev = streams[si][ei]
        if si == len(combos):
            guard.append(Guard(t, *ev))
        elif si == len(combos) + 1:
            office, attr, v = ev
            facts.append(Fact(t, f"repo/demo/office/{office.lower()}/{attr.replace(' ', '-')}",
                              rng.choice(AGENTS), f"The {office} office {attr} is {v}."))
        else:
            svc, attr = combos[si]
            if ev[0] == "rev":
                text = rng.choice(REV_TEMPLATES).format(s=f"{svc} {attr}", v=ev[1], r=rng.choice(REASONS))
                revs[si].append(Rev(t, ev[1], rng.choice(AGENTS), text))
            else:
                _, old, template, by_synonym = ev
                name = f"{svc} {SYNONYMS[attr]}" if by_synonym else f"{svc} {attr}"
                notes.append(Note(t, si, old, template.format(s=name, v=old)))
    topics = tuple(Topic(f"{svc} {attr}", _key(svc, attr), tuple(r), (f"{svc} {attr}", f"{svc} {SYNONYMS[attr]}"))
                   for (svc, attr), r in zip(combos, revs))
    queries = tuple(Query(i, fam, q.format(s=tp.subject, svc=svc, syn=SYNONYMS[attr]))
                    for i, ((svc, attr), tp) in enumerate(zip(combos, topics)) for fam, q in WIDE_QUERIES)
    return Corpus(topics, tuple(notes), queries, tuple(guard), tuple(facts))


def corpus(seed: int, spike: bool) -> Corpus:
    """The seeded corpus. `spike=True` is the spike's data, unchanged."""
    return _spike(seed) if spike else _wide(seed)


def value_of(text: str, topic: Topic) -> str | None:
    """The 1 value of `topic` that `text` states, or None for none or several.

    A value must stand as whole words. A value inside a longer matched value doesn't count.
    """
    hits = [r.value for r in topic.revs
            if re.search(r"(?<![\w.-])" + re.escape(r.value) + r"(?![\w-])", text)]
    hits = [h for h in hits if not any(h != o and h in o for o in hits)]
    return hits[0] if len(hits) == 1 else None


def names_topic(text: str, topic: Topic) -> bool:
    return any(n in text for n in topic.names)


def judge(texts: list[str], topic: Topic) -> Verdict:
    """`texts` is 1 page of hits, in rank order. This is the spike's judge, over the whole page."""
    about = [x for x in texts if names_topic(x, topic)]
    if not about:
        return Verdict(False, False, True)
    vals = [value_of(x, topic) for x in about]
    return Verdict(vals[0] == topic.current, any(v is not None and v != topic.current for v in vals), False)


def guard_hit(texts: list[str], guard: Guard) -> bool:
    """The answering turn is in the page."""
    return guard.turn in texts
