"""Scenario matrix of the chaos tests (Issue #50); ``README.md`` embeds ``render_table()``."""

from __future__ import annotations

from dataclasses import dataclass


@dataclass(frozen=True)
class Scenario:
    id: str
    fault: str  # kill | restart | disconnect | block_data
    target: str  # compose service (block_data: sub-directory of /data)
    phase: tuple[str, ...]  # video statuses at which the fault is injected
    seconds: int = 0  # duration of disconnect / block_data
    videos: int = 3  # inputs per scenario: unique, unique, duplicate of a stored video


SCENARIOS: tuple[Scenario, ...] = (
    Scenario("kill-analyzer-ingest", "kill", "analyzer", ("DISCOVERED", "INGESTED")),
    Scenario("kill-analyzer-probed", "kill", "analyzer", ("PROBED",)),
    Scenario("kill-hash-worker", "kill", "hash-worker", ("HASH_QUEUED",)),
    Scenario("kill-matcher", "kill", "matcher", ("HASHED",)),
    Scenario("kill-encoder-encoding", "kill", "encoder", ("ENCODING",)),
    Scenario("kill-encoder-verified", "kill", "encoder", ("VERIFIED",)),
    Scenario("kill-sorter", "kill", "sorter", ("VERIFIED",)),
    Scenario("kill-catalog", "kill", "catalog", ("ENCODING",)),
    Scenario("restart-nats-encoding", "restart", "nats", ("ENCODING",)),
    Scenario("restart-nats-hash-queued", "restart", "nats", ("HASH_QUEUED",)),
    Scenario("disconnect-encoder", "disconnect", "encoder", ("ENCODING",), seconds=30),
    Scenario("block-work", "block_data", "work", ("ENCODING",), seconds=30),
)

HEADER = "| ID | Störung | Ziel | Phase (Status) | Dauer |\n|---|---|---|---|---|\n"


def render_table(scenarios: tuple[Scenario, ...] = SCENARIOS) -> str:
    rows = [
        f"| `{s.id}` | {s.fault} | `{s.target}` | {' / '.join(s.phase)} | "
        f"{f'{s.seconds} s' if s.seconds else '–'} |"
        for s in scenarios
    ]
    return HEADER + "\n".join(rows) + "\n"
