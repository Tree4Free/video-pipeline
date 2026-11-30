"""Matcher service logic without NATS: fake publisher, synthetic frames."""

from __future__ import annotations

import json
from pathlib import Path

import jsonschema
import numpy as np
import pytest
from referencing import Registry, Resource

from hash_service.matcher import Thresholds
from hash_service.matcher_service import MatcherService, thresholds
from hash_service.models import (
    AnalyzerConfig,
    DuplicateResolveV1,
    HashServiceConfig,
    SchemaModel,
    SortCompletedV1,
    TrashAddedV1,
    VideoHashedV1,
)
from hash_service.runtime.decode import Incoming
from hash_service.runtime.envelope import (
    EventContext,
    Source,
    build_envelope,
)

SCHEMAS = Path(__file__).resolve().parents[3] / "schemas"
A = "01JD7W3K5Q8Z9X2M4N6P8R0T1V"
B = "01J9QH2B4C6D8E0F1G3H5J7K9M"
C = "01JD80A2B4C6D8E0F1G3H5J7K9"


def _validator() -> jsonschema.Draft202012Validator:
    registry = Registry()
    for p in SCHEMAS.rglob("*.schema.json"):
        registry = registry.with_resource(
            p.resolve().as_uri(), Resource.from_contents(json.loads(p.read_text("utf-8")))
        )
    p = SCHEMAS / "events/match.completed.v1.schema.json"
    schema = json.loads(p.read_text("utf-8"))
    schema["$id"] = p.resolve().as_uri()
    return jsonschema.Draft202012Validator(schema, registry=registry)


COMPLETED = _validator()


class FakePublisher:
    def __init__(self) -> None:
        self.sent: list[tuple[SchemaModel, EventContext]] = []

    async def publish(self, payload: SchemaModel, ctx: EventContext) -> None:
        COMPLETED.validate(payload.model_dump(mode="json", by_alias=True, exclude_none=True))
        self.sent.append((payload, ctx))


def incoming(payload: SchemaModel) -> Incoming:
    return Incoming(build_envelope(payload, Source("catalog", "t"), EventContext.origin()), payload)


def hex_frames(codes: np.ndarray) -> list[dict]:
    return [
        {"frame_number": i, "pdq_hash": c.tobytes().hex(), "quality": 90, "timestamp_s": float(i)}
        for i, c in enumerate(codes)
    ]


def random_codes(seed: int, n: int = 200) -> np.ndarray:
    return np.random.default_rng(seed).integers(0, 256, size=(n, 32), dtype=np.uint8)


def jitter(codes: np.ndarray, bits: int = 6, seed: int = 99) -> np.ndarray:
    rng = np.random.default_rng(seed)
    out = np.unpackbits(codes, axis=1)
    for row in out:
        row[rng.choice(256, size=bits, replace=False)] ^= 1
    return np.packbits(out, axis=1)


def hashed(video: str, codes: np.ndarray, sha: str, chunk: tuple[int, int] | None = None):
    data = {
        "video_id": video,
        "sha256": sha,
        "hash_method": "m/1",
        "sample_interval_s": 1.0,
        "frames": hex_frames(codes),
    }
    if chunk:
        data["chunk"] = {"index": chunk[0], "count": chunk[1]}
    return incoming(VideoHashedV1.model_validate(data))


def sha(n: int) -> str:
    return f"{n:064x}"


def resolve(action: str, new: str = B, existing: str = A):
    return incoming(
        DuplicateResolveV1.model_validate(
            {"video_id": new, "existing_video_id": existing, "action": action, "requested_by": "u"}
        )
    )


@pytest.fixture
def pub() -> FakePublisher:
    return FakePublisher()


@pytest.fixture
def svc(pub: FakePublisher) -> MatcherService:
    return MatcherService(pub, lambda: Thresholds())  # type: ignore[arg-type]


def last(pub: FakePublisher):
    return pub.sent[-1][0]


async def test_first_video_has_no_candidates(svc, pub) -> None:
    await svc.on_hashed(hashed(A, random_codes(1), sha(1)), None)
    done = last(pub)
    assert done.candidates == [] and done.index_size_videos == 1
    assert done.video_id.root.root == A
    assert done.thresholds.distance_tolerance == 31
    assert pub.sent[0][1].subject == f"video/{A}"


