import os
import unicodedata

import pytest

from hash_service.runtime import PathError, StorageRoot, is_nfc, nfc, validate_logical
from hash_service.runtime.paths import (
    AbsolutePath,
    EmptyPath,
    InvalidComponent,
    NotNfc,
    OutsideRoot,
    ParentDir,
)


@pytest.fixture
def root(tmp_path):
    return StorageRoot(tmp_path)


@pytest.mark.parametrize(
    ("path", "error"),
    [
        ("../x", ParentDir),
        ("a/../b", ParentDir),
        ("/etc/passwd", AbsolutePath),
        ("\\\\server\\share", AbsolutePath),
        ("C:/x", AbsolutePath),
        ("a//b", InvalidComponent),
        ("a/./b", InvalidComponent),
        ("a/", InvalidComponent),
        ("", EmptyPath),
        ("a\0b", InvalidComponent),
        ("a\\b", InvalidComponent),
        (unicodedata.normalize("NFD", "work/Müller.mkv"), NotNfc),
    ],
)
def test_rejects_attacks(path, error):
    with pytest.raises(error):
        validate_logical(path)


def test_accepts_nfc_umlaut_and_normalizes():
    validate_logical("work/Müller/original.mkv")
    nfd = unicodedata.normalize("NFD", "Müller")
    assert not is_nfc(nfd) and nfc(nfd) == "Müller"


def test_roundtrip(root, tmp_path):
    physical = root.to_physical("work/abc/original.mkv")
    assert physical == tmp_path.resolve() / "work" / "abc" / "original.mkv"
    assert root.to_logical(physical) == "work/abc/original.mkv"


def test_to_logical_outside_and_sibling_prefix(root, tmp_path):
    with pytest.raises(OutsideRoot):
        root.to_logical("/etc/passwd")
    sibling = tmp_path.parent / (tmp_path.name + "2") / "x"
    with pytest.raises(OutsideRoot):
        root.to_logical(sibling)


def test_root_must_be_absolute():
    with pytest.raises(PathError):
        StorageRoot("relative/dir")


@pytest.mark.skipif(os.name != "posix", reason="Symlinks")
def test_resolve_existing_detects_symlink_escape(root, tmp_path_factory):
    outside = tmp_path_factory.mktemp("outside")
    (outside / "secret.txt").write_text("x")
    (root.root / "link").symlink_to(outside)
    with pytest.raises(OutsideRoot):
        root.resolve_existing("link/secret.txt")
    (root.root / "ok.txt").write_text("y")
    assert root.resolve_existing("ok.txt") == root.root / "ok.txt"
