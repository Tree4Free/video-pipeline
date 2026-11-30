"""Tests for hash_service.measure (fakes for source/hasher/reference; native test at the end)."""

import json
import shutil
import subprocess
from collections.abc import Iterator
from pathlib import Path

import numpy as np
import pytest

from hash_service import measure
from hash_service.hashing import (
    DecodedFrame,
    DecodeError,
    HashingConfig,
    HwAccel,
    compute_frame_hashes,
)
from hash_service.measure import (
    CLASS_FRAMES,
    CLASS_IDENTICAL,
    CLASS_OVER,
    CLASS_UNDER,
    VideoInfo,
    build_report,
    classify,
    collect_environment,
    find_videos,
    measure_video,
    render_markdown,
)
from hash_service.reference import compare_hashes
from hash_service.types import FrameHash


def fh(n: int, value: int, quality: int = 100) -> FrameHash:
    return FrameHash(n, float(n), quality, value.to_bytes(32, "big"))


def fake_hasher(rgb: np.ndarray) -> tuple[bytes, int]:
    return bytes([int(rgb[0, 0, 0])]) + bytes(31), 100


class FakeSource:
    """Frames with pixel value = hash byte; `qsv` raises `DecodeError` (no device)."""

    def __init__(self, values: list[int]) -> None:
        self.values = values
        self.calls: list[HwAccel] = []

    def frames(
        self, path: Path, sample_interval_s: float, hwaccel: HwAccel
    ) -> Iterator[DecodedFrame]:
        self.calls.append(hwaccel)
        if hwaccel is HwAccel.QSV:
            raise DecodeError("kein Gerät /dev/dri/renderD128")
        for i, value in enumerate(self.values):
            yield DecodedFrame(i * 25, float(i), np.full((2, 2, 3), value, dtype=np.uint8))


class Clock:
    """Deterministic clock: every call advances by 0.5 s."""

    def __init__(self) -> None:
        self.t = 0.0

    def __call__(self) -> float:
        self.t += 0.5
        return self.t


def reference_of(values: list[int]):
    return lambda path, config: [
        FrameHash(i * 25, float(i), 100, bytes([v]) + bytes(31)) for i, v in enumerate(values)
    ]


# --- compute_frame_hashes(fallback=...) ---------------------------------------------------


def test_fallback_false_raises_instead_of_software() -> None:
    source = FakeSource([1, 2])
    with pytest.raises(DecodeError):
        compute_frame_hashes(
            "v.mp4", HashingConfig(), HwAccel.QSV, source=source, hasher=fake_hasher, fallback=False
        )
    assert source.calls == [HwAccel.QSV]


def test_fallback_default_still_falls_back() -> None:
    source = FakeSource([1, 2])
    hashes, used = compute_frame_hashes(
        "v.mp4",
        HashingConfig(frame_dedupe_distance=0),
        HwAccel.QSV,
        source=source,
        hasher=fake_hasher,
    )
    assert source.calls == [HwAccel.QSV, HwAccel.NONE]
    assert used is HwAccel.NONE
    assert len(hashes) == 2


# --- HashDeviation.distance_histogram ----------------------------------------------------


def test_distance_histogram() -> None:
    ours = [fh(0, 0), fh(25, 0b1), fh(50, (1 << 9) - 1), fh(75, (1 << 40) - 1), fh(100, 0)]
    reference = [fh(n, 0) for n in (0, 25, 50, 75, 100)]
    dev = compare_hashes(ours, reference, tolerance=31)
    # distances: 0, 1, 9, 40, 0
    assert dev.distance_histogram == {"gt0": 3, "gt8": 2, "gt_tolerance": 1}
    assert compare_hashes(ours, reference, tolerance=8).distance_histogram["gt_tolerance"] == 2


def test_classify() -> None:
    same = [fh(0, 0)]
    assert classify(compare_hashes(same, same)) == CLASS_IDENTICAL
    assert classify(compare_hashes([fh(0, 0b111)], same)) == CLASS_UNDER
    assert classify(compare_hashes([fh(0, (1 << 40) - 1)], same)) == CLASS_OVER
    assert classify(compare_hashes([fh(25, 0)], same)) == CLASS_FRAMES


# --- measure_video -----------------------------------------------------------------------


