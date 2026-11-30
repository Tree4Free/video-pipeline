"""Measurement: every (size, type) runs build and load in its own fresh process."""

from __future__ import annotations

import multiprocessing as mp
import platform
import resource
import shutil
import sys
import time
from collections.abc import Callable
from pathlib import Path
from typing import Any

import numpy as np
from hash_service.matcher import Thresholds

from . import synth
from .indexes import MatcherIndex, resolve

OOM = "OOM"


def peak_rss_bytes() -> int:
    """Peak RSS of this process; `ru_maxrss` is kB on Linux but bytes on macOS."""
    peak = resource.getrusage(resource.RUSAGE_SELF).ru_maxrss
    return int(peak) if sys.platform == "darwin" else int(peak) * 1024


def current_rss_bytes() -> int:
    """Current RSS (`/proc/self/statm` on Linux); falls back to the peak elsewhere."""
    try:
        with open("/proc/self/statm") as fh:
            return int(fh.read().split()[1]) * resource.getpagesize()
    except (OSError, IndexError, ValueError):
        return peak_rss_bytes()


def dir_bytes(path: Path) -> int:
    return sum(f.stat().st_size for f in path.rglob("*") if f.is_file())


def _save_queries(path: Path, queries: list[tuple[int, np.ndarray, np.ndarray]]) -> None:
    np.savez(
        path,
        truth=np.array([q[0] for q in queries], dtype=np.int64),
        lengths=np.array([len(q[1]) for q in queries], dtype=np.int64),
        codes=np.concatenate([q[1] for q in queries]),
        qualities=np.concatenate([q[2] for q in queries]),
    )


def _load_queries(path: Path) -> list[tuple[int, np.ndarray, np.ndarray]]:
    with np.load(path) as data:
        bounds = np.concatenate(([0], np.cumsum(data["lengths"])))
        return [
            (int(t), data["codes"][a:b], data["qualities"][a:b])
            for t, a, b in zip(data["truth"], bounds[:-1], bounds[1:], strict=True)
        ]


