"""Scenarios: optional encoding after the sort (Design-Doc 5.6, 6.8, 7.6, 10).

A video is stored first (``STORED`` before any encode) and encoded afterwards: by the rules
of ``encode_policy`` in the dev seed (``skip_codecs: [av1, h264]``, so only the MPEG-4 input
qualifies) or manually via ``POST /videos/encode``. The encoded file replaces the library
file in place, the previous one goes to the trash. Encode and verify failures only set
``encode_status`` to ``FAILED``; the video stays in the library.
"""

from __future__ import annotations

import time
from pathlib import Path

from api import Api
from media import video_codec
from scenarios import (
    BLOAT_PROFILE,
    DEFAULT_PROFILE,
    ENC_EXCLUDE,
    ENC_MANUAL,
    ENC_NO_RULE,
    ENC_REENCODE,
    ENC_RULE,
    ENC_SKIP,
    ENCODE_FAIL,
    ENCODE_RETRY,
    REENCODE_PATH,
    STORED_TAIL,
    VERIFY_FAIL,
    Batch,
    check_timeline,
)

ENCODE_TIMEOUT = 600.0


def _types(api: Api, video_id: int) -> list[str]:
    return [e["type"] for e in api.timeline(video_id)]


def _stored(api: Api, name: str, *, library: bool = False) -> dict:
    """Wait until the video is in the library (``STORED``; ``UNORGANIZED`` too if ``library``)."""
    states = {"STORED", "UNORGANIZED"} if library else {"STORED"}
    return api.wait_for_status(name, states, 600)


def test_rule_encodes_after_store(api: Api, data_dir: Path, batch: Batch) -> None:
    stored = _stored(api, ENC_RULE)
    assert (data_dir / stored["stored_path"]).is_file()

    done = api.wait_for_encode_status(stored["id"], {"DONE"}, ENCODE_TIMEOUT)

    # replaced in place: same path, now AV1
    assert done["status"] == "STORED"
    assert done["stored_path"] == stored["stored_path"]
    assert stored["stored_path"].endswith(".mp4")
    library_file = data_dir / done["stored_path"]
    assert library_file.is_file()
    assert video_codec(library_file) == "av1"
    # the sort comes first, the encode follows (sort.completed before encode.scheduled)
    events = check_timeline(api, done["id"], [*STORED_TAIL, *REENCODE_PATH])
    scheduled = next(e for e in events if e["type"] == "encode.scheduled")
    assert scheduled["data"]["reason"] == "rule", scheduled
    # the previous file is in the trash, nothing is deleted
    entry = api.wait_for(
        lambda: next(iter(api.trash_for(done["id"], "original")), None), 60, "trash entry original"
    )
    assert (data_dir / entry["path"]).is_file()


def test_no_rule_stays_unencoded(api: Api, data_dir: Path, batch: Batch) -> None:
    # The rule video is done, so the analyzer has long decided on this one (same batch).
    api.wait_for_encode_status(_stored(api, ENC_RULE)["id"], {"DONE"}, ENCODE_TIMEOUT)
    video = _stored(api, ENC_NO_RULE)
    time.sleep(10)  # a not-event: give a wrongly scheduled encode time to show up

    video = api.get_video(video["id"])
    assert video["status"] == "STORED"
    assert video["encode_status"] == "NONE"
    assert "encode.scheduled" not in _types(api, video["id"])
    assert video_codec(data_dir / video["stored_path"]) == "h264"


def test_manual_encode(api: Api, data_dir: Path, batch: Batch) -> None:
    stored = _stored(api, ENC_MANUAL)
    assert video_codec(data_dir / stored["stored_path"]) == "h264"
    assert stored["encode_status"] == "NONE"

    result = api.select_encode([stored["id"]], "queue")
    assert len(result["items"]) == 1 and result["skipped"] == [], result
    done = api.wait_for_encode_status(stored["id"], {"DONE"}, ENCODE_TIMEOUT)

    assert done["stored_path"] == stored["stored_path"]
    assert video_codec(data_dir / done["stored_path"]) == "av1"
    events = check_timeline(
        api, done["id"], ["sort.completed", "encode.select", "encode.scheduled", *REENCODE_PATH[1:]]
    )
    scheduled = next(e for e in events if e["type"] == "encode.scheduled")
    assert scheduled["data"]["reason"] == "manual", scheduled
    assert api.trash_for(done["id"], "original")

    # an encoded video is only queued again when confirmed
    again = api.select_encode([stored["id"]], "queue")
    assert again["items"] == []
    assert again["skipped"] == [{"video_id": stored["id"], "reason": "reencode_not_confirmed"}]


def test_manual_encode_not_smaller_is_skipped(api: Api, data_dir: Path, batch: Batch) -> None:
    stored = _stored(api, ENC_SKIP)
    library_file = data_dir / stored["stored_path"]
    size_before = library_file.stat().st_size

    # `test-bloat` (near-lossless) makes the result larger than the source: NOT_SMALLER
    result = api.select_encode([stored["id"]], "queue", profile=BLOAT_PROFILE)
    assert len(result["items"]) == 1, result
    skipped = api.wait_for_encode_status(stored["id"], {"SKIPPED"}, ENCODE_TIMEOUT)

    assert skipped["status"] == "STORED"
    assert skipped["stored_path"] == stored["stored_path"]
    assert library_file.stat().st_size == size_before
    assert video_codec(library_file) == "h264"
    events = check_timeline(api, skipped["id"], ["encode.scheduled", "encode.skipped"])
    assert next(e for e in events if e["type"] == "encode.skipped")["data"]["reason"] == (
        "NOT_SMALLER"
    )
    assert not [
        e
        for e in events
        if e["type"] == "library.reencoded" and e["data"].get("outcome") == "applied"
    ]
    assert api.trash_for(skipped["id"], "original") == []

    # A skipped video can be queued again (SKIPPED -> QUEUED); the default profile is smaller.
    api.select_encode([stored["id"]], "queue")
    api.wait_for_encode_status(stored["id"], {"DONE"}, ENCODE_TIMEOUT, tolerate={"SKIPPED"})
    assert video_codec(library_file) == "av1"


