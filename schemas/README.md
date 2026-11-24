# Schemas

Einzige Quelle der Wahrheit für alle Nachrichten (Design-Doc 3.4, 4.2, 4.3, 4.5).

```
schemas/
├── envelope.schema.json        Event-Umschlag (id, type, version, source, time, subject, correlation_id, causation_id, data)
├── events/<type>.v<N>.schema.json    z. B. video.ingested.v1.schema.json
├── commands/<type>.v<N>.schema.json  z. B. duplicate.resolve.v1.schema.json
└── config/<service>.schema.json      Konfiguration je Service (KV-Bucket vp-config)
```

Regeln:
- JSON Schema Draft 2020-12, `additionalProperties: false` für Payloads.
- Breaking Changes nur über eine neue Versionsdatei (`.v2`); Services akzeptieren aktuelle und vorherige Version (Design-Doc 11.1).
- Rust-Typen (`typify`) und Python-Modelle (`datamodel-code-generator`) werden generiert; CI prüft, dass der generierte Code aktuell ist.
