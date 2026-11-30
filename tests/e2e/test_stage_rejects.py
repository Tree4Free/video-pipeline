"""Scenarios: REJECTED by the hash, encode and verify stage (Issue #181).

Hash and verify use dev fault hooks (marker in the file name, ``VP_DEV_FAULTS=1``, encoder
additionally the ``dev-faults`` feature); the encode failure needs no hook, only the seed
profile ``test-broken`` selected by a profile rule for 322 px wide videos.
"""

from __future__ import annotations

from pathlib import Path

from api import Api
from scenarios import REJECT_ENCODE, REJECT_HASH, REJECT_VERIFY, Batch, check_timeline
from test_rejects import _reject


def _stage_reject(api: Api, data_dir: Path, name: str, reason: str, failed_event: str) -> None:
    reject = _reject(api, data_dir, name, reason)
    assert reject["video_id"] is not None, reject
    assert reject["file_path"].startswith(f"rejected/{reject['video_id']}/"), reject["file_path"]
    check_timeline(api, reject["video_id"], ["video.probed", failed_event, "video.rejected"])


def test_hash_failed(api: Api, data_dir: Path, batch: Batch) -> None:
    reject = _reject(api, data_dir, REJECT_HASH, "HASH_FAILED")
    check_timeline(api, reject["video_id"], ["video.probed", "hash.requested", "video.rejected"])


def test_encode_failed(api: Api, data_dir: Path, batch: Batch) -> None:
    _stage_reject(api, data_dir, REJECT_ENCODE, "ENCODE_FAILED", "encode.failed")


def test_verify_failed(api: Api, data_dir: Path, batch: Batch) -> None:
    _stage_reject(api, data_dir, REJECT_VERIFY, "VERIFY_FAILED", "verify.failed")
