# vp-hash-service

Design-Doc 5.3/5.4. Ein Image, zwei Rollen:

- `worker`: zustandslos, holt Jobs aus `vp.hash.requested`, dekodiert (QSV / VideoToolbox / Software), berechnet PDQ-Frame-Hashes mit Ausdünnung und meldet `vp.video.hashed`.
- `matcher`: genau eine Instanz, hält den FAISS-Binärindex, sucht Kandidaten, berechnet vPDQ-Match-Werte, meldet `vp.match.completed`.

```bash
cd python/hash-service && pip install -e '.[dev]' && pytest
```
