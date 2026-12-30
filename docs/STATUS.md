# Stand

Stand 30.12.2026, Version 0.2.1. App, Vermittler und Übertragung laufen auf Linux. Das erste Release dient dem Ausprobieren, nicht unabhängig geprüft.

## 0.2.1

Schließt die Schwachstelle RUSTSEC-2026-0740 in der Bibliothek zbus (Linux). Verhalten und Protokoll sind wie in 0.2.0.

## Sicherheit in 0.2.0

- **Hybrider Schlüsseltausch:** Mit den beiden SPAKE2-Nachrichten reist ein ML-KEM-768-Tausch (aws-lc-rs). Der gemeinsame Schlüssel ist HMAC-SHA256 über beide Geheimnisse und beide vollständigen Nachrichten, daraus entstehen alle Verbindungen, direkt und über den Vermittler. Der Code entscheidet weiterhin, wer teilnehmen darf. ML-KEM schützt den Inhalt, falls SPAKE2 und X25519 später fallen. 0.1.0 und 0.2.0 verstehen sich nicht.
- **Pakete und Updates:** Setup, DMG, DEB und RPM, signierte Updateliste, signierte Prüfsummen, Herkunftsnachweis von GitHub.
- Geprüft auf Linux mit `cargo test --workspace --locked`: 43 bestanden, die beiden Tests für volles Zielmedium und Durchsatz liefen nicht.
- Bis 0.1.0 ließen sich die Tests unter Windows nicht übersetzen, weil `#[cfg(unix)]` am falschen Test stand. Jetzt laufen sie dort bei jedem Release mit, auch der Schutz vor Verknüpfungen aus dem Zielordner hinaus.

## Abweichungen vom Plan

| Plan | Umsetzung | Grund |
| --- | --- | --- |
| WebRTC-Datenkanal, coturn mit eigenem Portbereich | QUIC auf dem direkten Weg, sonst über die WebSocket-Verbindung des Vermittlers | TCP 443 genügt, ein UDP-Port ist freiwillig |
| Fingerprints über einen anderen Weg vergleichen | Der Code selbst prüft die Gegenstelle: vier Ziffern findet der Vermittler, acht bleiben bei den Geräten und gehen in SPAKE2 | Wer dazwischen sitzt, auch der Vermittler, hat genau einen Versuch unter 100 Millionen, und er fällt auf |

Danach schützt Noise (NNpsk0, ChaCha20-Poly1305) jede Verbindung mit frischen Schlüsseln, auf beiden Wegen gleich. **Risiko:** Die Bibliothek `spake2` ist nach eigener Angabe nicht unabhängig geprüft. An ihr hängt, dass nur der richtige Partner hereinkommt; ML-KEM ersetzt das nicht. Bis zu einer Prüfung bleibt es bei „zum Ausprobieren“.

## Geprüft

Beim letzten Linux-Durchlauf bestanden 39 Tests mit `cargo test --workspace --locked`. Die separaten Tests für ein volles Zielmedium und die große Durchsatzmessung liefen bei diesem Durchgang nicht. Formatierung, Workspace-Build und Clippy mit `--all-targets -- -D warnings` waren fehlerfrei.

Zwei getrennte App-Prozesse unter Xvfb übertrugen eine synthetische Datei mit 260 MiB direkt in 57 Sekunden bei einem Limit von 40 Mbit/s. Der Vergleich mit `cmp` bestätigte identische Inhalte. Die abgewählte zweite Datei fehlte wie erwartet im Ziel und erschien als übersprungen im Bericht.

Beim Fortsetzen wird eine nachträglich veränderte Datei auch bei gleicher Größe erkannt. Alte Abschlussvermerke ohne Prüfsumme gelten nicht als Nachweis. Bei „Beide behalten“ kann dadurch eine weitere Kopie entstehen. Unter Windows setzt das Ablegen ohne Überschreiben derzeit ein Dateisystem mit Hardlink-Unterstützung voraus.

