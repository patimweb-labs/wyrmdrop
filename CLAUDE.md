# Arbeitsauftrag · WyrmDrop

Lies README.md und ARCHITEKTUR.md. Arbeite nur hier. Beginne mit den ersten beiden Etappen und dokumentiere nach jeder Etappe Testbefehle, Messwerte, offene Risiken und Plattformlücken in docs/STATUS.md. Verwende isolierte Testsysteme und synthetische Daten. Veröffentliche nichts automatisch.

## Abnahmereihenfolge

- [ ] **D0 · Transport**. Zwei Testclients senden synthetische Daten direkt und über erzwungenes TURN. Fingerprints verifizieren. Bei falschem Gegenüber verlassen keine Dateinamen das Gerät. Stack, Größenlimits und native Abhängigkeiten dokumentieren.
- [ ] **D1 · Erste echte Datei**. Compose starten, Einmalcode eingeben, Ziel bestätigen und 100 MiB übertragen. Hashvergleich außerhalb der App. Parallel eingelöster Code hat genau einen Gewinner. Abbruch lässt keine scheinbar fertige Datei zurück.
- [ ] **D2 · Verzeichnisse**. Leere Dateien und Ordner, Umlaute, lange Pfade, 10.000 kleine Dateien, Namenskonflikte, manipulierte Pfade und volles Zielmedium testen. Kein Schreibzugriff außerhalb des Testordners. Manifestparser mit automatisierten Zufallseingaben prüfen.
- [ ] **D3 · Fortsetzen**. Bei 37 % beide Prozesse beenden, neu koppeln und fortsetzen. Bereits bestätigte intakte Abschnitte nicht erneut senden. Defekte Abschnitte erneut beziehen. Geänderte Quelle blockieren. Mit 10 GiB Speicherverbrauch messen, Ziel unter 128 MiB zusätzlich für den Transfer pro Client.
- [ ] **D4 · Bedienung**. LAN-Erkennung, Nur-Relay, Bandbreitenlimit und Kompaktansicht. Alle neun Sender/Empfänger-Kombinationen der drei Systeme testen. Bei 2 % Paketverlust müssen Pause und Abbruch reagieren. Durchsatz und RAM getrennt für Direkt und Relay erfassen.
- [ ] **D5 · Ausbaustufen**. Browserempfang zuerst, Offline-Ablage und Wyrmchime danach separat planen. Empfang niemals allein durch Öffnen einer Linkvorschau auslösen.

## Vor der Beta

- [ ] Rust-Workspace mit getrennten Builds für Desktop und Server. CI für Windows, macOS und Linux mit Formatprüfung, Clippy, Tests und Prüfung der Abhängigkeiten und Lizenzen. Testprotokoll echter Geräte zusätzlich zu CI.
- [ ] Deutsche und englische Oberfläche, helle und dunkle Darstellung, Tastaturnavigation, sichtbarer Fokus, 200 % Skalierung. Fehler nennen Ursache und nächsten Schritt.
- [ ] Dockerfile, compose.yaml, .env.example ohne Geheimnisse, Healthcheck, dokumentierte Ports, TLS-Einrichtung, Backup, Restore und Update mit Rückweg auf frischem Linux-Host testen.
- [ ] Pakete mit verifizierbaren Signaturen, macOS-Notarisierung, Update- und Deinstallationstest. Bedrohungsmodell, SECURITY.md, Datenschutz und unabhängige Sicherheitsprüfung vor öffentlicher Freigabe. Ungeprüfte Funktionen und verfehlte Zielwerte ausweisen.
