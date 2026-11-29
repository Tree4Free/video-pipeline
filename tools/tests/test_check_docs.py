"""Tests for tools/check_docs.py: the repository passes; broken links and anchors are found."""

from __future__ import annotations

import importlib.util
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
spec = importlib.util.spec_from_file_location(
    "check_docs", ROOT / "tools" / "check_docs.py"
)
assert spec and spec.loader
check_docs = importlib.util.module_from_spec(spec)
spec.loader.exec_module(check_docs)


def test_repository_docs_have_no_findings() -> None:
    assert check_docs.run(ROOT) == []


def test_broken_file_link_and_anchor_are_reported(tmp_path: Path) -> None:
    (tmp_path / "docs").mkdir()
    (tmp_path / "docs" / "a.md").write_text(
        "# Titel\n\n## Zweiter Abschnitt\n\n"
        "[ok](b.md) [ok-anchor](b.md#hallo-welt) [self](#zweiter-abschnitt)\n"
        "[kaputt](missing.md) [anker](b.md#gibt-es-nicht) [extern](https://example.org/x)\n"
        "`[code](nicht-geprueft.md)`\n\n```\n[block](auch-nicht.md)\n```\n",
        encoding="utf-8",
    )
    (tmp_path / "docs" / "b.md").write_text("# Hallo Welt\n", encoding="utf-8")
    findings = check_docs.run(tmp_path)
    assert len(findings) == 2
    assert any("missing target missing.md" in f for f in findings)
    assert any("missing anchor b.md#gibt-es-nicht" in f for f in findings)


def test_deploy_readme_is_checked_and_duplicate_headings_get_suffix(
    tmp_path: Path,
) -> None:
    (tmp_path / "deploy" / "x").mkdir(parents=True)
    (tmp_path / "deploy" / "x" / "README.md").write_text(
        "# A\n\n## Teil\n\n## Teil\n\n[1](#teil) [2](#teil-1) [3](#teil-2)\n",
        encoding="utf-8",
    )
    findings = check_docs.run(tmp_path)
    assert findings == ["deploy/x/README.md:7: missing anchor #teil-2"]


def test_main_exit_code(tmp_path: Path) -> None:
    (tmp_path / "docs").mkdir()
    (tmp_path / "docs" / "a.md").write_text("[x](nope.md)\n", encoding="utf-8")
    assert check_docs.main(["--root", str(tmp_path)]) == 1
    (tmp_path / "docs" / "a.md").write_text("ok\n", encoding="utf-8")
    assert check_docs.main(["--root", str(tmp_path)]) == 0
