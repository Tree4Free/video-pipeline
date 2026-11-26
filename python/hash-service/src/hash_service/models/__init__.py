"""Aus `schemas/` erzeugte pydantic-Modelle und die Subject↔Payload-Registry.

Erzeugt mit `tools/codegen.sh`; handgeschrieben sind nur `_base.py` und diese Datei.
"""

from hash_service.models._base import CatalogEntry, QueryEntry, SchemaModel
from hash_service.models.generated import *  # noqa: F403
from hash_service.models.registry import CATALOG, PAYLOADS, QUERIES, SUBJECTS

__all__ = [
    "CATALOG",
    "PAYLOADS",
    "QUERIES",
    "SUBJECTS",
    "CatalogEntry",
    "QueryEntry",
    "SchemaModel",
]
