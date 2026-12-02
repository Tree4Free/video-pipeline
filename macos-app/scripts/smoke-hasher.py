#!/usr/bin/env python3
"""Hashes a short video with the hash worker's own code path, without NATS.

Run with the embedded interpreter (`python3 -I -B smoke-hasher.py VIDEO`); `ffmpeg` and `ffprobe`
must be on PATH. Exits non-zero if no frame hash comes out.
"""

import sys

from hash_service.hashing import HwAccel, compute_frame_hashes, resolve_hwaccel


def main() -> int:
    if len(sys.argv) != 2:
        print("usage: smoke-hasher.py VIDEO", file=sys.stderr)
        return 2
    path = sys.argv[1]

    hashes, used = compute_frame_hashes(path, hwaccel=HwAccel.NONE)
    if not hashes:
        print("error: no frame hashes computed", file=sys.stderr)
        return 1
    print(f"software decode: {len(hashes)} frame hash(es), method={used}")

    # AUTO resolves to VideoToolbox on macOS. The runner VM may lack it, so this only logs
    # (compute_frame_hashes falls back to software on failure).
    resolved = resolve_hwaccel(HwAccel.AUTO)
    try:
        auto_hashes, auto_used = compute_frame_hashes(path, hwaccel=HwAccel.AUTO)
        print(f"auto decode: resolved={resolved}, used={auto_used}, frames={len(auto_hashes)}")
    except Exception as exc:  # noqa: BLE001 - informational only
        print(f"auto decode failed (ignored): resolved={resolved}, error={exc}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
