"""Scenario: REJECTED by the hash stage (Issue #181).

The hash failure uses a dev fault hook (marker in the file name, ``VP_DEV_FAULTS=1``).
Encode and verify failures no longer reject a video since v0.7: the library file stays valid
and only ``encode_status`` becomes ``FAILED`` (see ``test_encode.py``).
"""

from __future__ import annotations

from pathlib import Path

import pytest

from api import Api
from scenarios import REJECT_HASH, Batch, check_timeline
from test_rejects import _reject


@pytest.mark.xfail(reason="#428: a HASH_FAILED file stays in work/", strict=True)
def test_hash_failed(api: Api, data_dir: Path, batch: Batch) -> None:
    reject = _reject(api, data_dir, REJECT_HASH, "HASH_FAILED")
    assert reject["video_id"] is not None, reject
    ulid = api.get_video(reject["video_id"])["correlation_id"]
    assert reject["file_path"].startswith(f"rejected/{ulid}/"), reject["file_path"]
    # `hash.requested` lives in VP_HASH and does not reach the catalog (Design-Doc 10)
    check_timeline(api, reject["video_id"], ["video.probed", "video.rejected"])
