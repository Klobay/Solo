# Solo

Callers hear you, and nothing else from your PC.

Solo is a free app for Windows and Linux. It cleans your microphone before
Discord, or any other call app, gets it.

- **Blocks desktop sound.** Games, music, videos and other callers that leak
  into your mic through the headset, the cable or the wrong input.
- **Removes noise.** Fans, keyboard and room echo.
- **Makes cheap mics sound good.** Three voices: Natural, Clear and Studio.
- **Finds the leak.** The leak check shows which app or device lets your
  desktop through, and how to fix it.

Everything runs on your PC. Solo sends no sound anywhere. It only asks GitHub
for a newer version, once a day, and you can turn that off.

## Install

Download Solo from the [latest release](../../releases/latest). It installs for
your account only, updates itself, and leaves through its own uninstaller.

### Windows 10 and 11

1. Run `Solo-…-setup.exe`. It is not signed, so Windows may warn you: choose
   *More info*, then *Run anyway*.
2. Solo opens and shows what is still missing. Choose *Get*: Solo downloads
   [VB-CABLE](https://vb-audio.com/Cable/) from its maker, checks the file and
   opens its installer. Click *Install Driver*, then restart if Solo says so.
3. In Discord, open *Voice & Video* and choose **CABLE Output** as input device.

Solo needs VB-CABLE to hand your clean voice to other apps. It is donationware
by VB-Audio (www.vb-cable.com), not part of Solo. If you like it, pay for it.

### Linux

Solo works with PipeWire (`pipewire-pulse`) and PulseAudio. If neither runs,
Solo offers to install PipeWire.

1. Run the installer:

   ```sh
   chmod +x Solo-*-linux-setup && ./Solo-*-linux-setup
   ```

   On Debian and Ubuntu you can use the `.deb` instead. Then updates come as a
   new `.deb`.
2. In your call app, choose **Solo Microphone**. It exists while Solo runs.

GNOME shows tray icons only with an extension. Without one, open Solo again to
bring its window back.

### Uninstall

Open Solo's settings and choose *Uninstall Solo*, or use your system's list of
apps. VB-CABLE stays, because other apps may use it. Its own installer removes it.

### In every call app

Turn off its own noise suppression, echo cancellation and automatic gain. Two
cleaners in a row make a voice sound thin.

## How it works

Solo listens to two things: your mic, and what your PC plays. An adaptive
filter learns how your desktop sound reaches your mic and subtracts it, so your
voice stays whole even while you talk over a game. [DeepFilterNet] then removes
the noise, and the voice styles even out tone and volume.

Windows: mic → Solo → VB-CABLE → Discord. Linux: mic → Solo → "Solo
Microphone" → Discord.

[DeepFilterNet]: https://github.com/Rikorose/DeepFilterNet

## Build

You need Rust 1.90 or newer. On Debian or Ubuntu:

```sh
sudo apt install libpulse-dev libfontconfig-dev libxkbcommon-dev
cargo run --release -p solo
```

`scripts/package.sh linux` and `scripts/package.sh windows` make the packages in
`dist/`. They need Python and `zstd`. Run the Windows one in Git Bash on
Windows, with Microsoft's C++ build tools.

Do not hand out a Windows build made on Linux. MinGW's linker damages it: it
runs in Wine and crashes on Windows.

| Folder | What is in it |
| --- | --- |
| `crates/solo-dsp` | Sound cleaning, without any system calls |
| `crates/solo` | Devices, window, tray, updates |
| `crates/solo-needs` | Checked downloads, and what Solo needs from others |
| `crates/solo-setup` | Installer, updater and uninstaller |
| `vendor/deep_filter` | The part of DeepFilterNet that Solo uses |

### Releases and updates

The app looks for updates in the GitHub releases of the repository it was built
from. Raise `version` in `Cargo.toml`, then push a tag with the same number:

```sh
git tag v0.2.0 && git push origin v0.2.0
```

The workflow builds the packages and publishes them. For a build by hand, set
`SOLO_REPO=owner/name`.

## Licence

MIT. `THIRD-PARTY.txt` in each package lists everything Solo is built on. The
interface is made with [Slint](https://slint.dev).
