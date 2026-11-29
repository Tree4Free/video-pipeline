from __future__ import annotations

import pytest

from calibration.dataset import DatasetError, Entry, Manifest
from calibration.variants import DEFAULT_VARIANTS, VariantError, build_command, load_variants


def _manifest() -> Manifest:
    def e(id_, src=None, variant=None, expected=None):
        return Entry(id_, f"/x/{id_}", src or id_, variant, "0" * 64, expected)

    return Manifest(
        sources=[e("a"), e("b")],
        negatives=[e("n")],
        variants=[
            e("a__reencode", "a", "reencode", "perceptual"),
            e("a__trim50", "a", "trim50", "partial"),
            e("a__hflip", "a", "hflip", "none"),
            e("b__reencode", "b", "reencode", "perceptual"),
        ],
    )


def test_truth_excludes_none_and_negatives() -> None:
    assert _manifest().truth() == {
        ("a__reencode", "a"): "perceptual",
        ("a__trim50", "a"): "partial",
        ("b__reencode", "b"): "perceptual",
    }


def test_hard_negatives_are_indexed_as_own_sources() -> None:
    m = _manifest()
    assert [e.id for e in m.indexed] == ["a", "b", "n"]
    assert all(e.variant is None and e.source_id == e.id for e in m.indexed)


def test_manifest_roundtrip(tmp_path) -> None:
    m = _manifest()
    m.save(tmp_path / "manifest.json")
    assert Manifest.load(tmp_path / "manifest.json") == m
    with pytest.raises(DatasetError):
        Manifest.from_json("{not json")


def test_default_variants_expectations() -> None:
    expected = {v.name: v.expected for v in DEFAULT_VARIANTS}
    assert expected["hflip"] == "none"
    assert expected["trim50"] == "partial"
    assert len(expected) == 7


def test_build_command_substitutes_half_duration(tmp_path) -> None:
    trim = next(v for v in DEFAULT_VARIANTS if v.name == "trim50")
    cmd = build_command(tmp_path / "s.mp4", tmp_path / "d.mp4", trim, 20.0)
    assert cmd[cmd.index("-t") + 1] == "10.000"
    assert cmd[0] == "ffmpeg" and "-nostdin" in cmd and "-crf" in cmd


def test_load_variants(tmp_path) -> None:
    f = tmp_path / "v.toml"
    f.write_text('[[variant]]\nname = "x"\nffmpeg_args = ["-vf", "hflip"]\nexpected = "none"\n')
    assert load_variants(f)[0].name == "x"
    f.write_text('[[variant]]\nname = "x"\nffmpeg_args = []\nexpected = "maybe"\n')
    with pytest.raises(VariantError, match="expected"):
        load_variants(f)