async def test_same_file_is_exact_duplicate_with_ulid(svc, pub) -> None:
    codes = random_codes(1)
    await svc.on_hashed(hashed(A, codes, sha(1)), None)
    await svc.on_hashed(hashed(B, codes, sha(1)), None)
    (c,) = last(pub).candidates
    assert (c.video_id.root.root, c.match_type.value) == (A, "exact")
    assert last(pub).index_size_videos == 2


async def test_reencoded_video_is_perceptual(svc, pub) -> None:
    codes = random_codes(1)
    await svc.on_hashed(hashed(A, codes, sha(1)), None)
    await svc.on_hashed(hashed(B, jitter(codes), sha(2)), None)
    (c,) = last(pub).candidates
    assert (c.video_id.root.root, c.match_type.value) == (A, "perceptual")
    assert c.sample_hits is not None


async def test_unrelated_video_has_no_candidate(svc, pub) -> None:
    await svc.on_hashed(hashed(A, random_codes(1), sha(1)), None)
    await svc.on_hashed(hashed(B, random_codes(2), sha(2)), None)
    assert last(pub).candidates == []


async def test_chunks_are_merged_before_matching(svc, pub) -> None:
    codes = random_codes(1)
    await svc.on_hashed(hashed(A, codes, sha(1)), None)
    await svc.on_hashed(hashed(B, jitter(codes)[100:], sha(2), (1, 2)), None)
    assert len(pub.sent) == 1  # nothing for B yet
    await svc.on_hashed(hashed(B, jitter(codes)[:100], sha(2), (0, 2)), None)
    assert len(pub.sent) == 2
    assert [c.video_id.root.root for c in last(pub).candidates] == [A]


async def test_redelivered_video_is_answered_again_without_self_match(svc, pub) -> None:
    codes = random_codes(1)
    await svc.on_hashed(hashed(A, codes, sha(1)), None)
    await svc.on_hashed(hashed(A, codes, sha(1)), None)
    assert len(pub.sent) == 2
    assert last(pub).candidates == [] and last(pub).index_size_videos == 1


async def test_not_duplicate_exception_suppresses_pair(svc, pub) -> None:
    codes = random_codes(1)
    await svc.on_hashed(hashed(A, codes, sha(1)), None)
    await svc.on_hashed(hashed(B, codes, sha(1)), None)
    assert last(pub).candidates
    await svc.on_resolve(resolve("not_duplicate"), None)
    await svc.on_hashed(hashed(B, codes, sha(1)), None)
    assert last(pub).candidates == []


async def test_defer_and_replace_change_nothing(svc, pub) -> None:
    codes = random_codes(1)
    await svc.on_hashed(hashed(A, codes, sha(1)), None)
    await svc.on_hashed(hashed(B, codes, sha(1)), None)
    await svc.on_resolve(resolve("defer"), None)
    await svc.on_resolve(resolve("replace"), None)
    assert len(svc.matcher) == 2


async def test_discard_removes_video(svc, pub) -> None:
    codes = random_codes(1)
    await svc.on_hashed(hashed(A, codes, sha(1)), None)
    await svc.on_hashed(hashed(B, codes, sha(1)), None)
    await svc.on_resolve(resolve("discard"), None)
    assert len(svc.matcher) == 1
    await svc.on_hashed(hashed(C, codes, sha(1)), None)
    assert [c.video_id.root.root for c in last(pub).candidates] == [A]


async def test_replaced_video_is_removed_on_sort_completed(svc, pub) -> None:
    codes = random_codes(1)
    await svc.on_hashed(hashed(A, codes, sha(1)), None)
    ev = SortCompletedV1.model_validate(
        {
            "video_id": B,
            "artist": "X",
            "title": "T",
            "rule": "manual",
            "path": "library/x/X/T.mp4",
            "replaced_video_id": A,
        }
    )
    await svc.on_sort_completed(incoming(ev), None)
    assert len(svc.matcher) == 0
    await svc.on_hashed(hashed(B, codes, sha(1)), None)
    assert last(pub).candidates == []


