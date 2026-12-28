"""The 8 images in images/ and 3 questions each. 1 question per image needs a visual detail, such as a
color, an arrow or a highlight, that a text note may drop. The rest need text that is in the image.

`accept` holds regexes. An answer is right when any of them matches its line, lowercased.
"""

from __future__ import annotations

from dataclasses import dataclass


@dataclass(frozen=True)
class Question:
    text: str
    accept: tuple[str, ...]
    visual: bool = False  # needs a color, shape, arrow or highlight, not text


def _number(pattern: str) -> str:
    separators = r"[.,_/'\u2019-]"
    return rf"(?<!\d)(?<!\d{separators})(?:{pattern})(?!\d|{separators}\d)"


IMAGES: dict[str, tuple[Question, ...]] = {
    "whiteboard": (
        Question("What is the maximum number of rows per batch?", (_number(r"\b175\b"),)),
        Question("Which ticket is cited?", (r"(?<![\w-])vlt-3058(?![\w-])",)),
        Question("What color is the line with the batch limit written in?", (r"\bred\b",), True),
    ),
    "slack": (
        Question("Who posted the message?", (r"\bpriya\b",)),
        Question("Which ticket is cited?", (r"(?<![\w-])pay-9120(?![\w-])",)),
        Question("How many thumbs-up reactions does the message have?", (_number(r"\b4\b"), r"\bfour\b"), True),
    ),
    "chart": (
        Question("Which region has the highest value?", (r"(?<![\w-])eu-west(?![\w-])",)),
        Question("What is the value for ap-south?", (_number(r"\b210\b"),)),
        Question("What color is the tallest bar?", (r"\borange\b",), True),
    ),
    "arch": (
        Question("What sits between API and Worker?", (r"\bqueue\b",)),
        Question("Which box does Worker reach with a dashed arrow?", (r"\bs3\b",), True),
        Question("Which box does Worker reach with a solid arrow?", (r"\bpostgres\b",), True),
    ),
    "receipt": (
        Question("What is the total?", (_number(r"1,?284\.50"),)),
        Question("What is the GST rate?", (_number(r"\b5\s?%"), _number(r"\b5 percent\b"))),
        Question("Are the separator lines solid or dashed?", (r"\bdashed\b", r"\bdotted\b"), True),
    ),
    "error": (
        Question("What HTTP status code came back?", (_number(r"\b503\b"),)),
        Question("What is the trace id?", (r"\b4f9a2c\b",)),
        Question("What color is the 503 status text?", (r"\bred\b",), True),
    ),
    "oncall": (
        Question("Who is primary on Thu?", (r"\bmeera\b",)),
        Question("How many days is Ravi primary?", (_number(r"\b2\b"), r"\btwo\b")),
        Question("Which day's row is highlighted?", (r"\bwed(?:nesday)?\b",), True),
    ),
    "form": (
        Question("Which field shows an error?", (r"\bemail\b",)),
        Question("What does the error message say?", (r"already registered",)),
        Question("Does the Sign up button look enabled or disabled?", (r"\bdisabled\b", r"\bgr[ae]y(?:ed)?\b"), True),
    ),
}
