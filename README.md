# Purrametric

Noise suppression, an equalizer and VST plugins for any microphone, speaker or headphones on
Windows, for all your programs at once. Free and open source, written in Rust.

**[Download the newest release](https://github.com/TrippleAWap/purrametric/releases/latest)**

![The main window: noise suppression, equalizer, plugins and output, one below the other](docs/pictures/window.png)

## What it does

- **Removes noise first**, then runs the equalizer and your plugins, so neither of them makes the
  noise louder. *Clear* keeps voices whole, *Light* needs less of the processor and adds less delay.
- **Works everywhere.** Your programs keep using the same microphone and speakers. There is nothing
  to choose in Discord, games or your browser.
- **Pitch** makes a voice up to an octave higher or lower without changing its speed.
- **Equalizer** with a curve you drag, or plain sliders if you prefer those. Up to 64 bands, and you
  see the sound before and after while you change it.
- **VST3 and VST2 plugins** run in a program of their own. If one crashes, your sound goes on without
  it, and Windows' audio isn't affected.
- **Soundboard** for microphones: add MP3, M4A, WAV, OGG, FLAC and other files, or videos, and play
  their sound to everybody who hears you, with buttons or with keys that also work while you're in a
  game.
- **App audio** for microphones: add a program, such as Spotify or a game, and everybody who hears
  you hears it too, as with OBS. Each has a volume of its own.
- **Hide what you don't use.** The settings hide any part of the rack, and a hidden part is off.
- **Shares presets.** Save your equalizer and pitch as a file for friends or for Equalizer APO, and
  import files from Purrametric, Equalizer APO, Peace, AutoEq and REW.
- **Virtual microphone**, if you want one: the finished sound can go into a virtual cable such as
  [VB-CABLE](https://vb-audio.com/Cable/) instead.
- **Stays out of the way.** In the tray it used about 14 MB of memory and no measurable processor
  time on the PC it was written on.
- **Updates when you say so.** It asks GitHub for a newer version twice a day (you can turn that off)
  and shows what changed before it installs anything.

A click on the icon next to the clock opens a small window with your devices and presets:

![The small window next to the clock](docs/pictures/popup.png)

## What to know first

- **It is new.** It has been tried on few PCs so far. If a device doesn't work, please
  [open an issue](https://github.com/TrippleAWap/purrametric/issues).
- **Windows warns about the installer**, because it isn't signed yet. See
  [below](#if-windows-blocks-it).
- **Some sound can't be changed.** Programs that talk to the device directly (ASIO, or WASAPI in
  exclusive mode) go past every equalizer of this kind.
- **Plugins, the soundboard, app audio and the virtual microphone need Purrametric running.** Noise suppression, pitch and the
  equalizer work without it.
- **Noise suppression delays the sound**, by about 60 ms with *Clear* and 20 ms with *Light*. If
  you hear crackling on a slow PC, choose *Light*.
- **Pitch delays the sound** by about 35 ms while it is on.
- **Plugins add a small delay**, about one block of sound (usually 10 ms) plus their own. Some
  virtual devices need a block or two more. So do the soundboard and app audio while they are on.
- **App audio comes about 30 ms late**, and you hear the app yourself as usual.
- **Some programs filter out the soundboard**, because it isn't a voice. If your friends hear it badly
  in Discord, turn off its noise suppression.
- **Coming from Equalizer APO?** Purrametric takes its place on the devices you turn on, so the sound
  isn't changed twice, and puts it back when you remove a device in the settings.
- Windows 10 version 2004 or newer, on x64 or Arm. Most plugins only exist for x64.

## Install it

Get the installer from the [releases page](https://github.com/TrippleAWap/purrametric/releases/latest):
`x64` for almost every PC, `arm64` for those with an Arm processor. Then open Purrametric, choose a
device and turn it on. Windows asks for permission the first time, and the device's sound stops for a
moment.

To remove it, use Windows' settings under Apps. Your devices are put back as they were.

### If Windows blocks it

A certificate costs money, so Windows doesn't know who made this.

**"Windows protected your PC"** is SmartScreen. Press **More info**, then **Run anyway**.

**"Smart App Control blocked an app that may be unsafe"** has no such button, and Windows can't make
an exception for one app. It would also block the part that works inside Windows' audio. You can turn
Smart App Control off in **Windows Security** under **App & browser control**, but then it is off for
every program. If you'd rather keep it on, don't use Purrametric for now.

## How it works

Windows lets each audio device have effects, which its audio engine runs itself. Purrametric adds one
(an *audio processing object*), and it contains the noise suppression, the pitch and the equalizer.
Plugins never run in there: a bug in one could silence the whole PC. The effect hands blocks of
sound to a separate program through shared memory instead, and goes on without it when an answer
comes late. That program also adds the soundboard's sounds, and what other apps play, which Windows
hands over app by app.

The noise suppression is [DPDFNet](https://github.com/ceva-ip/DPDFNet) by Ceva, run by an engine
of our own, or [RNNoise](https://jmvalin.ca/demo/rnnoise/).

## Privacy

Sound never leaves your PC. The only thing Purrametric connects to is GitHub, to look for updates.

## Build it

```powershell
cargo run -p purrametric --features demo   # the window alone, with made-up devices
cargo build --release
```

[CONTRIBUTING.md](CONTRIBUTING.md) has the rest.

## License

MIT or Apache 2.0, whichever you prefer. VST is a trademark of Steinberg Media Technologies GmbH.
Equalizer APO, Peace and VB-CABLE belong to their makers, who have nothing to do with this project.