def run_fake(values: list[int], ref_values: list[int], methods: list[HwAccel]):
    return measure_video(
        Path("a.mp4"),
        methods,
        source=FakeSource(values),
        hasher=fake_hasher,
        reference_fn=reference_of(ref_values),
        probe=lambda p: VideoInfo(duration_s=10.0, fps=25.0),
        clock=Clock(),
    )


def test_qsv_without_device_is_failed_not_software() -> None:
    source = FakeSource([1, 2, 3])
    result = measure_video(
        Path("a.mp4"),
        [HwAccel.QSV, HwAccel.NONE],
        source=source,
        hasher=fake_hasher,
        reference_fn=reference_of([1, 2, 3]),
        probe=lambda p: VideoInfo(10.0, 25.0),
        clock=Clock(),
    )
    qsv, none = result.methods
    assert qsv.status == "failed" and "Gerät" in (qsv.error or "")
    assert qsv.wall_s is None and qsv.fps is None and qsv.deviation is None
    assert none.status == "ok" and none.classification == CLASS_IDENTICAL
    # qsv was tried exactly once and never re-run in software for the qsv row
    assert source.calls == [HwAccel.QSV, HwAccel.NONE]


def test_throughput_and_deviation_values() -> None:
    result = run_fake([1, 2, 3], [1, 2, 2], [HwAccel.NONE])
    m = result.methods[0]
    assert m.wall_s == 0.5  # one clock step
    assert m.decoded_frames == 250  # 10 s x 25 fps (estimated)
    assert m.fps == 500.0
    assert m.realtime_factor == 20.0
    assert m.sampled_frames == 3
    assert m.deviation is not None and m.deviation.max_distance == 1
    assert m.classification == CLASS_UNDER
    assert result.reference.status == "ok" and result.reference.sampled_frames == 3


def test_reference_failure_keeps_throughput() -> None:
    def broken(path: Path, config: HashingConfig) -> list[FrameHash]:
        raise ImportError("No module named 'vpdq'")

    result = measure_video(
        Path("a.mp4"),
        [HwAccel.NONE],
        source=FakeSource([1]),
        hasher=fake_hasher,
        reference_fn=broken,
        probe=lambda p: VideoInfo(),
        clock=Clock(),
    )
    assert result.reference.status == "failed"
    m = result.methods[0]
    assert m.status == "ok" and m.deviation is None and m.fps is None  # unknown video info


def test_runs_and_warmup_call_counts() -> None:
    source = FakeSource([1])
    measure_video(
        Path("a.mp4"),
        [HwAccel.NONE],
        runs=3,
        warmup=True,
        source=source,
        hasher=fake_hasher,
        reference_fn=reference_of([1]),
        probe=lambda p: VideoInfo(),
        clock=Clock(),
    )
    assert source.calls == [HwAccel.NONE] * 4


# --- environment -------------------------------------------------------------------------


def test_environment_survives_missing_tools(tmp_path: Path) -> None:
    env = collect_environment(
        lambda cmd: None, cpuinfo=tmp_path / "missing", render_device=tmp_path / "nodev"
    )
    assert env["vainfo"] is None and env["driver"] is None
    assert env["ffmpeg"] is None and env["cpu"] is None
    assert env["render_device_present"] is False
    assert "numpy" in env["packages"]


def test_environment_survives_runner_exception(tmp_path: Path) -> None:
    def boom(cmd):
        raise FileNotFoundError("vainfo")

    env = collect_environment(boom, cpuinfo=tmp_path / "x", render_device=tmp_path)
    assert env["vainfo"] is None and env["ffmpeg"] is None


def test_environment_parses_outputs(tmp_path: Path) -> None:
    cpuinfo = tmp_path / "cpuinfo"
    cpuinfo.write_text("processor\t: 0\nmodel name\t: Intel(R) N95\n")
    outputs = {
        "vainfo": "vainfo: Driver version: Intel iHD driver 24.1\nVAProfileHEVCMain: VLD",
        "ffmpeg": "ffmpeg version 7.0 Copyright\nbuilt with gcc",
    }
    env = collect_environment(lambda cmd: outputs[cmd[0]], cpuinfo=cpuinfo, render_device=tmp_path)
    assert env["driver"] == "Intel iHD driver 24.1"
    assert env["ffmpeg"] == "ffmpeg version 7.0 Copyright"
    assert env["cpu"] == "Intel(R) N95"
    assert env["render_device_present"] is True