def test_exclude_and_include(api: Api, data_dir: Path, batch: Batch) -> None:
    stored = _stored(api, ENC_EXCLUDE)

    result = api.select_encode([stored["id"]], "exclude")
    assert len(result["items"]) == 1, result
    api.wait_for_encode_status(stored["id"], {"EXCLUDED"}, 60)
    again = api.select_encode([stored["id"]], "exclude")
    assert again["skipped"] == [{"video_id": stored["id"], "reason": "already_excluded"}]

    api.select_encode([stored["id"]], "include")
    video = api.wait_for_encode_status(stored["id"], {"NONE"}, 60, tolerate={"EXCLUDED"})
    # H.264 does not meet the rules: including it schedules nothing
    time.sleep(5)
    assert api.get_video(video["id"])["encode_status"] == "NONE"
    assert "encode.scheduled" not in _types(api, video["id"])
    assert video_codec(data_dir / video["stored_path"]) == "h264"


def _failed(api: Api, data_dir: Path, name: str, failed_event: str) -> None:
    stored = _stored(api, name, library=True)
    failed = api.wait_for_encode_status(stored["id"], {"FAILED"}, ENCODE_TIMEOUT)

    # the library file stays valid, no reject, the original MPEG-4 file is untouched
    assert failed["status"] in {"STORED", "UNORGANIZED"}
    assert failed["stored_path"] == stored["stored_path"]
    assert video_codec(data_dir / failed["stored_path"]) == "mpeg4"
    assert api.rejects_for(name) == []
    assert api.trash_for(failed["id"], "original") == []
    events = check_timeline(api, failed["id"], ["sort.completed", "encode.scheduled", failed_event])
    final = [e for e in events if e["type"] == failed_event][-1]
    assert final["data"]["will_retry"] is False, final


def test_encode_failed(api: Api, data_dir: Path, batch: Batch) -> None:
    # 322 px wide: a profile rule selects the always failing profile `test-broken`
    _failed(api, data_dir, ENCODE_FAIL, "encode.failed")


def test_verify_failed(api: Api, data_dir: Path, batch: Batch) -> None:
    # the dev fault hook truncates the encoded file, so the verification fails
    _failed(api, data_dir, VERIFY_FAIL, "verify.failed")


def test_confirmed_reencode(api: Api, data_dir: Path, batch: Batch) -> None:
    stored = _stored(api, ENC_REENCODE)
    done = api.wait_for_encode_status(stored["id"], {"DONE"}, ENCODE_TIMEOUT)
    library_file = data_dir / done["stored_path"]
    assert video_codec(library_file) == "av1"
    size_before = library_file.stat().st_size

    # DONE -> QUEUED needs the confirmation; `test-bloat` makes the outcome deterministic
    result = api.select_encode(
        [stored["id"]], "queue", profile=BLOAT_PROFILE, confirm_reencode=True
    )
    assert len(result["items"]) == 1 and result["skipped"] == [], result
    skipped = api.wait_for_encode_status(
        stored["id"], {"SKIPPED"}, ENCODE_TIMEOUT, tolerate={"DONE"}
    )

    assert skipped["stored_path"] == done["stored_path"]
    assert library_file.stat().st_size == size_before
    assert video_codec(library_file) == "av1"
    events = check_timeline(
        api,
        skipped["id"],
        [*REENCODE_PATH, "encode.select", "encode.scheduled", "encode.started", "encode.skipped"],
    )
    scheduled = [e for e in events if e["type"] == "encode.scheduled"]
    assert scheduled[-1]["data"]["reason"] == "manual", scheduled
    assert len(api.trash_for(skipped["id"], "original")) == 1  # only from the first round


def test_failed_encode_retry(api: Api, data_dir: Path, batch: Batch) -> None:
    stored = _stored(api, ENCODE_RETRY, library=True)
    failed = api.wait_for_encode_status(stored["id"], {"FAILED"}, ENCODE_TIMEOUT)
    video_id = failed["id"]

    api.retry_job(video_id, profile=DEFAULT_PROFILE)

    def retry_scheduled() -> bool:
        return any(
            e["type"] == "encode.scheduled" and e["data"].get("reason") == "retry"
            for e in api.timeline(video_id)
        )

    # the status may still read FAILED for a moment: wait for the event first
    api.wait_for(retry_scheduled, 120, "encode.scheduled with reason retry")
    done = api.wait_for_encode_status(video_id, {"DONE"}, ENCODE_TIMEOUT)  # FAILED again fails

    assert done["stored_path"] == failed["stored_path"]
    assert video_codec(data_dir / done["stored_path"]) == "av1"
    events = check_timeline(
        api,
        video_id,
        ["encode.scheduled", "encode.failed", "encode.scheduled", *REENCODE_PATH[1:]],
    )
    applied = [
        e
        for e in events
        if e["type"] == "library.reencoded" and e["data"].get("outcome") == "applied"
    ]
    assert applied and applied[-1]["data"]["profile"] == DEFAULT_PROFILE, applied
    assert len(api.trash_for(video_id, "original")) == 1
    assert api.rejects_for(ENCODE_RETRY) == []
