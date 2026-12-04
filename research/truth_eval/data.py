"""The spike corpus, value_of and judge, copied from spike/truth_spike.py unchanged."""
import random, re

SEED = 7
SERVICES = ["payments", "auth", "search", "billing", "notifications", "ingest", "reports", "gateway",
            "scheduler", "exporter"]
ATTRS = {
    "retry limit": ["2 retries", "3 retries", "5 retries", "7 retries"],
    "request timeout": ["5 seconds", "10 seconds", "30 seconds", "60 seconds"],
    "primary database": ["Postgres", "MySQL", "SQLite", "DynamoDB"],
    "cache TTL": ["1 minute", "5 minutes", "15 minutes", "1 hour"],
    "deploy region": ["us-east-1", "eu-west-1", "ap-south-1", "us-west-2"],
    "log level": ["debug", "info", "warn", "error"],
    "message queue": ["Kafka", "RabbitMQ", "SQS", "NATS"],
    "rate limit": ["100 per minute", "500 per minute", "1000 per minute", "50 per second"],
    "owning team": ["platform team", "core team", "growth team", "infra team"],
    "max batch size": ["64 items", "128 items", "256 items", "512 items"],
    "API version": ["v1", "v2", "v3", "v4"],
    "test framework": ["pytest", "unittest", "nose2", "hypothesis"],
    "build tool": ["Bazel", "Make", "Gradle", "Cargo"],
    "error format": ["RFC 7807 problem JSON", "plain text", "error codes only", "gRPC status"],
    "secrets store": ["Vault", "AWS Secrets Manager", "SOPS files", "Azure Key Vault"],
}
REASONS = ["after the incident review", "because load doubled", "to match the vendor limit",
           "per the security review", "since the migration finished", "after the cost audit"]
AGENTS = ["claude-code", "codex", "copilot-cli"]
QUERIES = ["what is the {s} now?", "which {s} should I use?"]


def corpus():
    rng = random.Random(SEED)
    topics, notes, t = [], [], 0
    for svc in SERVICES:
        for attr, values in ATTRS.items():
            subject = f"{svc} {attr}"
            key = f"repo/demo/{svc}/{attr.replace(' ', '-').lower()}"
            vals = rng.sample(values, rng.randint(1, 4))
            revs = []
            for v in vals:
                t += 1
                revs.append({"t": t, "value": v, "agent": rng.choice(AGENTS),
                             "text": f"The {subject} is {v}, {rng.choice(REASONS)}."})
            topics.append({"subject": subject, "key": key, "revs": revs})
            for old in vals[:-1]:
                t += 1
                notes.append({"t": t, "topic": len(topics) - 1, "value": old,
                              "text": f"Earlier today we set the {subject} to {old} while testing."})
    return topics, notes


def value_of(text, topic):
    hits = [r["value"] for r in topic["revs"] if re.search(r"(?<![\w.-])" + re.escape(r["value"]) + r"(?![\w-])", text)]
    hits = [h for h in hits if not any(h != o and h in o for o in hits)]
    return hits[0] if len(hits) == 1 else None


def judge(top, topic):
    """top: texts in rank order. current@1: first text about this topic states the current value.
    stale@5: some text about this topic in top 5 states a superseded value."""
    cur = topic["revs"][-1]["value"]
    first = next((x for x in top if topic["subject"] in x), None)
    vals = [value_of(x, topic) for x in top[:5] if topic["subject"] in x]
    return (first is not None and value_of(first, topic) == cur,
            any(v is not None and v != cur for v in vals),
            first is None)

