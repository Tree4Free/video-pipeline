"""ULID-Erzeugung (Crockford-Base32, 48 Bit Zeit + 80 Bit Zufall) ohne Zusatz-Abhängigkeit."""

from __future__ import annotations

import secrets
import time

_ALPHABET = "0123456789ABCDEFGHJKMNPQRSTVWXYZ"


def new_ulid(now_ms: int | None = None) -> str:
    """Neue ULID; `now_ms` (Unix-Millisekunden) nur für Tests."""
    if now_ms is None:
        now_ms = time.time_ns() // 1_000_000
    value = (now_ms << 80) | secrets.randbits(80)
    chars = []
    for _ in range(26):
        chars.append(_ALPHABET[value & 0x1F])
        value >>= 5
    return "".join(reversed(chars))