# --- report ------------------------------------------------------------------------------

ARGS = {
    "command": "python -m hash_service.measure /data/x",
    "methods": ["qsv", "none"],
    "interval": 1.0,
    "tolerance": 31,
    "runs": 1,
    "warmup": False,
}


def sample_report() -> dict:
    results = [
        run_fake([1, 2, 3], [1, 2, 3], [HwAccel.QSV, HwAccel.NONE]),
        run_fake([1, 2, 3], [1, 2, 7], [HwAccel.NONE]),
    ]
    env = collect_environment(lambda cmd: None, cpuinfo=Path("/nonexistent"))
    return build_report(env, results, ARGS)


def test_markdown_structure() -> None:
    md = render_markdown(sample_report())
    for heading in (
        "## Umgebung",
        "## Aufruf",
        "## Rohergebnisse",
        "## Zusammenfassung",
        "## Entscheidung",
    ):
        assert heading in md
    assert "× Echtzeit" in md and "max. Distanz" in md and "Ø Distanz" in md
    assert "fehlgeschlagen (kein Gerät" in md  # qsv row
    assert "| vpdq |" in md and "| none |" in md
    assert "(vom Nutzer nach der Messung)" in md
    assert "≈" in md


def test_json_structure() -> None:
    report = json.loads(json.dumps(sample_report()))
    assert set(report) == {"environment", "arguments", "videos", "summary"}
    video = report["videos"][0]
    assert {"path", "info", "reference", "methods"} <= set(video)
    method = video["methods"][1]
    for key in (
        "method",
        "status",
        "wall_s",
        "sampled_frames",
        "fps",
        "realtime_factor",
        "deviation",
        "classification",
    ):
        assert key in method
    assert method["deviation"]["distance_histogram"].keys() == {"gt0", "gt8", "gt_tolerance"}
    assert report["summary"]["qsv"]["failed"] == 1
    assert report["summary"]["none"]["classification"] == CLASS_UNDER


def test_find_videos(tmp_path: Path) -> None:
    (tmp_path / "sub").mkdir()
    for name in ("a.mp4", "sub/b.MKV", "c.txt"):
        (tmp_path / name).write_bytes(b"")
    single = tmp_path / "c.txt"
    assert [p.name for p in find_videos([tmp_path])] == ["a.mp4", "b.MKV"]
    assert find_videos([single]) == [single]


# --- native: real ffmpeg, software decoding ----------------------------------------------

native = pytest.mark.native


@native
@pytest.mark.skipif(
    shutil.which("ffmpeg") is None or shutil.which("ffprobe") is None,
    reason="ffmpeg/ffprobe nicht installiert",
)
def test_cli_none_against_generated_videos(tmp_path: Path) -> None:
    pytest.importorskip("pdqhash")
    videos = tmp_path / "videos"
    videos.mkdir()
    for i in (1, 2):
        subprocess.run(
            ["ffmpeg", "-nostdin", "-loglevel", "error", "-y", "-f", "lavfi", "-i",
             f"testsrc2=size=320x240:rate=25:duration={3 + i}", "-c:v", "libx264",
             "-pix_fmt", "yuv420p", str(videos / f"v{i}.mp4")],
            check=True,
        )  # fmt: skip
    # vpdq is optional locally: without it the reference is built from the same software
    # path, so deviations are 0 by construction and only the tool plumbing is checked.
    try:
        import vpdq  # noqa: F401
    except ImportError:
        measure.compute_reference_hashes = lambda path, config=None, *, apply_filters=True: (
            compute_frame_hashes(path, config, HwAccel.NONE)[0]
        )
    out, json_out = tmp_path / "report.md", tmp_path / "report.json"
    code = measure.main(
        [str(videos), "--methods", "none", "--out", str(out), "--json", str(json_out)]
    )
    assert code == 0
    md = out.read_text()
    assert "v1.mp4" in md and "v2.mp4" in md and "## Entscheidung" in md
    report = json.loads(json_out.read_text())
    assert len(report["videos"]) == 2
    for video in report["videos"]:
        m = video["methods"][0]
        assert m["method"] == "none" and m["status"] == "ok"
        assert m["fps"] > 0 and m["realtime_factor"] > 0 and m["sampled_frames"] >= 3
        assert m["classification"] == CLASS_IDENTICAL
