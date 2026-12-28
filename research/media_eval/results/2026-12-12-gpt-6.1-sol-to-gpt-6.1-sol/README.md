# 2026-12-12-gpt-6.1-sol-to-gpt-6.1-sol

Describe model: gpt-6.1-sol. Answer model: gpt-6.1-sol. Images: 8. Synthetic images, 1 run each. Not a statistical result.

| Answers from | Text questions right | Visual questions right | All |
|---|---|---|---|
| image | 15/15 | 9/9 | 24/24 |
| note | 15/15 | 9/9 | 24/24 |

| Image | Image tokens | Note tokens | Image answers right | Note answers right |
|---|---|---|---|---|
| whiteboard | 954 | 132 | 3/3 | 3/3 |
| slack | 217 | 155 | 3/3 | 3/3 |
| chart | 476 | 106 | 3/3 | 3/3 |
| arch | 503 | 139 | 3/3 | 3/3 |
| receipt | 304 | 138 | 3/3 | 3/3 |
| error | 304 | 157 | 3/3 | 3/3 |
| oncall | 253 | 122 | 3/3 | 3/3 |
| form | 362 | 124 | 3/3 | 3/3 |

Sessions: 24. Premium requests: 24. Errors: 0.
Skipped: 0. Note sessions not run: 0. Errored answer sessions excluded from scoring: 0.

## Read before quoting (hand audit, 2026-12-12)

Every answer and every note was read. No grade changed.

- **Tokens.** The 8 images cost 3,373 input tokens as images and 1,073 as notes: 68% fewer. Per image the note was 1.4x (the small chat screenshot) to 7.2x (the whiteboard photo) smaller.
- **Accuracy didn't separate the arms.** Both got 24 of 24. The questions are too easy to show what a note loses.
- **The describe prompt helped the note.** It asks to keep "every number, name, id, color, highlight and arrow", which is what the visual questions ask. A harder test needs questions the note's writer didn't know about.
- **Small share of a whole session.** Copilot's system prompt is about 15K tokens per model call, so a single session's input barely moves (243,460 vs 241,141 over 8 sessions). The saving matters when images pile up in a long chat, where each turn bills them again, or when many agents read the same image.
- The describe sessions paid the image cost once, plus 158-274 output tokens to write each note.
- Break-even took 2-4 note reads across images, using input tokens only.
  It is the describe image cost divided by the saving per note read, rounded up.
  It excludes note-writing output, fixed prompt input and other session overhead.

| Image | Describe image tokens | Saving per note read | Break-even note reads |
|---|---:|---:|---:|
| whiteboard | 954 | 822 | 2 |
| slack | 217 | 62 | 4 |
| chart | 476 | 370 | 2 |
| arch | 503 | 364 | 2 |
| receipt | 304 | 166 | 2 |
| error | 304 | 147 | 3 |
| oncall | 253 | 131 | 2 |
| form | 362 | 238 | 2 |
