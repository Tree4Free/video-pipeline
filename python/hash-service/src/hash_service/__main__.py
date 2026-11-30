"""Einstiegspunkt. Ein Image, zwei Rollen: `worker` (n-fach) und `matcher` (genau einmal)."""

import argparse
import asyncio
import logging
import sys
from importlib import metadata
from typing import Literal

LOCK_EXIT_CODE = 2
ROLES = ("worker", "matcher")
SERVICE_BY_ROLE: dict[str, Literal["hash-worker", "matcher"]] = {
    "worker": "hash-worker",
    "matcher": "matcher",
}

logger = logging.getLogger("hash_service")


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(prog="vp-hash-service")
    parser.add_argument("--version", action="version", version=f"vp-hash-service {_version()}")
    parser.add_argument("role", choices=ROLES, help="Rolle dieses Prozesses")
    return parser


def _version() -> str:
    try:
        return metadata.version("vp-hash-service")
    except metadata.PackageNotFoundError:
        return "0.0.0"


async def _run(role: str) -> int:
    from hash_service.runtime.service import ServiceRuntime

    lock = None
    if role == "matcher":
        from hash_service.lock import InstanceLock, LockError

        lock = InstanceLock.in_state_dir()
        try:
            lock.acquire()
        except LockError as e:
            logger.error("another matcher instance is running", extra={"error": str(e)})
            return LOCK_EXIT_CODE
        except OSError as e:
            logger.error("matcher lock unavailable", extra={"error": str(e)})
            return 1

    try:
        runtime = await ServiceRuntime.start(SERVICE_BY_ROLE[role], version=_version())
    except TimeoutError:
        logger.error("startup failed: NATS nicht erreichbar (Timeout)", extra={"role": role})
        return 1
    except Exception as e:  # noqa: BLE001
        logger.error("startup failed", extra={"role": role, "error": str(e) or type(e).__name__})
        return 1
    if role == "worker":
        from hash_service.devfaults import warn_if_active
        from hash_service.worker import run_worker

        warn_if_active()

        try:
            await run_worker(runtime)
        except Exception as e:  # noqa: BLE001
            logger.error("worker failed", extra={"error": str(e) or type(e).__name__})
            runtime.stop.set()
            await runtime.run_until_stopped()
            return 1
    elif role == "matcher":
        from hash_service.matcher_service import run_matcher

        try:
            await run_matcher(runtime)
        except Exception as e:  # noqa: BLE001
            logger.error("matcher failed", extra={"error": str(e) or type(e).__name__})
            runtime.stop.set()
            await runtime.run_until_stopped()
            return 1
    await runtime.run_until_stopped()
    return 0


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    from hash_service.runtime.logging import init_logging

    init_logging(SERVICE_BY_ROLE[args.role])
    return asyncio.run(_run(args.role))


if __name__ == "__main__":
    sys.exit(main())
