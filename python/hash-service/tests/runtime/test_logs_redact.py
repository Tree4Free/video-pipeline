"""Masking of log records: shared test vector with Rust (`redact_cases.json`)."""

from __future__ import annotations

import json
from pathlib import Path

import pytest

from hash_service.runtime.logs import (
    REDACTED,
    is_sensitive_key,
    redact_text,
    truncate_chars,
)

VECTOR = Path(__file__).resolve().parents[4] / "crates/common/tests/data/redact_cases.json"
CASES = json.loads(VECTOR.read_text(encoding="utf-8"))


def test_redacted_value_matches_vector():
    assert CASES["redacted_value"] == REDACTED


@pytest.mark.parametrize("case", CASES["keys"], ids=lambda c: c["name"])
def test_shared_vector_keys(case):
    assert is_sensitive_key(case["name"]) is case["sensitive"]


@pytest.mark.parametrize("case", CASES["texts"], ids=lambda c: repr(c["input"])[:40])
def test_shared_vector_texts(case):
    assert redact_text(case["input"]) == case["expected"]


def test_bearer_at_end_of_text_is_not_replaced():
    # Same loop bound as Rust (`i + 6 < len`).
    assert redact_text("Bearer") == "Bearer"
    assert redact_text("Bearer ") == "Bearer "


def test_whitespace_follows_rust_definition():
    # U+001F is whitespace for Python's `str.isspace`, but not for Rust's `char::is_whitespace`.
    assert redact_text("Bearer abc\x1fdef x") == "Bearer *** x"
    assert redact_text("Bearer abc　def") == "Bearer ***　def"


def test_non_ascii_before_keyword_is_word_start():
    assert redact_text("ébearer tok") == "éBearer ***"


def test_truncate_chars_counts_code_points():
    assert truncate_chars("abc", 3) == "abc"
    assert truncate_chars("abcd", 3) == "ab…"
    assert truncate_chars("äöüß", 3) == "äö…"
    assert truncate_chars("😀😀😀😀", 4) == "😀😀😀😀"
    assert truncate_chars("😀😀😀😀😀", 4) == "😀😀😀…"
