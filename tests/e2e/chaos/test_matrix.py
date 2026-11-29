"""README and matrix must agree; matrix sanity (no docker needed)."""

from __future__ import annotations

from pathlib import Path

from chaos.matrix import SCENARIOS, render_table
from chaos.phases import ORDER

README = Path(__file__).with_name("README.md")
START, END = "<!-- matrix:start -->", "<!-- matrix:end -->"


def test_readme_table_matches_matrix() -> None:
    text = README.read_text(encoding="utf-8")
    table = text.split(START, 1)[1].split(END, 1)[0].strip("\n") + "\n"
    assert table == render_table(), "README matrix differs; paste render_table() between markers"


def test_matrix_is_consistent() -> None:
    ids = [s.id for s in SCENARIOS]
    assert len(ids) == len(set(ids))
    for s in SCENARIOS:
        assert s.fault in {"kill", "restart", "disconnect", "block_data"}
        assert set(s.phase) <= set(ORDER), s
        assert (s.fault in {"disconnect", "block_data"}) == (s.seconds > 0), s
    # every fault kind of the issue is covered
    assert {s.fault for s in SCENARIOS} == {"kill", "restart", "disconnect", "block_data"}
    assert {"analyzer", "hash-worker", "matcher", "encoder", "sorter", "catalog"} <= {
        s.target for s in SCENARIOS
    }
