"""Scenario: REJECTED (TOO_SHORT) -> setting changed -> retry -> STORED."""

from __future__ import annotations

import copy
from collections.abc import Callable
from pathlib import Path

import pytest

from api import Api
from scenarios import REJECT_SHORT, RETRY_SHORT, Batch, check_timeline


# Not run: no service handles `vp.job.retry` with `stage: probe` yet, so the test would only
# wait into its 600 s timeout and use up the E2E time budget. Remove the marker with #427.
@pytest.mark.xfail(reason="#427: retry of analyzer rejects is not implemented", run=False)
def test_retry_after_lowering_min_duration(
    api: Api,
    data_dir: Path,
    batch: Batch,
    restore_settings: Callable[[str, dict], None],
) -> None:
    reject = api.wait_for(
        lambda: next(iter(api.rejects_for(RETRY_SHORT)), None), 300, "TOO_SHORT reject"
    )
    assert reject["reason_code"] == "TOO_SHORT"
    # the setting is global: let the other short file run into its reject first
    api.wait_for(lambda: api.rejects_for(REJECT_SHORT), 300, f"reject for {REJECT_SHORT}")

    value = copy.deepcopy(api.get_setting("analyzer")[0]["value"])
    value["probe"]["min_duration_s"] = 0.5
    restore_settings("analyzer", value)  # restored after the test, even on failure

    api.retry_reject(reject["id"])
    stored = api.wait_for_status(RETRY_SHORT, {"STORED"}, 600, tolerate={"REJECTED"})

    assert (data_dir / stored["stored_path"]).is_file()
    assert api.rejects_for(RETRY_SHORT)[0]["resolved"] == "RETRIED"
    check_timeline(api, stored["id"], ["video.rejected", "sort.requested", "sort.completed"])
