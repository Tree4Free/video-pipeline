"""Thin client for the catalog REST API (docs/api/openapi.yaml)."""

from __future__ import annotations

import json
import time
import uuid
from typing import Any

import httpx

DEFAULT_USER = "admin"
DEFAULT_PASSWORD = "dev-admin-ui"  # dev only, see deploy/dev/.env.example

# Final states that never lead to STORED; waiting for something else fails fast.
TERMINAL = {"REJECTED", "DISCARDED", "REPLACED", "UNORGANIZED", "STORED", "DUPLICATE"}


class Api:
    def __init__(self, base_url: str, *, timeout: float = 15.0) -> None:
        self.client = httpx.Client(base_url=base_url.rstrip("/"), timeout=timeout)

    def close(self) -> None:
        self.client.close()

    # -- basics -------------------------------------------------------------------------
    def health(self) -> dict[str, Any]:
        r = self.client.get("/health")
        r.raise_for_status()
        return r.json()

    def login(self, user: str = DEFAULT_USER, password: str = DEFAULT_PASSWORD) -> None:
        r = self.client.post(
            "/auth/login", json={"username": user, "password": password}
        )
        r.raise_for_status()

    def get(self, path: str, **params: Any) -> Any:
        r = self.client.get(
            path, params={k: v for k, v in params.items() if v is not None}
        )
        r.raise_for_status()
        return r.json()

    def post(self, path: str, body: dict[str, Any]) -> Any:
        r = self.client.post(
            path, json=body, headers={"Idempotency-Key": uuid.uuid4().hex}
        )
        r.raise_for_status()
        return r.json() if r.content else None

    # -- domain -------------------------------------------------------------------------
    def create_artist(
        self, name: str, aliases: list[str] | None = None
    ) -> dict[str, Any]:
        return self.post("/artists", {"name": name, "aliases": aliases or []})

    def get_video(self, video_id: int) -> dict[str, Any]:
        return self.get(f"/videos/{video_id}")

    def find_video(self, original_name: str) -> dict[str, Any] | None:
        page = self.get("/videos", q=original_name, limit=100)
        for item in page["items"]:
            if item["original_name"] == original_name:
                return item
        return None

    def timeline(self, video_id: int) -> list[dict[str, Any]]:
        """All events of the video in chronological order (follows pagination)."""
        items: list[dict[str, Any]] = []
        cursor = None
        while True:
            page = self.get(f"/videos/{video_id}/events", limit=200, cursor=cursor)
            items.extend(page["items"])
            cursor = page.get("next_cursor")
            if not cursor:
                return items

    def wait_for_status(
        self,
        original_name: str,
        statuses: set[str],
        timeout: float = 300.0,
        *,
        interval: float = 1.0,
    ) -> dict[str, Any]:
        """Poll until the video reaches one of ``statuses``.

        Fails immediately when the video ends in another terminal state; on timeout
        the last status and the timeline so far are part of the message.
        """
        deadline = time.monotonic() + timeout
        video: dict[str, Any] | None = None
        while time.monotonic() < deadline:
            video = self.find_video(original_name)
            if video is not None:
                if video["status"] in statuses:
                    return video
                if video["status"] in TERMINAL:
                    raise AssertionError(
                        f"{original_name!r} ended in {video['status']}, expected {sorted(statuses)}\n"
                        + self.describe(video)
                    )
            time.sleep(interval)
        raise AssertionError(
            f"timeout after {timeout:.0f}s waiting for {sorted(statuses)} on {original_name!r}\n"
            + (self.describe(video) if video else "video never appeared in the catalog")
        )

    def describe(self, video: dict[str, Any]) -> str:
        events = [
            f"  {e['time']} {e['source']} {e['type']}"
            for e in self.timeline(video["id"])
        ]
        return f"video: {json.dumps(video, ensure_ascii=False)}\nevents:\n" + "\n".join(
            events
        )
