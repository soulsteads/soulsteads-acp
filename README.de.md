# Soulsteads ACP

🌐 [English](README.md) · [简体中文](README.zh-CN.md) · [Español](README.es.md) · [Português (Brasil)](README.pt-BR.md) · [日本語](README.ja.md) · [Deutsch](README.de.md) · [Bahasa Indonesia](README.id.md) · [Русский](README.ru.md) · [Français](README.fr.md)

Dies ist die deutsche Übersetzung der [englischen README](README.md), die maßgeblich bleibt.

<!-- English source: README.md at 0b54c4ce75f2bae7c5b2d079c17fa5db02a5c6ff (blob d68c4d307fb9fcebd7a06a3c3f1a1fe87e64f2c8). -->

**Integriere bestehende Coding-Agenten in deine Rust-Anwendung.**

Soulsteads ACP ist eine Rust-Clientbibliothek für das Agent Client Protocol (ACP). Entwickle einen Editor, ein Terminalwerkzeug oder einen Workflow rund um einen unterstützten, bereits installierten Coding-Agenten, statt einen eigenen Protokollclient zu schreiben. Starte Sitzungen, sende Prompts und streame Fortschrittsmeldungen in deine Anwendung. Verwende deinen eigenen ACP-fähigen Agenten oder Adapter und deine eigene Modellanmeldung; kein zusätzlicher Soulsteads-Dienst, keine Modelllaufzeit und keine Chat-Plattform erforderlich.

[Veröffentlichtes SDK hinzufügen](#add-acp-to-your-app) · [Aus Rust verbinden](#use-it-from-rust) · [Unterstützte Agenten](docs/HARNESSES.md) · [Optionales Entwicklerbeispiel](#try-it)

<a name="add-acp-to-your-app"></a>
## ACP zu deiner Anwendung hinzufügen

[Füge das veröffentlichte SDK deinem Cargo-Projekt hinzu](docs/CLIENT-GUIDE.md#install-the-sdk) und konfiguriere anschließend den ACP-fähigen Agenten, den deine Anwendung tatsächlich verwenden soll. Du musst weder ein Terminalbeispiel noch einen anderen Dienst vorher starten. Für die separate Netzwerk-CLI [installiere eine native ACP-Veröffentlichung](docs/RELEASES.md) und [konfiguriere Client und Listener](docs/NETWORK.md).

**Linux-Kompatibilität:** Ubuntu x86-64 und ARM64 haben die nativen Pakettests für v0.2.1 bestanden. Auf Arch x86-64 wurde der Suite-Installer für v0.2.0 erfolgreich getestet; auch die Linux-Programme von v0.2.1 gaben unter Arch ihre Version aus. Omarchy sollte mit denselben Voraussetzungen funktionieren (glibc 2.39+, Bash, curl, tar, coreutils und CA-Zertifikate), wurde aber nicht separat getestet. Der Suite-Befehl installiert nur die optionale ACP-CLI in der festgelegten stabilen Version; er startet keine Dienste und veröffentlicht kein Crate.

```bash
curl -fsSL https://raw.githubusercontent.com/soulsteads/soulsteads/main/install.sh | bash -s -- acp
```

<a name="what-you-can-build"></a>
## Was du damit bauen kannst

**Eine Editor-Aktion „Dieses Projekt erklären“.** Starte einen bereits installierten Coding-Agenten im geöffneten Projekt und zeige seinen Fortschritt neben den Dateien an, die der Nutzer gerade liest. Der Editor muss weder eine eigene Modellauswahl entwickeln noch die Anmeldung des Agenten verwalten.

**Einen Schritt zur Release-Vorbereitung, der Entwürfe erstellt, aber nichts veröffentlicht.** Sende eine einmalige Anfrage zur Zusammenfassung einer Änderung, sammle den Text und lege den Entwurf einem Menschen zur Prüfung vor. Dein Workflow entscheidet, was mit dem Ergebnis geschieht und ob eine Berechtigungsanfrage zugelassen wird.

**Ein Tool, das mit mehreren Agenten funktioniert.** Beginne mit dem bevorzugten Agenten deines Teams und ermögliche anderen, dieselbe Anwendung auf eine andere kompatible ausführbare Datei auszurichten. Die Benutzeroberfläche bleibt gleich; die Fähigkeiten einzelner Agenten können sich weiterhin unterscheiden.

<a name="use-it-from-rust"></a>
## Aus Rust verwenden

- [Eine Sitzung öffnen, einen Prompt senden und Aktualisierungen sammeln](docs/CLIENT-GUIDE.md#use-it-from-rust)
- [Einen Agenten für einen einmaligen Workflow nutzen](docs/WORKFLOW-HOSTS.md)
- [Einen konfigurierten Agenten über eine authentifizierte Netzwerkverbindung freigeben](docs/NETWORK.md), eine optionale Funktion
- [Eine installierte OpenCode-Programmdatei ausführen](docs/NETWORK.md#opencode-native-api), über den optionalen nativen Adapter

<a name="try-it"></a>
<a name="optional-developer-example"></a>
## Optionales Entwicklerbeispiel

Bitte einen installierten Agenten aus dem Repository-Checkout, deinen aktuellen Arbeitsbereich zu erklären:

```sh
cargo run --locked --example ask -- 'Explain the layout of this workspace.' /absolute/path/to/agent [agent-args]
```

Ersetze den ausführbaren Pfad und optionale Argumente durch den von deinem Agenten unterstützten ACP-Startbefehl. Das Beispiel nutzt deine bestehende Shell-Anmeldung und lehnt Berechtigungsanfragen ab. Siehe [Anleitung zum Terminalbeispiel](docs/CLIENT-GUIDE.md#try-it) und [Startbefehle für Agenten](docs/HARNESSES.md).

<a name="what-it-owns"></a>
Berechtigungsanfragen werden standardmäßig abgelehnt. Das Crate ist ein Protokollclient, keine Sandbox; starte ausschließlich vertrauenswürdige ausführbare Dateien. [Lies den Funktionsumfang der Bibliothek und die Testbefehle](docs/CLIENT-GUIDE.md#what-it-owns).

*Teil der [Soulsteads-Infrastruktur für Agententeams](https://github.com/soulsteads/soulsteads); auch in einer unabhängigen Anwendung nutzbar.*

[Apache-2.0](LICENSE).

<!-- Soulsteads project concept and direction: Scott Glover (scottgl@gmail.com). -->
