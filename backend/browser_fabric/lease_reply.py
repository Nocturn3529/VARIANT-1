from __future__ import annotations

import json
import re
from urllib.parse import urlsplit

from .models import BrowserUnavailable


_UNCONFIRMED = "Cannot verify the cloud browser session. Check its status with the provider."
_ENDED = {"stopped", "destroyed", "completed", "timed_out", "error"}
_RUNNING = {"active", "running", "ready", "connected", "live"}


def _distinct(pairs):
    value = dict(pairs)
    if len(pairs) != len(value):
        raise ValueError
    return value


def decode(body):
    try:
        value = json.loads(body.decode("utf-8"), object_pairs_hook=_distinct)
    except (UnicodeError, ValueError, RecursionError):
        raise BrowserUnavailable(_UNCONFIRMED) from None
    validate(value)
    return value


def validate(row, project=None, *, require_project=False):
    if not isinstance(row, dict) or row.get("success", True) is not True or row.get("error") is not None:
        raise BrowserUnavailable(_UNCONFIRMED)
    if project and (require_project or "projectId" in row) and row.get("projectId") != project:
        raise BrowserUnavailable(_UNCONFIRMED)


def running(row):
    status = row.get("status", "active")
    if not isinstance(status, str) or status.lower() not in _RUNNING | _ENDED:
        raise BrowserUnavailable(_UNCONFIRMED)
    return status.lower() in _RUNNING


def find_session(row, provider, identifier, project, proved):
    validate(row)
    if provider == "firecrawl":
        sessions = row.get("sessions")
        if not isinstance(sessions, list) or not all(isinstance(s, dict) for s in sessions):
            raise BrowserUnavailable(_UNCONFIRMED)
        matches = [s for s in sessions if s.get("id") == identifier]
        if len(matches) != 1:
            raise BrowserUnavailable(_UNCONFIRMED)
        row = matches[0]
    validate(row, project, require_project=not proved)
    if row.get("id") != identifier:
        raise BrowserUnavailable(_UNCONFIRMED)
    return row if running(row) else None


def released(row, provider, identifier, project):
    validate(row, project)
    if row.get("id", identifier) != identifier:
        raise BrowserUnavailable(_UNCONFIRMED)
    if "status" not in row:
        return provider == "firecrawl" and row.get("success") is True
    return not running(row) and row["status"].lower() != "error" and row.get("id") == identifier


def endpoint(row, definition):
    value = row.get(definition["url"])
    if (not isinstance(value, str) or not re.fullmatch(r"wss://[!-~]{1,16378}", value)
            or "\\" in value or "#" in value):
        raise BrowserUnavailable(_UNCONFIRMED)
    try:
        url = urlsplit(value)
        if url.port not in (None, 443):
            raise BrowserUnavailable(_UNCONFIRMED)
    except ValueError:
        raise BrowserUnavailable(_UNCONFIRMED) from None
    domain = definition["base"].removeprefix("https://api.")
    name = url.hostname or ""
    if (not re.fullmatch(r"[a-zA-Z0-9.-]+(?::443)?", url.netloc)
            or not (name == domain or name.endswith("." + domain))
            or not all(1 <= len(s) <= 63 and not s.startswith("-") and not s.endswith("-")
                       for s in name.split("."))):
        raise BrowserUnavailable(_UNCONFIRMED)
    return value
