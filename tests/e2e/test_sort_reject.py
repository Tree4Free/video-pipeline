"""Scenario: sorter reject ``SORT_NO_RULE`` with ``unorganized_fallback: false`` (Issue #196)."""

from __future__ import annotations

import copy
from collections.abc import Callable
from pathlib import Path

from api import Api
from inbox import drop
from media import make_video
from scenarios import NAMING_TITLE_ONLY, SORT_REJECT, UNORG, Batch, check_timeline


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

    events = check_timeline(api, video_id, ["verify.completed", "video.rejected"])
    rejected = [e for e in events if e["type"] == "video.rejected"]
    assert rejected[-1]["source"].startswith("sorter@"), rejected[-1]
    assert not any(e["type"].startswith("sort.") for e in events), [e["type"] for e in events]
