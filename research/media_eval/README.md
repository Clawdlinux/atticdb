# media_eval

Can an agent answer from a text note another session wrote about an image, and what does it save?
This is test B from [the 2026-12-12 plan](https://github.com/Clawdlinux/atticdb/blob/75f5022/docs/plans/2026-12-12-media-handoff.md).

Python 3, standard library only. Tests use pytest and never start `copilot`.

## What it does

1. **Describe.** For each image in `images/`, 1 Copilot CLI session opens it with `view` and writes a note of at most 120 words: "Keep every number, name, id, color, highlight and arrow."
2. **Answer.** For each image, 2 sessions answer the same 3 questions from `questions.py`:
   - `image`: the session opens the PNG.
   - `note`: the session opens the note, saved as `<image>.md`. The PNG isn't there.

Both answer sessions read 1 file with the same tool and the same prompt. Only the file differs.

1 question per image needs a visual detail: a color, an arrow style, a highlight or a count of icons. A note is most likely to drop those.

The images are synthetic, rendered from HTML with headless Chrome: a whiteboard photo, a chat screenshot, a bar chart, an architecture diagram, a receipt, a terminal error, an on-call table and a sign-up form.

## Measures

- **Right answers**, per arm, split into text and visual questions. An answer is right when 1 of the question's `accept` regexes matches its numbered line.
- **Content tokens**: what the file costs as model input. Copilot logs a `session.usage_record` per model call. The cost is the input tokens after the view, minus the first call's input and output tokens. It is empty unless the first turn's only tool was a view of 1 file.
- Premium requests, seconds and errors per session.
- Errored answers are not scored. A failed describe skips the note arm. The summary reports both kinds of skips.
- Break-even is the describe image cost divided by the input-token saving per note read, rounded up.
  It excludes note-writing output and other session overhead.

## Isolation

Each session gets a new temp work dir and an empty `COPILOT_HOME`. Copilot's login is in the OS keychain, so it works there.
Every `COPILOT_*`, `GH_*` and `GITHUB_*` variable is dropped. Both dirs are deleted after the session.

## Run

```sh
python3 -m research.media_eval --model gpt-6.1-sol --max-sessions 24 --dry-run
python3 -m research.media_eval --model gpt-6.1-sol --max-sessions 24
python3 -m research.media_eval --describe-model <id> --model <id> --max-sessions 24   # notes by 1 model, answers by another
PYTEST_DISABLE_PLUGIN_AUTOLOAD=1 python3 -m pytest research/media_eval/tests -q
```

A run needs 3 sessions per image. `--max-sessions` is required, and a run that needs more is refused.
Each session costs 1 Copilot premium request on `gpt-6.1-sol`.

Results go to `results/<date>-<describe model>-to-<answer model>/`: `answers.csv`, `sessions.csv`, the notes and a `README.md` summary.
A run refuses to overwrite an existing result directory.
Any recorded session error makes the run exit nonzero.

## Limits

- Synthetic images with crisp text. Photos, handwriting and dense screenshots will be harder.
- 1 run per image, so differences of 1 or 2 answers are noise.
- Copilot CLI only. Claude Code and Codex weren't available on 2026-12-12.
