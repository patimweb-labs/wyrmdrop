# WyrmDrop · Architektur und Sicherheitsgrenzen

> Ursprünglicher Plan. Transport und Kopplung sind anders gelöst: QUIC statt WebRTC, SPAKE2 statt Prüftext. Die Gründe stehen in [docs/STATUS.md](docs/STATUS.md).

## Weg einer Datei

Rust mit eframe für den Desktop, separaten Modulen für Transferzustand, Dateisystem und WebRTC. Tokio-Vermittler über WSS mit TLS 1.3, optional coturn. Standarddeployment TCP 443, für TURN zusätzlich UDP 3478 und expliziter UDP-Relay-Bereich. Kurzlebige TURN-Zugänge und Kontingente. Keine Routerfreigaben beim Nutzer voraussetzen. Bei gesperrtem UDP TURN/TLS separat erproben.

1. Sender registriert bei /v1/transfers ein Angebot ohne Dateinamen. Zufällig erzeugter zwölfstelliger Code, fünf Minuten gültig, atomar einmal einlösbar. Identische Fehlermeldung für ungültige und abgelaufene Codes, Begrenzung pro Quelle und global. Server hält nur flüchtige Vermittlungsdaten.
2. ICE sucht einen direkten Pfad. Optional vorab „Nur Relay“ wählen, dann keine direkten Adressen austauschen. Direkte Verbindungen zeigen der Gegenstelle IP-Adressen. LAN-Erkennung per mDNS veröffentlicht nur kurzlebigen Gerätenamen und Protokollversion.
3. Zuverlässiger WebRTC-Datenkanal über DTLS. Vor Metadatenfreigabe tatsächlich ausgehandelte Zertifikatfingerprints beider Seiten über einen unabhängigen Kanal prüfen. Im Pilot vollständigen Prüftext oder QR nutzen. Kurze Prüfwerte erst mit überprüftem Verfahren. Code dient nur der Vermittlung. Bei Abweichung schließen.
4. Sender bestätigt Empfänger. Manifest mit Transfer-ID, relativen Pfadkomponenten, Größe, Änderungsstand und SHA-256 je Datei übertragen. Anzahl, Tiefe, Gesamtlänge und Größenarithmetik begrenzen. Empfänger wählt Ziel und bestätigt. Dateiliste vor der Übertragung stabilisieren und bei Änderungen neu anbieten.
5. Zustände Offered → Verified → Accepted → Sending → Checking → Complete. Pause, Abbruch und Fehler explizit behandeln. Beispielsweise 1 MiB pro Prüfabschnitt in kleinere, vom Datenkanal unterstützte Nachrichten aufteilen. Pufferobergrenze und Rückstau anhand des Sendepuffers. Erst nach dauerhaftem Schreiben bestätigen. Lokales Journal enthält Manifestkennung und bestätigte Abschnitte. Bei Neuverbindung erneut koppeln, Manifest und vorhandene Abschnitte prüfen. Kein blindes Anhängen.
6. In temporäre Datei auf demselben Volume schreiben. Hash der fertigen Datei prüfen, erst danach atomar ins Ziel übernehmen. Bei Abbruch Teildaten löschen oder auf ausdrücklichen Wunsch befristet zum Fortsetzen behalten. Verwerfen räumt auch das Journal auf.

## Grenzen des Empfangs

Zielverzeichnis über sichere, verzeichnisrelative System-APIs öffnen. Absolute Pfade, Elternverweise, Links, Reparse Points, Gerätenamen, alternative Datenströme und Namenskollisionen nach Unicode- oder Großschreibungsnormalisierung behandeln. Keine ausführbaren Rechte übernehmen. Herkunftsmarkierungen des Systems erhalten oder setzen. Dateiintegrität garantiert keine Unbedenklichkeit. Keine Inhalte, Codes oder Schlüssel in Logs.

## Folgeversionen

Browserempfang zunächst nur für geprüfte Größen und Browser mit geeignetem Schreibpfad. Dynamisch gelieferter Webcode erfordert Vertrauen in den Betreiber. Offline-Ablage separat mit gepflegter Streaming-Verschlüsselung für bestätigte Empfängerschlüssel planen. Speicherquote, Ablauf, Widerruf vor Download und Löschung inklusive Backups dokumentieren. Kein Rückruf bereits gespeicherter Kopien.

Referenz für den Transport ist die [WebRTC-Sicherheitsarchitektur](https://www.rfc-editor.org/rfc/rfc8827.html).
