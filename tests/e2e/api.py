"""Thin client for the catalog REST API (docs/api/openapi.yaml)."""

from __future__ import annotations

import json
import time
import uuid
from collections.abc import Callable
from typing import Any, TypeVar

import httpx

DEFAULT_USER = "admin"
DEFAULT_PASSWORD = "dev-admin-ui"  # dev only, see deploy/dev/.env.example

# Final states that never lead to STORED; waiting for something else fails fast.
TERMINAL = {"REJECTED", "DISCARDED", "REPLACED", "UNORGANIZED", "STORED", "DUPLICATE"}


T = TypeVar("T")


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
        r = self.client.post("/auth/login", json={"username": user, "password": password})
        r.raise_for_status()

    def get(self, path: str, **params: Any) -> Any:
        r = self.client.get(path, params={k: v for k, v in params.items() if v is not None})
        r.raise_for_status()
        return r.json()

    def post(self, path: str, body: dict[str, Any]) -> Any:
        r = self.client.post(path, json=body, headers={"Idempotency-Key": uuid.uuid4().hex})
        r.raise_for_status()
        return r.json() if r.content else None

    def put(self, path: str, body: dict[str, Any], *, if_match: str) -> Any:
        r = self.client.put(path, json=body, headers={"If-Match": if_match})
        r.raise_for_status()
        return r.json()

    # -- domain -------------------------------------------------------------------------
    def create_artist(self, name: str, aliases: list[str] | None = None) -> dict[str, Any]:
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
        tolerate: set[str] | None = None,
    ) -> dict[str, Any]:
        """Poll until the video reaches one of ``statuses``.

        Fails immediately when the video ends in another terminal state; on timeout
        the last status and the timeline so far are part of the message. ``tolerate``
        names terminal states that may still be visible right after a command (e.g.
        ``DUPLICATE`` after ``resolve``) and are waited out.
        """
        deadline = time.monotonic() + timeout
        video: dict[str, Any] | None = None
        while time.monotonic() < deadline:
            video = self.find_video(original_name)
            if video is not None:
                if video["status"] in statuses:
                    return video
                if video["status"] in TERMINAL - (tolerate or set()):
                    raise AssertionError(
                        f"{original_name!r} ended in {video['status']}, "
                        f"expected {sorted(statuses)}\n" + self.describe(video)
                    )
            time.sleep(interval)
        raise AssertionError(
            f"timeout after {timeout:.0f}s waiting for {sorted(statuses)} on {original_name!r}\n"
            + (self.describe(video) if video else "video never appeared in the catalog")
        )

    def describe(self, video: dict[str, Any]) -> str:
        events = [f"  {e['time']} {e['source']} {e['type']}" for e in self.timeline(video["id"])]
        return f"video: {json.dumps(video, ensure_ascii=False)}\nevents:\n" + "\n".join(events)

    def wait_for(
        self,
        predicate: Callable[[], T | None | bool],
        timeout: float,
        describe: str,
        *,
        interval: float = 1.0,
    ) -> T:
        """Poll ``predicate`` until it returns something truthy and return that value."""
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            result = predicate()
            if result:
                return result  # type: ignore[return-value]
            time.sleep(interval)
        raise AssertionError(f"timeout after {timeout:.0f}s waiting for: {describe}")

    # -- duplicates -----------------------------------------------------------------------
    def duplicates_for(self, video_id: int, *, status: list[str] | None = None) -> list[dict]:
        """Duplicate cases whose new video is ``video_id`` (default: all statuses)."""
        statuses = status or ["OPEN", "REPLACED", "DISCARDED", "NOT_DUPLICATE"]
        page = self.get("/duplicates", status=statuses, limit=200)
        return [d for d in page["items"] if d["new_video"]["id"] == video_id]

    def resolve_duplicate(self, duplicate_id: int, action: str) -> Any:
        """``action``: replace | discard | not_duplicate | defer (Design-Doc 5.8)."""
        return self.post(f"/duplicates/{duplicate_id}/resolve", {"action": action})

    # -- rejects --------------------------------------------------------------------------
    def rejects_for(self, original_name: str, *, resolved: str = "any") -> list[dict]:
        page = self.get("/rejects", resolved=resolved, limit=200)
        return [r for r in page["items"] if r["original_name"] == original_name]

    def retry_reject(self, reject_id: int) -> Any:
        return self.post(f"/rejects/{reject_id}/retry", {})

    def trash_reject(self, reject_id: int) -> Any:
        return self.post(f"/rejects/{reject_id}/trash", {})

    # -- unsorted, trash, settings ---------------------------------------------------------
    def assign_unsorted(self, video_id: int, *, artist_name: str, title: str) -> Any:
        return self.post(
            f"/unsorted/{video_id}/assign", {"artist_name": artist_name, "title": title}
        )

    def trash(self) -> list[dict]:
        return self.get("/trash", limit=200)["items"]

    def get_setting(self, key: str) -> tuple[dict[str, Any], str]:
        """Entry and its ETag (the revision to send as ``If-Match``)."""
        r = self.client.get(f"/settings/{key}")
        r.raise_for_status()
        entry = r.json()
        return entry, r.headers.get("ETag") or str(entry["revision"])

    def put_setting(self, key: str, value: dict[str, Any], comment: str | None = None) -> dict:
        _, etag = self.get_setting(key)
        body: dict[str, Any] = {"value": value}
        if comment:
            body["comment"] = comment
        return self.put(f"/settings/{key}", body, if_match=etag)