def trash(kind: str, video: str | None):
    data = {
        "trash_id": C,
        "kind": kind,
        "path": f"trash/{A}/original.mkv",
        "original_path": f"work/{A}/original.mkv",
        "size_bytes": 1,
    }
    if video:
        data["video_id"] = video
    return incoming(TrashAddedV1.model_validate(data))


async def test_trash_added_removes_only_discarded_duplicates(svc, pub) -> None:
    await svc.on_hashed(hashed(A, random_codes(1), sha(1)), None)
    await svc.on_trash_added(trash("original", A), None)
    await svc.on_trash_added(trash("discarded_duplicate", None), None)
    assert len(svc.matcher) == 1
    await svc.on_trash_added(trash("discarded_duplicate", A), None)
    await svc.on_trash_added(trash("discarded_duplicate", A), None)  # idempotent
    assert len(svc.matcher) == 0


async def test_unknown_ids_are_ignored(svc) -> None:
    await svc.on_resolve(resolve("not_duplicate"), None)
    await svc.on_resolve(resolve("discard"), None)
    await svc.on_trash_added(trash("discarded_duplicate", A), None)


def test_thresholds_merge_defaults_and_config() -> None:
    assert thresholds(HashServiceConfig(), AnalyzerConfig()) == Thresholds()
    hs = HashServiceConfig.model_validate(
        {
            "matching": {
                "distance_tolerance": 12,
                "quality_tolerance": 40,
                "candidate_min_hits": 3,
                "candidate_sample_frames": 16,
            }
        }
    )
    an = AnalyzerConfig.model_validate(
        {"duplicate_decision": {"match_percent_duplicate": 90, "match_percent_partial": 70}}
    )
    assert thresholds(hs, an) == Thresholds(12, 40, 90.0, 70.0, 3, 16)


async def test_save_snapshot_only_when_changed(pub: FakePublisher, tmp_path: Path) -> None:
    from hash_service import snapshot

    svc = MatcherService(pub, lambda: Thresholds())  # type: ignore[arg-type]
    assert await svc.save_snapshot(tmp_path) is True  # first write (nothing saved yet)
    assert await svc.save_snapshot(tmp_path) is False
    await svc.on_hashed(hashed(A, random_codes(1), sha(1)), None)  # type: ignore[arg-type]
    assert await svc.save_snapshot(tmp_path) is True
    loaded = snapshot.load(tmp_path)
    assert loaded is not None and len(loaded[0]) == 1 and loaded[1].get(A) is not None


def recheck_req(videos: list[str], **kw):
    from hash_service.models import MatcherRecheckRequestV1

    return MatcherRecheckRequestV1.model_validate({"video_ids": videos, **kw})


async def test_recheck_matches_completed_candidates_and_keeps_index(svc, pub) -> None:
    codes = random_codes(1)
    await svc.on_hashed(hashed(A, codes, sha(1)), None)
    await svc.on_hashed(hashed(B, jitter(codes), sha(2)), None)
    completed = last(pub)
    revision, size = svc.matcher.revision, len(svc.matcher)

    resp = await svc.on_recheck(recheck_req([B]))

    assert resp.missing == []
    assert resp.results[0].candidates == completed.candidates
    assert resp.thresholds == completed.thresholds
    assert (svc.matcher.revision, len(svc.matcher)) == (revision, size)


async def test_recheck_overrides_and_missing(svc, pub) -> None:
    codes = random_codes(1)
    await svc.on_hashed(hashed(A, codes, sha(1)), None)
    await svc.on_hashed(hashed(B, jitter(codes), sha(2)), None)

    resp = await svc.on_recheck(
        recheck_req([C, B], thresholds={"distance_tolerance": 0}, sample_size=8)
    )

    assert [v.root.root for v in resp.missing] == [C]
    assert [r.video_id.root.root for r in resp.results] == [B]
    assert resp.results[0].candidates == []
    assert resp.thresholds.distance_tolerance == 0
    assert resp.thresholds.candidate_min_hits == Thresholds().candidate_min_hits


async def test_recheck_distance_tolerance_bound_is_enforced_by_the_model(svc) -> None:
    from pydantic import ValidationError

    recheck_req([A], thresholds={"distance_tolerance": 255})
    with pytest.raises(ValidationError):
        recheck_req([A], thresholds={"distance_tolerance": 256})
