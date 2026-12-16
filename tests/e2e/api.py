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


# Final `encode_status` values (Design-Doc 10): the optional encoding of a library video is over.
ENCODE_TERMINAL = {"DONE", "SKIPPED", "FAILED", "EXCLUDED"}

T = TypeVar("T")


class Api:
    def __init__(self, base_url: str, *, timeout: float = 15.0) -> None:
        self.client = httpx.Client(base_url=base_url.rstrip("/"), timeout=timeout)
        self._credentials: tuple[str, str] | None = None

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
        self._credentials = (user, password)

    def _request(self, method: str, path: str, **kwargs: Any) -> httpx.Response:
        """Send; on 401 log in again once and retry.

        Sessions live in the catalog's memory, so a catalog restart (chaos scenario
        `kill-catalog`, a recreated container) ends them.
        """
        r = self.client.request(method, path, **kwargs)
        if r.status_code == 401 and self._credentials is not None:
            self.login(*self._credentials)
            r = self.client.request(method, path, **kwargs)
        r.raise_for_status()
        return r

    def get(self, path: str, **params: Any) -> Any:
        query = {k: v for k, v in params.items() if v is not None}
        return self._request("GET", path, params=query).json()

    def post(self, path: str, body: dict[str, Any]) -> Any:
        headers = {"Idempotency-Key": uuid.uuid4().hex}
        r = self._request("POST", path, json=body, headers=headers)
        return r.json() if r.content else None

    def put(self, path: str, body: dict[str, Any], *, if_match: str) -> Any:
        return self._request("PUT", path, json=body, headers={"If-Match": if_match}).json()

    # -- domain -------------------------------------------------------------------------
    def create_artist(self, name: str, aliases: list[str] | None = None) -> dict[str, Any]:
        return self.post("/artists", {"name": name, "aliases": aliases or []})

    def get_video(self, video_id: int) -> dict[str, Any]:
        return self.get(f"/videos/{video_id}")

    def find_video(self, original_name: str) -> dict[str, Any] | None:
        page = self.get("/videos", q=original_name, limit=100, include_hidden="true")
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

    def wait_for_encode_status(
        self,
        video_id: int,
        wanted: set[str],
        timeout: float = 300.0,
        *,
        interval: float = 1.0,
        tolerate: set[str] | None = None,
    ) -> dict[str, Any]:
        """Poll until the video's ``encode_status`` is one of ``wanted``.

        Fails immediately when it ends in another final state (``DONE``, ``SKIPPED``,
        ``FAILED``, ``EXCLUDED``) that is not in ``tolerate`` (e.g. ``EXCLUDED`` right
        after ``include``); on timeout the last state and the timeline are part of the message.
        """
        deadline = time.monotonic() + timeout
        video: dict[str, Any] | None = None
        while time.monotonic() < deadline:
            video = self.get_video(video_id)
            status = video["encode_status"]
            if status in wanted:
                return video
            if status in ENCODE_TERMINAL - (tolerate or set()):
                raise AssertionError(
                    f"video {video_id} ended in encode_status {status}, "
                    f"expected {sorted(wanted)}\n" + self.describe(video)
                )
            time.sleep(interval)
        raise AssertionError(
            f"timeout after {timeout:.0f}s waiting for encode_status {sorted(wanted)} "
            f"on video {video_id}\n" + (self.describe(video) if video else "no video")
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

    # -- optional encoding (Design-Doc 6.8) -------------------------------------------------
    def select_encode(
        self,
        video_ids: list[int],
        action: str,
        *,
        profile: str | None = None,
        confirm_reencode: bool = False,
    ) -> dict[str, Any]:
        """``POST /videos/encode``; ``action``: queue | exclude | include.

        Returns the ``EncodeSelectionResult`` (``items`` = commands sent, ``skipped`` with
        reason for videos the action does not fit).
        """
        body: dict[str, Any] = {"action": action, "video_ids": video_ids}
        if profile is not None:
            body["profile"] = profile
        if confirm_reencode:
            body["confirm_reencode"] = True
        return self.post("/videos/encode", body)

    def retry_job(
        self, video_id: int, *, profile: str | None = None, reason: str | None = None
    ) -> Any:
        """``POST /videos/{id}/jobs/retry``: retry a ``FAILED`` encode (other profile optional)."""
        body: dict[str, Any] = {}
        if profile is not None:
            body["profile"] = profile
        if reason is not None:
            body["reason"] = reason
        return self.post(f"/videos/{video_id}/jobs/retry", body)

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
    def assign_unsorted(self, video_id: int, *, artist_name: str | None, title: str) -> Any:
        """Assign to ``artist_name``; ``None`` files the video without an artist."""
        target = {"artist_name": artist_name} if artist_name else {"no_artist": True}
        return self.post(f"/unsorted/{video_id}/assign", {**target, "title": title})

    def trash(self) -> list[dict]:
        return self.get("/trash", limit=200)["items"]

    def trash_for(self, video_id: int, kind: str | None = None) -> list[dict]:
        """Trash entries of the video (optionally only one ``kind``)."""
        return [
            t
            for t in self.trash()
            if t["video_id"] == video_id and (kind is None or t["kind"] == kind)
        ]

    def get_setting(self, key: str) -> tuple[dict[str, Any], str]:
        """Entry and its ETag (the revision to send as ``If-Match``)."""
        r = self._request("GET", f"/settings/{key}")
        entry = r.json()
        return entry, r.headers.get("ETag") or str(entry["revision"])

    def put_setting(self, key: str, value: dict[str, Any], comment: str | None = None) -> dict:
        _, etag = self.get_setting(key)
        body: dict[str, Any] = {"value": value}
        if comment:
            body["comment"] = comment
        return self.put(f"/settings/{key}", body, if_match=etag)
