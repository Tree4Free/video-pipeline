# vp-catalog

Design-Doc Abschnitt 8: einziger Schreiber von `catalog.db` (SQLite, WAL), speichert alle Events, projiziert sie auf die Fachtabellen (Zustandsmaschine Abschnitt 10), stellt REST + WebSocket für die Web-UI bereit und liefert die gebaute UI aus (`axum`).