def build_case(params: dict[str, Any]) -> dict[str, Any]:
    """Builds the index from synthetic hashes, writes the snapshot and the query set."""
    size, kind, n_queries = int(params["size"]), params["type"], int(params["queries"])
    work = Path(params["work"])
    rng = np.random.default_rng(params["seed"])
    index = MatcherIndex(resolve(kind))
    n_videos_est = max(1, size // synth.MEAN_FRAMES_PER_VIDEO)
    stride = max(1, n_videos_est // max(1, n_queries // 2))
    originals: dict[int, tuple[np.ndarray, np.ndarray]] = {}
    build_s, n_videos = 0.0, 0
    for video_id, codes, qualities in synth.library(rng, size):
        if video_id % stride == 0 and len(originals) < n_queries // 2:
            originals[video_id] = (codes, qualities)
        start = time.perf_counter()
        index.add_video(video_id, codes, qualities)
        build_s += time.perf_counter() - start
        n_videos += 1
    build_s = index.add_seconds  # only `Matcher.add_arrays`, without generating the data
    rss, peak = current_rss_bytes(), peak_rss_bytes()
    query_frames = params.get("query_frames")
    if query_frames:
        queries = synth.long_queries(rng, originals, n_queries, int(query_frames))
    else:
        queries = synth.queries(rng, originals, n_queries)
    _save_queries(work / "queries.npz", queries)
    start = time.perf_counter()
    index.save(work / "snapshot")
    save_s = time.perf_counter() - start
    return {
        "videos": n_videos,
        "build_s": build_s,
        "rss_build_bytes": rss,
        "peak_rss_build_bytes": peak,
        "snapshot_bytes": dir_bytes(work / "snapshot"),
        "save_s": save_s,
    }


def load_case(params: dict[str, Any]) -> dict[str, Any]:
    """Loads the snapshot in a fresh process, then times the queries."""
    work = Path(params["work"])
    t = Thresholds()
    start = time.perf_counter()
    index = MatcherIndex.load(work / "snapshot", resolve(params["type"]))
    load_s = time.perf_counter() - start
    rss, peak = current_rss_bytes(), peak_rss_bytes()
    candidate_ms: list[float] = []
    full_ms: list[float] = []
    hits = hit_total = false_pos = miss_total = 0
    for truth, codes, qualities in _load_queries(work / "queries.npz"):
        start = time.perf_counter()
        found = index.candidates(codes, qualities, t, bool(params.get("fixed_sample")))
        candidate_ms.append((time.perf_counter() - start) * 1000)
        if truth >= 0:
            hit_total += 1
            hits += truth in found
        else:
            miss_total += 1
            false_pos += bool(found)
        start = time.perf_counter()
        index.full_query(codes, qualities, t)
        full_ms.append((time.perf_counter() - start) * 1000)
    out: dict[str, Any] = {
        "load_s": load_s,
        "rss_loaded_bytes": rss,
        "peak_rss_loaded_bytes": peak,
        "candidate_ms": percentiles(candidate_ms),
        "hit_rate": hits / hit_total if hit_total else None,
        "false_positive_rate": false_pos / miss_total if miss_total else None,
    }
    if full_ms:
        out["full_query_ms"] = percentiles(full_ms)
    return out


def percentiles(values_ms: list[float]) -> dict[str, float]:
    if not values_ms:
        return {"p50": 0.0, "p95": 0.0, "max": 0.0}
    arr = np.asarray(values_ms)
    return {
        "p50": float(np.percentile(arr, 50)),
        "p95": float(np.percentile(arr, 95)),
        "max": float(arr.max()),
    }


def _child(fn: Callable[[dict], dict], params: dict, queue: Any) -> None:
    try:
        queue.put(("ok", fn(params)))
    except MemoryError:
        queue.put((OOM, None))
    except Exception as exc:
        queue.put(("error", repr(exc)))


def run_in_child(fn: Callable[[dict], dict], params: dict) -> dict[str, Any]:
    """Runs `fn` in a fresh (spawned) process. A killed child (OOM killer) yields `OOM`."""
    ctx = mp.get_context("spawn")
    queue = ctx.Queue()
    proc = ctx.Process(target=_child, args=(fn, params, queue))
    proc.start()
    result = None
    while result is None:
        try:
            result = queue.get(timeout=1)
        except Exception:
            if not proc.is_alive():
                try:
                    result = queue.get(timeout=1)
                except Exception:
                    result = (OOM if proc.exitcode in (-9, 137) else "error", None)
    proc.join()
    status, value = result
    if status == "ok":
        return value
    return {"status": OOM if status == OOM else "FAILED", "error": value}


def run_case(
    size: int,
    kind: str,
    queries: int,
    seed: int,
    workdir: Path,
    query_frames: int | None = None,
    fixed_sample: bool = False,
) -> dict[str, Any]:
    """Build and load for one size and type; returns the merged measurements or a status."""
    work = workdir / f"{kind.replace(':', '_')}-{size}"
    work.mkdir(parents=True, exist_ok=True)
    params = {
        "size": size,
        "type": kind,
        "queries": queries,
        "seed": seed,
        "work": str(work),
        "query_frames": query_frames,
        "fixed_sample": fixed_sample,
    }
    try:
        built = run_in_child(build_case, params)
        if "status" in built:
            return {"size": size, "type": kind, **built}
        loaded = run_in_child(load_case, params)
        if "status" in loaded:
            return {"size": size, "type": kind, **built, **loaded}
        return {"size": size, "type": kind, "status": "ok", **built, **loaded}
    finally:
        shutil.rmtree(work, ignore_errors=True)


def environment() -> dict[str, str]:
    import faiss

    mem = "unknown"
    try:
        with open("/proc/meminfo") as fh:
            mem = f"{int(fh.readline().split()[1]) / 1024 / 1024:.1f} GiB"
    except (OSError, ValueError, IndexError):
        pass
    cpu = platform.processor() or platform.machine()
    try:
        with open("/proc/cpuinfo") as fh:
            cpu = next(
                line.split(":", 1)[1].strip() for line in fh if line.startswith("model name")
            )
    except (OSError, StopIteration):
        pass
    import os

    return {
        "cpu": f"{cpu} ({os.cpu_count()} threads)",
        "ram": mem,
        "os": platform.platform(),
        "python": platform.python_version(),
        "numpy": np.__version__,
        "faiss": faiss.__version__,
    }
