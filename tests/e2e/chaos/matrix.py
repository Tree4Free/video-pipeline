"""Scenario matrix of the chaos tests (Issue #50); ``README.md`` embeds ``render_table()``."""

from __future__ import annotations

from dataclasses import dataclass


@dataclass(frozen=True)
class Scenario:
    id: str
    fault: str  # kill | restart | disconnect | block_data
    target: str  # compose service (block_data: sub-directory of /data)
    # Phase in which the fault is injected, on the axis ``axis``:
    #   status: video statuses (phases.ORDER)
    #   encode: ``encode_status`` values (phases.ENCODE_ORDER), the video is already stored
    #   event: the window after this event (phases.EVENT_PHASES)
    phase: tuple[str, ...]
    seconds: int = 0  # duration of disconnect / block_data
    videos: int = 3  # inputs per scenario: unique (MPEG-4, gets encoded), unique, duplicate
    axis: str = "status"
    # The fault outlasts the encoder's redelivery window, so the encode ends FAILED by design
    # (design doc 6.6, #267: unreachable storage on the last delivery). Recovery is then a
    # ``vp.job.retry`` after the fault, which must reach DONE.
    retry_failed_encode: bool = False


SCENARIOS: tuple[Scenario, ...] = (
    Scenario("kill-analyzer-ingest", "kill", "analyzer", ("DISCOVERED", "INGESTED")),
    Scenario("kill-analyzer-probed", "kill", "analyzer", ("PROBED",)),
    # HASH_QUEUED is never reached in operation (Design-Doc 10), so PROBED stands in for it
    Scenario("kill-hash-worker", "kill", "hash-worker", ("PROBED", "HASH_QUEUED")),
    Scenario("kill-matcher", "kill", "matcher", ("HASHED",)),
    Scenario("kill-sorter-store", "kill", "sorter", ("SORT_QUEUED",)),
    Scenario("kill-sorter-apply", "kill", "sorter", ("verify.completed",), axis="event"),
    Scenario("kill-encoder-queued", "kill", "encoder", ("QUEUED",), axis="encode"),
    Scenario("kill-encoder-encoding", "kill", "encoder", ("ENCODING",), axis="encode"),
    Scenario("kill-catalog", "kill", "catalog", ("ENCODING",), axis="encode"),
    Scenario("restart-nats-encoding", "restart", "nats", ("ENCODING",), axis="encode"),
    Scenario("restart-nats-hash-queued", "restart", "nats", ("PROBED", "HASH_QUEUED")),
    Scenario("disconnect-encoder", "disconnect", "encoder", ("ENCODING",), 30, axis="encode"),
    Scenario(
        "block-staging",
        "block_data",
        "staging",
        ("ENCODING",),
        30,
        axis="encode",
        retry_failed_encode=True,
    ),
)

HEADER = "| ID | Fault | Target | Phase | Duration |\n|---|---|---|---|---|\n"


def _phase(s: Scenario) -> str:
    if s.axis == "event":
        return f"event: after `{s.phase[0]}`"
    return f"{s.axis}: {' / '.join(s.phase)}"


def render_table(scenarios: tuple[Scenario, ...] = SCENARIOS) -> str:
    rows = [
        f"| `{s.id}` | {s.fault} | `{s.target}` | {_phase(s)} | "
        f"{f'{s.seconds} s' if s.seconds else '–'} |"
        for s in scenarios
    ]
    return HEADER + "\n".join(rows) + "\n"
