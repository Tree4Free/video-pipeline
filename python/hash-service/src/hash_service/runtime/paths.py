"""Logische ↔ physische Pfade (Design-Doc 3.3), gleiche Regeln wie `vp-common::paths`."""

from __future__ import annotations

import unicodedata
from pathlib import Path, PurePosixPath

from pydantic import ValidationError

from hash_service.models import LogicalPath


class PathError(Exception):
    """Basisklasse für Pfadfehler."""


class AbsolutePath(PathError):
    pass


class ParentDir(PathError):
    pass


class EmptyPath(PathError):
    pass


class InvalidComponent(PathError):
    pass


class NotNfc(PathError):
    pass


class OutsideRoot(PathError):
    pass


def nfc(s: str) -> str:
    return unicodedata.normalize("NFC", s)


def is_nfc(s: str) -> bool:
    return unicodedata.is_normalized("NFC", s)


def validate_logical(s: str) -> None:
    if not s:
        raise EmptyPath("path is empty")
    if s[0] in "/\\" or (len(s) >= 2 and s[1] == ":"):
        raise AbsolutePath(s)
    for seg in s.split("/"):
        if seg in ("", "."):
            raise InvalidComponent(seg)
        if seg == "..":
            raise ParentDir(s)
        if "\0" in seg or "\\" in seg:
            raise InvalidComponent(seg)
        if not is_nfc(seg):
            raise NotNfc(seg)
    try:
        LogicalPath.model_validate(s)
    except ValidationError as e:
        raise InvalidComponent(str(e)) from e


class StorageRoot:
    """Wurzel des Speichers (`/data` im Container)."""

    def __init__(self, root: str | Path) -> None:
        root = Path(root)
        if not root.is_absolute():
            raise AbsolutePath(f"storage_root muss absolut sein: {root}")
        self.root = root.resolve(strict=True)

    def to_physical(self, logical: str) -> Path:
        validate_logical(logical)
        return self.root.joinpath(*logical.split("/"))

    def to_logical(self, physical: str | Path) -> str:
        try:
            rest = PurePosixPath(Path(physical).relative_to(self.root).as_posix())
        except ValueError:
            raise OutsideRoot(str(physical)) from None
        if ".." in rest.parts:
            raise ParentDir(str(physical))
        logical = rest.as_posix()
        validate_logical(logical)
        return logical

    def resolve_existing(self, logical: str) -> Path:
        canon = self.to_physical(logical).resolve(strict=True)
        if not canon.is_relative_to(self.root):
            raise OutsideRoot(str(canon))
        return canon
