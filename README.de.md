# Audio Smithy

**Ton schneiden, säubern und umwandeln.** Für macOS, Windows und Linux, auf Deutsch und Englisch.

[English](README.md) · Deutsch

![Audio Smithy](assets/screenshot.webp)

## Was die App kann

- **Einfach:** eine Datei öffnen, einen Teil auswählen, schneiden, exportieren. Kürzt auch stille Enden, mindert Rauschen, gleicht die Lautheit an und teilt eine Aufnahme an Marken.
- **Erweitert:** mehrere Spuren mit Clips zum Verschieben, Teilen und Überblenden, ein Mischpult, Effekte und ein gemeinsamer Export.
- **Ordner umwandeln:** viele Dateien auf einmal, auf Wunsch gleich laut.
- **Aufnehmen:** Knopf oder `R` drücken, dann Stopp. Die Aufnahme wird laufend gespeichert.
- **Sprache zu Text** und **Stimme und Musik trennen**, beides auf dem Computer.
- **Absturzsicherung:** Ungesicherte Arbeit wird nach einem Absturz wieder angeboten.

Öffnet WAV, MP3, FLAC, M4A, OGG, Opus, AIFF und viele andere Formate sowie den Ton von Videos. Schreibt WAV, FLAC,
MP3, M4A (AAC) und Opus. `?` zeigt in der App die Tastenkürzel.

## Download

