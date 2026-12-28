# Media and cross-agent handoff tests

Date: 2026-12-12. The owner picked A, then C, then B.

## Why

AtticDB's handoff tests covered text decisions only, and only Claude Code with Codex or Copilot CLI.
The owner wants to know 2 things:
- Does shared context reach another agent with no help from the user?
- Does that work when the context came from an image?

## Approaches

| | What | Status on 2026-12-12 |
|---|---|---|
| A | handoff_eval gets image cases M1 and M2, and more agents | Built. Run on Copilot to Copilot |
| C | A with 5 reps, every direction among the agents that run | Blocked: see below |
| B | media_eval: answer from the image vs from a text note | Built. Run on Copilot |

A came first because it reuses handoff_eval's isolation and grading, and answers the owner's question directly.
C turns A into a number worth posting. B measures what a note saves and loses on its own.

## Agents

| Agent | Status |
|---|---|
| Copilot CLI 1.0.105 | Works. Reads PNGs with `view` |
| Claude Code 2.1.333 | The eval login expired. `CLAUDE_CONFIG_DIR=~/.cache/atticdb-setup-eval/claude claude auth login` |
| Codex 0.147 | Usage limit until 2026-12-29 14:09 |
| Gemini CLI 0.29.7 | Google refuses the free login: "no longer supported for Gemini Code Assist for individuals". Needs a paid API key and a budget |

Gemini isn't added to handoff_eval. That needs isolation work (`GEMINI_CLI_HOME`, its stream parser, its memory) and a login that works.

## C, when the logins are back

```sh
python3 -m research.handoff_eval --check
python3 -m research.handoff_eval --cases H1,H3,H4,M1,M2 --arms native,atticdb \
    --directions claude-code:codex,codex:claude-code,claude-code:copilot,copilot:claude-code,codex:copilot,copilot:codex \
    --reps 5 --claude-model claude-opus-5-5 --codex-model gpt-5.6-terra --copilot-model gpt-6.1-sol \
    --max-sessions 600 --out research/handoff_eval/results/<date>-c.csv
```

That is 5 cases, 2 arms, 6 directions and 5 reps: 300 runs and 600 sessions.
Run it in slices per direction, so 1 quota running out stops 1 slice, not the batch.
Fix #259 first: Codex as reader drops the reason, so a C number with Codex reading would mostly measure that.

## Not in scope

- A converter or a model inside AtticDB. 0009 keeps models out of the store.
- Real user screenshots. They can hold private data.
