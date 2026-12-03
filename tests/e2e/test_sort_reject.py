"""Scenario: sorter reject ``SORT_NO_RULE`` with ``unorganized_fallback: false`` (Issue #196)."""

from __future__ import annotations

import copy
from collections.abc import Callable
from pathlib import Path

from api import Api
from inbox import drop
from media import make_video
from scenarios import (
    NAMING_TITLE_ONLY,
    SORT_REJECT,
    SORT_REJECT_RETRY,
    UNORG,
    Batch,
    check_timeline,
)


def test_sort_no_rule_reject(
    api: Api,
    data_dir: Path,
    batch: Batch,
    tmp_path: Path,
    restore_settings: Callable[[str, dict], None],
) -> None:
    # The setting is global: the batch videos without an artist must reach UNORGANIZED first.
    for name in (UNORG, NAMING_TITLE_ONLY):
        api.wait_for_status(name, {"UNORGANIZED"}, 600)

    value = copy.deepcopy(api.get_setting("sorter")[0]["value"])
    value["unorganized_fallback"] = False
    restore_settings("sorter", value)  # restored after the test, even on failure

    drop(make_video(tmp_path / "sort-reject.mp4", seconds=8, seed=260), data_dir, SORT_REJECT)
    reject = api.wait_for(
        lambda: next(iter(api.rejects_for(SORT_REJECT)), None), 600, f"reject for {SORT_REJECT}"
    )
    assert reject["reason_code"] == "SORT_NO_RULE", reject
    assert reject["resolved"] is None
    video_id = reject["video_id"]
    assert video_id is not None, reject
    assert reject["file_path"].startswith(f"rejected/{video_id}/"), reject["file_path"]
    assert (data_dir / reject["file_path"]).is_file()
    assert api.get_video(video_id)["status"] == "REJECTED"

    # nothing in _Unsortiert (the original staying in work/ is covered by the sorter tests)
    unsorted = [p.name for p in (data_dir / "library" / "_Unsortiert").glob("*")]
    assert not any(n.startswith("E2E Sort Reject") for n in unsorted), unsorted

    events = check_timeline(api, video_id, ["sort.requested", "video.rejected"])
    rejected = [e for e in events if e["type"] == "video.rejected"]
    assert rejected[-1]["source"].startswith("sorter@"), rejected[-1]
    types = [e["type"] for e in events]
    assert "sort.completed" not in types and "sort.unorganized" not in types, types

    # Retry while no rule matches (#212): rejected again, the old reject is RETRIED.
    old_reject_id = reject["id"]
    api.retry_reject(old_reject_id)
    new_reject = api.wait_for(
        lambda: next(iter(api.rejects_for(SORT_REJECT, resolved="open")), None),
        120,
        "new open reject after retry",
    )
    assert new_reject["id"] != old_reject_id, new_reject
    assert new_reject["reason_code"] == "SORT_NO_RULE", new_reject
    assert (data_dir / new_reject["file_path"]).is_file()
    assert [r["resolved"] for r in api.rejects_for(SORT_REJECT) if r["id"] == old_reject_id] == [
        "RETRIED"
    ]

    # Trash: the original travels along as its own entry.
    original = next(iter((data_dir / "work" / str(video_id)).glob("*")), None)
    assert original is not None, "original should still be in work/"
    api.trash_reject(new_reject["id"])
    api.wait_for(
        lambda: (
            {t["kind"] for t in api.trash() if t["video_id"] == video_id} >= {"reject", "original"}
        ),
        60,
        "trash entries kind reject and original",
    )
    assert not (data_dir / new_reject["file_path"]).exists()
    assert not original.exists(), "original must have left work/"


def test_sort_reject_retry_sorts_when_fallback_is_enabled(
    api: Api,
    data_dir: Path,
    batch: Batch,
    tmp_path: Path,
    restore_settings: Callable[[str, dict], None],
) -> None:
    for name in (UNORG, NAMING_TITLE_ONLY):
        api.wait_for_status(name, {"UNORGANIZED"}, 600)
    value = copy.deepcopy(api.get_setting("sorter")[0]["value"])
    value["unorganized_fallback"] = False
    restore_settings("sorter", value)

    drop(
        make_video(tmp_path / "sort-reject-retry.mp4", seconds=8, seed=261),
        data_dir,
        SORT_REJECT_RETRY,
    )
    reject = api.wait_for(
        lambda: next(iter(api.rejects_for(SORT_REJECT_RETRY)), None), 600, "sort reject"
    )
    assert reject["reason_code"] == "SORT_NO_RULE", reject
    video_id = reject["video_id"]

    value["unorganized_fallback"] = True
    restore_settings("sorter", value)
    api.retry_reject(reject["id"])
    api.wait_for_status(SORT_REJECT_RETRY, {"UNORGANIZED"}, 120)
    assert not (data_dir / reject["file_path"]).exists(), "file must have left rejected/"
    assert api.rejects_for(SORT_REJECT_RETRY)[0]["resolved"] == "RETRIED"
    check_timeline(api, video_id, ["sort.requested", "video.rejected", "sort.unorganized"])