`cargo test --workspace`, Vermittler und beide Geräte auf einem Rechner, erfundene Daten.

| Etappe | Prüfung | Ergebnis |
| --- | --- | --- |
| D0 | Direkt und über den Vermittler | bestanden |
| D0 | Falscher Code | beide Seiten enden, kein Dateiname geht hinaus, der Code ist verbraucht |
| D1 | Vier Geräte mit demselben Code | genau eines kommt durch |
| D1 | Prüfsummen der angekommenen Dateien, unabhängig nachgerechnet | gleich |
| D1 | Abbruch | keine scheinbar fertige Datei |
| D2 | Umlaute, leere Dateien und Ordner, gefährliche Namen, Links im Zielordner, 20.000 zufällige Listen | nichts außerhalb des Zielordners |
| D3 | Leitung getrennt, dann beide Seiten neu mit neuem Code | geht weiter, von 40 MB kamen nach dem Neustart noch 25 MB |
| D3 | Beschädigter Abschnitt auf der Platte | wird neu geholt |
| D3 | Quelle ändert sich vor dem Senden | Datei bleibt aus, der Rest kommt an |
| D4 | Pause und Ende von beiden Seiten | bestanden, Ende unter 4 s |

| D3 | Empfänger mitten in der Übertragung mit SIGKILL beendet, neu gestartet, neuer Code | geht weiter: 18 von 97 MB waren schon da, alle Dateien gleich |
| D4 | 10.000 kleine Dateien in 100 Ordnern | 3,2 s, vollständig |
| D4 | Zielordner mit 20 MB für 30 MB | „Schreiben nicht möglich“, keine scheinbar fertige Datei |
| D4 | 2 % der UDP-Pakete verworfen (nftables im eigenen Netz-Namensraum) | direkter Weg, Prüfsummen gleich |
| D4 | Tempo auf 2 MB/s begrenzt | 6 MB brauchen etwa 3 s |
| D4 | Angefangenes löschen | nur der Teilordner verschwindet (Test im Kern) |

App: zwei echte Fenster auf eigenen Bildschirmen (Xvfb), vom Code bis „Übertragung fertig“, mit Pause und Fortsetzen, Inhalt danach mit `diff -r` verglichen. Dazu Breite 380 Punkte auf Ukrainisch, Einstellungen und drei Designs angesehen. Dateien kamen dabei als Aufrufargumente in die App.

Container: mit Podman gebaut, nur lesbar und ohne Rechte gestartet, `gesund` und `/holen` antworten. Die Compose-Konfiguration bestand `docker compose config -q`. Ein Start über Compose steht noch aus.

Volles Ziel nachstellen: `WYRMDROP_VOLL=/kleiner/ordner cargo test -p wyrmdrop-client a_full_disk -- --ignored`

Messung mit 10 GiB, Vermittler und beide Geräte in einem Prozess:

```sh
WYRMDROP_GB=10 WYRMDROP_ORDNER=/pfad cargo test --release -p wyrmdrop-client measured -- --ignored --nocapture
```

| Weg | Tempo | zusätzlicher Speicher |
| --- | --- | --- |
| direkt | 151 MB/s | 128 MB |
| über den Vermittler | 384 MB/s | 4 MB |

Die Speicherzahl umfasst beide Geräte und den Vermittler. Der direkte Weg ist hier langsamer, vermutlich wegen der zweiten Verschlüsselung durch QUIC. Die Ursache ist nicht gemessen.

## Offen

- Prüfung auf Windows und macOS (Ablauf liegt bereit, läuft erst mit dem Spiegel auf GitHub)
- Direkter Weg durch echte Router, WLAN-Wechsel an echten Geräten
- Ziehen und Ablegen sowie die Auswahlfenster des Systems wurden nicht von Hand geprüft
- Suche im lokalen Netz, unabhängige Sicherheitsprüfung
