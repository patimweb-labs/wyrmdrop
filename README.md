<img src="docs/symbol.png" alt="" width="88" align="right">

# WyrmDrop

Dateien und Ordner von Gerät zu Gerät geben, ohne sie irgendwo hochzuladen. Du nennst einen Code, bestätigst das andere Gerät, und los geht es. Bricht die Verbindung ab, geht es beim letzten geprüften Abschnitt weiter. Den Server, über den sich die Geräte finden, betreibst du selbst. Gebaut in Rust für Windows, macOS und Linux.

![Eine laufende Übertragung mit Fortschritt, Geschwindigkeit, Restzeit und Verlauf](docs/main.png)

> **In Arbeit.** App, Server und Fortsetzen laufen auf Linux. Es fehlen noch fertige Downloads, Tests auf Windows, macOS und zwischen echten Anschlüssen sowie eine unabhängige Sicherheitsprüfung. Was geprüft ist, steht in [docs/STATUS.md](docs/STATUS.md).

## So geht es

1. **Senden:** Dateien oder Ordner auf das Fenster ziehen und „Code erzeugen“ wählen.
2. **Code nennen:** Zwölf Ziffern zum Vorlesen oder ein Link. Er gilt fünf Minuten und nur einmal.
3. **Bestätigen:** Du siehst, wer den Code benutzt hat. Vorher erfährt das andere Gerät nichts über deine Dateien.
4. **Annehmen:** Dein Gegenüber sieht Namen, Größe und freien Platz, wählt ab, was es nicht will, und bestimmt den Ordner.

| Start | Angebot |
| --- | --- |
| ![Zwei Schaltflächen: Senden und Empfangen](docs/start.png) | ![Finn bietet zwei Dateien an. Beide lassen sich einzeln oder zusammen auswählen.](docs/angebot.png) |

## Sicher

- **Ende zu Ende verschlüsselt**, auf jedem Weg. Der Server kennt nur die ersten vier Ziffern des Codes. Wer die anderen acht rät, auch der Server selbst, hat genau einen Versuch, und der fällt auf.
- **Direkt, wenn es geht.** Sonst reicht der Server die verschlüsselten Daten durch und speichert nichts. Mit „Nur über den Server“ erfährt die andere Person deine Internetadresse nicht.
- **Geprüft, bevor es zählt.** Eine Datei bekommt ihren Namen erst, wenn ihre Prüfsumme stimmt.
- **Nichts landet daneben.** Gefährliche Namen und Verknüpfungen führen nicht aus dem Zielordner hinaus. Vorhandene Dateien bleiben, solange du nicht „Ersetzen“ wählst. Geöffnet wird nie etwas von selbst.

Der Betreiber des Servers sieht, wer wann mit welcher Internetadresse verbunden ist und wie viel er durchreicht, aber keine Dateinamen.

## Alles im Blick

Geschwindigkeit mit Verlauf und Spitze, Restzeit, Pause auf beiden Seiten und eine Grenze für das Tempo, damit andere im Haus noch surfen können. Die Zusammenfassung trennt übertragene Daten, wiederverwendete Daten und übersprungene Dateien. Beim Fortsetzen prüft die App auch bereits fertig geschriebene Dateien anhand ihrer Prüfsumme. Eine Liste früherer Übertragungen wird nicht geführt.

Zwölf Sprachen, vier Designs, Tray und Autostart wie bei [Wyrmchime](https://github.com/patimweb-labs/wyrmchime):

![WyrmDrop in den Designs Königreich und Ödland](docs/designs.png)

## Eigener Server

Ein Container. Davor gehört ein Proxy mit HTTPS, etwa nginx, der WebSockets an Port 8097 weitergibt.

```bash
cp .env.example .env   # Kennwort eintragen
docker compose up -d --build
```

Das Kennwort braucht nur, wer sendet. Es gilt in der App bis zum Beenden und wird beim nächsten Speichern aus älteren Einstellungsdateien entfernt. UDP-Port 8444 am Router ist freiwillig: Mit ihm finden Geräte auch übers Internet einen direkten Weg.

## Selbst bauen

Rust 1.100 (wird über `rust-toolchain.toml` gewählt).

```bash
cargo build --release -p wyrmdrop
cargo test --workspace --locked
```

## Was noch kommt

1. **Fertige Downloads** für Windows, macOS und Linux.
2. **In der Nähe:** Geräte im selben Netz ohne Code finden.
3. **Empfangen im Browser**, ohne App.

## Mehr

[Stand und Prüfungen](docs/STATUS.md) · [Technik und Sicherheitsgrenzen](ARCHITEKTUR.md)

Lizenz: GPL-3.0-only.