Die Datei für das eigene System steht unter [Neueste Version](https://github.com/JustSomeInu/audio-smithy/releases/latest). Alles Nötige ist enthalten.

| System | Datei |
| --- | --- |
| macOS (Apple-Chip) | `Audio-Smithy_<Version>_aarch64.dmg` |
| Windows (64 Bit) | `Audio-Smithy_<Version>_x64-setup.exe` |
| Linux (64 Bit) | `Audio-Smithy_<Version>_amd64.AppImage` |

Der [Smithy Hub](https://github.com/JustSomeInu/smithy-hub/releases/latest) installiert und aktualisiert alle Smithy-Apps an einem Ort.

Zum Prüfen eines Downloads `SHA256SUMS.txt` von derselben Seite daneben legen und
`sha256sum -c --ignore-missing SHA256SUMS.txt` ausführen (macOS: `shasum -a 256 -c --ignore-missing SHA256SUMS.txt`).
Unter Windows das Ergebnis von `Get-FileHash <Datei>` in PowerShell mit der Liste vergleichen.

### Erster Start

Die Apps sind nicht mit einem bezahlten Zertifikat signiert, deshalb warnen macOS und Windows einmal.

- **macOS:** Die App öffnen und die Warnung schließen. Dann unter **Systemeinstellungen → Datenschutz & Sicherheit**
  bis zum Hinweis auf Audio Smithy blättern und **Dennoch öffnen** wählen.
- **Windows:** Erscheint SmartScreen, **Weitere Informationen** und dann **Trotzdem ausführen** wählen.
- **Linux:** Die `.AppImage` ausführbar machen (Dateieigenschaften oder `chmod +x`) und starten.

### Aktualisieren

Die neue Version über die alte installieren: die neue `-setup.exe` ausführen, die App in den Programmen ersetzen oder
die `.AppImage` austauschen. Einstellungen bleiben erhalten.

## So geht es

1. Eine Audiodatei oder ein Video ins Fenster ziehen oder **Aufnehmen** drücken.
2. Über die Wellenform ziehen, um einen Teil auszuwählen. Diesen herausschneiden oder nur ihn behalten.
3. Oben rechts ein Format wählen und den Exportknopf daneben drücken.

Die `Leertaste` spielt ab und hält an, und jede Änderung lässt sich rückgängig machen.

## Einstellungen erklärt

**Einfach** bearbeitet eine Datei. **Erweitert** hat mehrere Spuren, Effekte und ein Mischpult.

### Format beim Export

| Format | Wofür |
| --- | --- |
| WAV | Genau und groß, zum Weiterbearbeiten. |
| FLAC | Ebenso genau, aber kleiner. |
| MP3 | Läuft überall. |
| M4A (AAC) | Klingt bei gleicher Größe besser als MP3 und läuft auf den meisten Geräten. |
| Opus | Der beste Klang für die Größe. Manche ältere Geräte spielen es nicht ab. |

Einfach verwendet jeweils eine gute Qualität. In Erweitert und für Ordner lässt sie sich wählen: Mehr Bit oder kbps
klingen besser und ergeben größere Dateien. **Titel & Interpret** neben dem Format kommen mit in die Datei.

### Rauschen mindern

| Einstellung | Bedeutung |
| --- | --- |
| Rauschprobe | Ein Stück nur mit Rauschen, aus dem die App lernt, was weg soll. Sie findet die **leiseste Stelle** selbst oder nimmt die Auswahl. |
| Mindern um | Wie viel leiser das Rauschen wird. Anfangs 18 dB; zu viel lässt Stimmen hohl klingen. |
| Original, Bereinigt, Entfernt | Vor dem Anwenden anhören. Ist in **Entfernt** die Stimme zu hören, weniger mindern. |

### Lautheit anpassen

| Einstellung | Bedeutung |
| --- | --- |
| Ziel | Wie laut das Ergebnis wird: **Podcast** (-16 LUFS), **Streaming** (-14), **Rundfunk** (-23) oder ein eigener Wert. Näher an null ist lauter. |
| Obergrenze | Der lauteste erlaubte Moment. Anfangs -1 dBTP, das verhindert Verzerrungen. |

### Marken und geteilter Export

Marken teilen eine Aufnahme in Abschnitte, die einzeln gespeichert werden. **Stille Pausen finden** setzt sie von
selbst: **Leiser als** legt fest, was als Stille gilt (anfangs -50 dB), **für mindestens**, wie lange sie dauert (1 Sekunde).

### Ordner umwandeln

| Einstellung | Bedeutung |
| --- | --- |
| Umwandeln, Zielordner | Der Ordner mit den Dateien und der für die Ergebnisse. |
| Mit Unterordnern | Nimmt auch die Ordner darin. |
| Format, Qualität, Abtastrate | Wie gespeichert wird. **Wie Original** behält die Abtastrate. |
| Lautheit | Macht alle Dateien gleich laut oder lässt sie **Unverändert**. |
| Interpret | Kommt in jede Datei. Leer bleibt, was schon darin steht. |

### Sprache zu Text

Die **Sprache** wird erkannt oder gewählt. **Genauigkeit** (Erweitert) wählt das Sprachmodell: **Gut, am schnellsten**
(190 MB), **Besser, langsam** (540 MB) oder **Am besten, langsam** (570 MB).

### Erweitert: Spuren

| Einstellung | Bedeutung |
| --- | --- |
| Stumm, Solo | Schaltet eine Spur stumm oder spielt nur diese. |
| Pegel, Pan | Wie laut eine Spur ist und ob sie eher links oder rechts klingt. |
| Spektrogramm | Zeigt, welche Frequenzen wann klingen. Hilft, Brummen oder Knacken zu finden. |

### Erweitert: Effekte

Sie wirken auf die Auswahl oder die aktive Spur.

| Effekt | Was er tut |
| --- | --- |
| Normalisieren / Verstärken | Hebt den lautesten Moment auf einen festen Pegel oder macht alles um einen festen Betrag lauter oder leiser. |
| Kompressor | Gleicht laut und leise an. Über der **Schwelle** wird der Ton leiser, bei höherem **Verhältnis** stärker. **Ansprechzeit** und **Abklingzeit** sagen, wie schnell das beginnt und endet, der **Aufholpegel** hebt das Ganze wieder an. |
| Grafischer / parametrischer EQ | Hebt oder senkt Bässe, Mitten und Höhen. **Hochpass** entfernt Rumpeln, **Tiefpass** Zischen. |
| Rauschminderung | Schnell und ohne Rauschprobe. Mehr **Stärke** entfernt mehr, kann aber wässrig klingen. |
| Tempo / Tonhöhe ändern | Ändert beides zusammen, nur das Tempo oder nur die Tonhöhe. |
| Umkehren | Spielt rückwärts. |
| Stille erzeugen, Auswahl stummschalten | Fügt eine Pause ein oder macht die Auswahl still. |

**Mix exportieren** fügt alle hörbaren Spuren zusammen, für das ganze Projekt oder die Auswahl.

### Unter „⋯“

| Einstellung | Bedeutung |
| --- | --- |
| Absturzsicherung | Hält eine Kopie ungesicherter Arbeit bereit, bis 8 GB, und bietet sie nach einem Absturz an. Anfangs an. Beim normalen Schließen wird sie gelöscht. |
| Neue Versionen melden | Fragt GitHub einmal pro Start. Anfangs an. |
| Wenn fertig (Erweitert) | Nach einem Ordner oder Mix: einen Ton abspielen, den Ordner öffnen oder den Computer in den Ruhezustand versetzen. Anfangs alles aus. |

## Gut zu wissen

- **Sprache zu Text** steht im Effektmenü (der Welle), für die ganze Datei oder die Auswahl. Der Text lässt sich verbessern, kopieren und als Text oder Untertitel speichern. Spracherkennung macht Fehler. Nötig ist ein Prozessor mit AVX2 (die meisten ab 2013).
- **Stimme und Musik trennen** steht ebenfalls dort. Einfach speichert zwei Dateien, Erweitert legt zwei Spuren an. Gedacht ist es für Lieder und Sprache mit Musik; ein Rest des einen bleibt immer im anderen. Das Modell hat 35 MB, auf älteren Computern dauert es lange.
- **Sprache der App:** Sie folgt dem System; die Auswahl ist unten rechts.
- **Fehlerbericht kopieren** legt Version, System und Fehler in die Zwischenablage, ohne Dateinamen und Ordner. Gesendet wird nichts.

## Datenschutz

Ton verlässt den Computer nicht, auch nicht bei Sprache zu Text und Stimme und Musik trennen: Nur deren Modelle
werden nach Rückfrage einmal von huggingface.co und github.com geladen. Einmal pro Start fragt die App GitHub nach
einer neuen Version. Das lässt sich abschalten, und nichts wird von selbst installiert.

## Lizenz

Copyright © 2026 JustSomeInu. Freie Software unter der [GNU General Public License](LICENSE), Version 3 oder neuer,
ohne jede Gewährleistung. Hinweise für Entwickler und zu enthaltenen Teilen anderer stehen in der [englischen Fassung](README.md).
