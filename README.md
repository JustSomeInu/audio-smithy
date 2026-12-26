# Audio Smithy

**Cut, clean up and convert audio.** For macOS, Windows and Linux, in English and German.

English · [Deutsch](README.de.md)

![Audio Smithy](assets/screenshot.webp)

## What it does

- **Simple:** open or drop a file, select a part, cut it, export. Also trims silent ends, reduces
  background noise, brings the loudness to a target, and splits a recording at markers.
- **Advanced:** several tracks with clips to move, split and fade, a mixer, effects and a mixdown. The
  tracks can be shown as waveforms or as spectrograms.
- **Convert a folder:** many files at once, with a loudness target if wanted (also under "⋯").
- **Record:** press Record (or `R`), then Stop. The recording opens as the current file, or as a new clip
  in Advanced, where the microphone and its level can be chosen. It is written to disk as it runs.
- **Crash recovery:** unsaved work is offered again after a crash.

It opens WAV, MP3, FLAC, M4A, OGG, Opus, AIFF and many other formats, and the sound of videos.
Audio files can also be opened with the app from the file manager. It writes WAV, FLAC, MP3, M4A (AAC) and Opus,
with title and artist if wanted.

Press `?` in the app for the keyboard shortcuts.

## Download

Take the file for your system from the [latest release](https://github.com/JustSomeInu/audio-smithy/releases/latest). Everything the app needs is included.

| System | File |
| --- | --- |
| macOS (Apple chip) | `Audio-Smithy_<version>_aarch64.dmg` |
| Windows (64-bit) | `Audio-Smithy_<version>_x64-setup.exe` |
| Linux (64-bit) | `Audio-Smithy_<version>_amd64.AppImage` |

[Smithy Hub](https://github.com/JustSomeInu/smithy-hub/releases/latest) installs and updates all Smithy apps in one place.

To check a download, put `SHA256SUMS.txt` from the same page next to it and run
`sha256sum -c --ignore-missing SHA256SUMS.txt` (macOS: `shasum -a 256 -c --ignore-missing SHA256SUMS.txt`).
On Windows, compare the result of `Get-FileHash <file>` in PowerShell with the list.

### First start

The apps are not signed with a paid certificate, so macOS and Windows warn once.

- **macOS:** open the app and close the warning. Then go to **System Settings → Privacy & Security**,
  scroll down to the note about Audio Smithy and choose **Open Anyway**.
- **Windows:** when SmartScreen appears, choose **More info**, then **Run anyway**.
- **Linux:** make the `.AppImage` executable (file properties, or `chmod +x`) and start it.

### Updating

Install the new version over the old one: run the new `-setup.exe`, replace the app in
Applications, or swap the `.AppImage`. Settings are kept.

## How to use it

1. Drop an audio file or a video on the window, or press **Record**.
2. Drag over the waveform to select a part. Cut it out, or keep only that part.
3. Choose a format at the top right and press the export button next to it.

`Space` plays and pauses, and undo brings back any edit. **Advanced** adds several tracks, a mixer and
effects.

## Settings explained

**Simple** edits one file. **Advanced** has several tracks, effects and a mixer.

### Export format

| Format | When to choose it |
| --- | --- |
| WAV | Exact and large, for further editing. |
| FLAC | Exact too, but smaller. |
| MP3 | Plays everywhere. |
| M4A (AAC) | Sounds better than MP3 at the same size and plays on most devices. |
| Opus | The best sound for its size. Some older devices do not play it. |

Simple uses good quality for each. In Advanced and for folders it can be chosen: more bits or kbps mean better
sound and larger files. **Title & artist**, next to the format, are written into the file.

### Reduce Noise

| Setting | What it means |
| --- | --- |
| Noise sample | A stretch with only noise, from which the app learns what to remove. It finds the **quietest part** itself, or takes your selection. |
| Reduce by | How much quieter the noise gets. 18 dB at first; too much makes voices sound hollow. |
| Original, Cleaned, Removed | Listen before applying. If you hear the voice in **Removed**, reduce less. |

### Normalize Loudness

| Setting | What it means |
| --- | --- |
| Target | How loud the result is: **Podcast** (-16 LUFS), **Streaming** (-14), **Broadcast** (-23) or your own value. Closer to zero is louder. |
| Peak ceiling | The loudest moment allowed. -1 dBTP at first, which avoids distortion. |

### Markers & Split Export

Markers divide a recording into sections, each saved as its own file. **Find silent gaps** sets them for you:
**Quieter than** is what counts as silence (-50 dB at first), **for at least** how long it has to last (1 second).

### Convert a folder

| Setting | What it means |
| --- | --- |
| Convert, Save to | The folder with your files, and the one for the results. |
| Include subfolders | Also takes the folders inside. |
| Format, Quality, Sample rate | How results are saved. **As source** keeps the sample rate. |
| Loudness | Makes all files equally loud, or leaves them **Unchanged**. |
| Artist | Written into every file. Empty keeps what is there. |

### Speech to Text

**Language** is recognised automatically or chosen. **Accuracy** (Advanced) picks the speech model: **Good, fastest**
(190 MB), **Better, slow** (540 MB) or **Best, slow** (570 MB).

### Advanced: tracks

| Setting | What it means |
| --- | --- |
| Mute, Solo | Silences a track, or plays only that one. |
| Gain, Pan | How loud a track is, and whether it is more to the left or the right. |
| Spectrogram | Shows which frequencies sound when, which helps to find hum or clicks. |

### Advanced: effects

They apply to the selection, or to the active track.

| Effect | What it does |
| --- | --- |
| Normalize / Amplify | Raises the loudest moment to a set level, or makes everything louder or quieter by a fixed amount. |
| Compressor | Evens out loud and quiet. Above the **threshold** the sound is turned down, more so with a higher **ratio**. **Attack** and **release** are how fast that starts and ends, **make-up gain** raises the whole again. |
| Graphic / Parametric EQ | Raises or lowers bass, mids and treble. **High-pass** removes rumble, **low-pass** removes hiss. |
| Noise Reduction | A quick denoiser without a sample. More **strength** removes more, but can sound watery. |
| Change Speed / Pitch | Changes both together, only the tempo, or only the pitch. |
| Reverse | Plays it backwards. |
| Generate Silence, Silence Selection | Inserts a pause, or mutes the selection. |

**Export Mix** joins all audible tracks, for the whole project or the selection.

### Under "⋯"

| Setting | What it means |
| --- | --- |
| Crash Recovery | Keeps a copy of unsaved work, up to 8 GB, and offers it after a crash. On at first. It is deleted when the app closes normally. |
| Tell me about new versions | Asks GitHub once per start. On at first. |
| When finished (Advanced) | After converting a folder or exporting a mix: play a sound, open the folder, or put the computer to sleep. All off at first. |

## Privacy

Audio never leaves the computer, also with Speech to Text and Separate Voice and Music: only their models are downloaded once from huggingface.co and github.com, after asking. Once per start the app asks GitHub whether there is a newer version. This can be turned off, and nothing is installed by itself.

## Good to know

### Speech to Text

In the effects menu (the wave), for the whole file or the selected part. The language is recognised or
chosen, German and English in Simple, about 100 in Advanced, where larger and slower speech models can be
chosen too. The text can be corrected, copied and saved as text or as subtitles with times. The smallest model
is 190 MB and is shared with the other Smithy apps that make captions. Needs a processor with AVX2 (most from 2013 on).

### Separate Voice and Music

In the effects menu too. Simple saves the voice and the music as two files in the chosen format, Advanced adds
them as two tracks. Together they are the original again. It is meant for songs and speech with music under
it; other sounds end up in either part, and some of one part always remains in the other. The model is 35 MB.
On older computers it is slow.

### Language and errors

The language (English or German) follows the system. The choice is at the bottom right.

If something goes wrong, **Copy error report** puts a short text on the clipboard: version, system and
error, without file names or folders. Nothing is sent anywhere.

## For developers

Built with Rust, [Tauri v2](https://v2.tauri.app) and plain JavaScript.

```bash
scripts/fetch_ffmpeg.sh        # ffmpeg and ffprobe -> src-tauri/binaries/
cd src-tauri && cargo tauri dev
cargo test
```

This also needs CMake, a C++ compiler and libclang (for whisper.cpp).

### Releases

Set the version in `src-tauri/tauri.conf.json` and `src-tauri/Cargo.toml`, commit, and push the tag `v<version>`.
`.github/workflows/build-releases.yml` stops if the two do not match. It builds the three files into a draft,
adds `SHA256SUMS.txt` and publishes the release once every build has succeeded. Started by hand,
the workflow only builds and tests; it keeps nothing.

## License

Copyright © 2026 JustSomeInu. Free software under the [GNU General Public License](LICENSE), version 3 or
later. It comes without any warranty.

## Third-party parts

The downloads include GPL-licensed builds of [ffmpeg](https://ffmpeg.org/legal.html).
Speech to Text uses [whisper.cpp](https://github.com/ggml-org/whisper.cpp) and the Whisper models by OpenAI (both MIT).
Separate Voice and Music uses [Spleeter](https://github.com/deezer/spleeter) by Deezer (MIT) in the form made by
[sherpa-onnx](https://github.com/k2-fsa/sherpa-onnx) (Apache 2.0), run by [RTen](https://github.com/robertknight/rten) (MIT or Apache 2.0).
