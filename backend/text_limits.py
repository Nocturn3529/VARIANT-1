"""Text boundary helpers shared by evidence projections (no runtime state)."""

from __future__ import annotations


def utf8_prefix(raw: bytes, max_bytes: int) -> bytes:
    """Keep complete UTF-8 points at a byte cap without hiding invalid input."""

    candidate = raw[:max(0, int(max_bytes))]
    try:
        candidate.decode("utf-8", errors="strict")
    except UnicodeDecodeError as exc:
        if exc.reason == "unexpected end of data" and exc.end == len(candidate):
            return candidate[:exc.start]
    return candidate


def utf8_suffix(raw: bytes, max_bytes: int) -> bytes:
    """Keep complete UTF-8 points at the end of already encoded text."""

    start = max(0, len(raw) - max(0, int(max_bytes)))
    while start < len(raw) and raw[start] & 0xC0 == 0x80:
        start += 1
    return raw[start:]


_OMISSION = "\n[… {omitted} characters omitted …]\n"


def head_tail_text(text: str, max_chars: int, *, marker: str = _OMISSION) -> str:
    """Fit both ends and a host-defined notice for the missing [start, stop) range."""

    if len(text) <= max_chars:
        return text
    # Reserve enough digits before calculating offsets, even at powers of ten.
    room = max_chars - len(marker.format(omitted=len(text), start=max_chars, stop=len(text)))
    if room < 2 and marker != _OMISSION:
        return head_tail_text(text, max_chars)
    if room < 2:
        marker = "…"
        room = max_chars - len(marker)
    if room <= 0:
        return marker[:max(0, max_chars)]
    tail = max(1, room // 4)
    start, stop = room - tail, len(text) - tail
    return text[:start] + marker.format(omitted=stop - start, start=start, stop=stop) + text[stop:]


def truncated_text(text: str, max_bytes: int, *, marker: str = "\n[Result truncated]") -> tuple[str, int]:
    """A byte-bounded marked preview and the number of original bytes retained."""

    raw = str(text).encode("utf-8", errors="replace")
    cap = max(0, int(max_bytes))
    if len(raw) <= cap:
        return str(text), len(raw)
    label = marker.encode("utf-8")
    if len(label) > cap:
        label = ("…" if cap >= 3 else ".." if cap >= 2 else "." if cap else "").encode("utf-8")
    prefix = utf8_prefix(raw, cap - len(label))
    return prefix.decode("utf-8", errors="replace") + label.decode("utf-8"), len(prefix)
