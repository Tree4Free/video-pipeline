from __future__ import annotations

import shutil

import pytest


def pytest_collection_modifyitems(config, items):  # noqa: ANN001
    """`native` tests need ffmpeg/ffprobe and the `hashing` extra; skip them otherwise."""
    reason = None
    if shutil.which("ffmpeg") is None or shutil.which("ffprobe") is None:
        reason = "ffmpeg/ffprobe not found"
    else:
        try:
            import faiss  # noqa: F401
            import pdqhash  # noqa: F401
        except ImportError:
            reason = "extra `hashing` not installed"
    if reason:
        skip = pytest.mark.skip(reason=reason)
        for item in items:
            if "native" in item.keywords:
                item.add_marker(skip)
