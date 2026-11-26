"""Handgeschriebene Basis der generierten pydantic-Modelle."""

from dataclasses import dataclass
from typing import Literal

from pydantic import BaseModel, ConfigDict


class SchemaModel(BaseModel):
    """Basisklasse aller aus `schemas/` erzeugten Modelle.

    `python-re` ist nötig, weil `logical-path.schema.json` ein Lookahead-Pattern nutzt, das
    pydantics Standard-Engine (Rust-`regex`) nicht kennt.
    """

    model_config = ConfigDict(regex_engine="python-re", extra="forbid", populate_by_name=True)


@dataclass(frozen=True)
class CatalogEntry:
    """Ein Eintrag aus `schemas/catalog.json`."""

    subject: str
    type: str
    version: int
    kind: Literal["event", "command"]
    stream: str | None
    persistent: bool
    schema: str
    example: str


@dataclass(frozen=True)
class QueryEntry:
    """Eine Request/Reply-Abfrage aus `schemas/catalog.json` (Schlüssel `queries`)."""

    subject: str
    name: str
    version: int
    request_schema: str
    response_schema: str
    request: type[SchemaModel]
    response: type[SchemaModel]
