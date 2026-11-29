"""Hash worker against a real nats-server and a generated test video.

Skipped without `nats-server` or `ffmpeg`/`pdqhash`. Not verifiable in every environment
(see issue #96); it runs once the CI is available again.
"""

from __future__ import annotations

import asyncio
import json
import shutil
import subprocess
from pathlib import Path

import nats
import pytest

from hash_service.models import HashRequestedV1
from hash_service.runtime import EventContext, Publisher, ServiceRuntime, Source, new_ulid
from hash_service.worker import run_worker

pytest.importorskip("pdqhash")
pytestmark = pytest.mark.skipif(shutil.which("ffmpeg") is None, reason="ffmpeg not installed")

SCHEMAS = Path(__file__).resolve().parents[4] / "schemas"


def make_video(path: Path) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    subprocess.run(
        [
            "ffmpeg", "-nostdin", "-loglevel", "error", "-y",
            "-f", "lavfi", "-i", "testsrc2=size=320x240:rate=25:duration=4",
            "-c:v", "libx264", "-pix_fmt", "yuv420p", str(path),
        ],
        check=True,
    )  # fmt: skip


def request(video_id: str, rel: str) -> HashRequestedV1:
    data = json.loads((SCHEMAS / "examples/hash.requested.v1.json").read_text("utf-8"))["data"]
    return HashRequestedV1.model_validate({**data, "video_id": video_id, "path": rel})


async def start_worker(server, root: Path, instance: str):
    rt = await ServiceRuntime.start(
        "hash-worker",
        version="test",
        heartbeat_interval_s=30,
        env={
            "VP_NATS_URL": server.url,
            "VP_INSTANCE": instance,
            "VP_STORAGE_ROOT": str(root),
        },
        install_signal_handlers=False,
    )
    return rt, asyncio.create_task(run_worker(rt))


async def stop_worker(rt, task) -> None:
    rt.stop.set()
    await asyncio.wait_for(task, 15)
    await rt.run_until_stopped()


async def test_two_workers_share_queue(nats_server, tmp_path: Path) -> None:
    root = tmp_path / "data"
    ids = [new_ulid(), new_ulid()]
    for vid in ids:
        make_video(root / "work" / vid / "original.mp4")

    nc = await nats.connect(nats_server.url)
    hashed: list[dict] = []

    async def on_hashed(msg) -> None:
        hashed.append(json.loads(msg.data))

    await nc.subscribe("vp.video.hashed", cb=on_hashed)
    rt1, t1 = await start_worker(nats_server, root, "w1")
    rt2, t2 = await start_worker(nats_server, root, "w2")
    try:
        pub = Publisher(nc, Source("analyzer", "test"))
        for vid in ids:
            await pub.publish(request(vid, f"work/{vid}/original.mp4"), EventContext.origin())
        deadline = asyncio.get_running_loop().time() + 60
        while len(hashed) < 2:
            assert asyncio.get_running_loop().time() < deadline, "no vp.video.hashed in time"
            await asyncio.sleep(0.1)
        await asyncio.sleep(1.0)  # no duplicates after the first deliveries
        assert sorted(h["data"]["video_id"] for h in hashed) == sorted(ids)
        for h in hashed:
            assert h["type"] == "vp.video.hashed"
            assert len(h["data"]["frames"]) == 4
            assert h["data"]["hash_method"].startswith("pdqhash-ffmpeg/")
            assert h["source"].startswith("hash-worker@")
    finally:
        await stop_worker(rt1, t1)
        await stop_worker(rt2, t2)
        await nc.close()


async def test_missing_file_is_rejected(nats_server, tmp_path: Path) -> None:
    root = tmp_path / "data"
    root.mkdir()
    vid = new_ulid()
    nc = await nats.connect(nats_server.url)
    rejected: list[dict] = []

    async def on_rejected(msg) -> None:
        rejected.append(json.loads(msg.data))

    await nc.subscribe("vp.video.rejected", cb=on_rejected)
    rt, task = await start_worker(nats_server, root, "w1")
    try:
        pub = Publisher(nc, Source("analyzer", "test"))
        await pub.publish(request(vid, f"work/{vid}/original.mp4"), EventContext.origin())
        deadline = asyncio.get_running_loop().time() + 30
        while not rejected:
            assert asyncio.get_running_loop().time() < deadline, "no vp.video.rejected in time"
            await asyncio.sleep(0.1)
        assert rejected[0]["data"]["reason"] == "HASH_FAILED"
        assert rejected[0]["data"]["service"] == "hash-worker"
    finally:
        await stop_worker(rt, task)
        await nc.close()
