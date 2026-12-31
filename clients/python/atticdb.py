"""Public imports for the installed package."""

try:
    from atticdb_client import (
        Client, Conflict, Error, HTTP402, NotCommitted, OutcomeUnknown, RateLimited,
        TooLarge, Unauthorized,
    )
except ImportError as error:
    if error.name != "atticdb_client" or not error.path:
        raise
    raise ImportError(f"Remove the old client copy at {error.path}, then retry.") from None

__all__ = [
    "Client", "Conflict", "Error", "HTTP402", "NotCommitted", "OutcomeUnknown",
    "RateLimited", "TooLarge", "Unauthorized",
]
