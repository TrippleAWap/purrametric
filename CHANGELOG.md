# Changelog

## Unreleased

**App audio**
- Microphones have **App audio** now, below the soundboard. **Add app** picks a program that is
  open, such as Spotify or a game, and everybody who hears you hears it too, as with OBS. Each app
  has a volume of its own.
- Every window of the app is heard, and the programs it starts. Apps that start later are found
  within two seconds.

**Soundboard**
- Each sound has a **Speed**, from half to twice as fast, in its editor. Faster also sounds higher.

**Settings**
- **Rack** in the settings hides the parts you don't use, such as the pitch or the soundboard. A
  hidden part is off too, until you show it again.

## 0.4.0

**Soundboard**
- Microphones have a **Soundboard** now, below the plugins. Add sound files, or drop them
  there, and press one to play it to everybody who hears you. Pressing it again stops it.
- It plays MP3, WAV, OGG, Opus and FLAC, and what Windows can decode, such as M4A, WMA and the sound
  of MP4 videos.
- **Hear sounds** also plays them on your speakers or headphones.
- Each sound can have **keys** of its own: any keys held together, as many as you like. They also
  work while you're in a game, which still gets the keys. **Stop all** can have keys too.
- A new sound opens in an editor: drag the handles on its waveform to choose the part that plays,
  and **Listen** to it first. Right-click a sound later to change its volume, or to open the editor
  again.
- While it is on, the microphone's sound comes about 10 ms later, unless you use plugins, which do
  the same.

## 0.3.0

**Pitch**
- **Pitch** is new, between noise suppression and the equalizer. It makes a voice up to an octave
  higher or lower without changing its speed, and delays the sound by about 20 ms while it is on.
- Presets and exported files keep the pitch too.

**After an update**
- Windows may go on with the old version's part of Purrametric, which ignores your changes. The app
  now tells you when that happens, and **Fix it** restarts Windows' sound so you don't have to
  restart your PC.

**Know first**
- You may see that message right after this update. **Fix it** needs your permission and stops all
  sound for a few seconds. Other apps may have to start their sound again.

## 0.2.1

- The minimize and maximize buttons work every time, and so does dragging the window by its top. They
  often didn't react while a level meter was moving.

## 0.2.0

**Noise suppression**
- There are two kinds now, next to its name. **Clear** is new and is what you get unless you choose
  otherwise: it cuts less off your voice and removes more noise.
- **Light** is the one from before. It needs less of the processor and delays the sound by about
  20 ms instead of 60 ms.

**Presets**
- **Export** saves your equalizer as a file, for friends who use Purrametric, or for Equalizer APO
  and other equalizers that read its files.
- **Import** says which files it can read, and also reads the ones Purrametric exports.
- An imported preset no longer replaces one of yours that has the same name.

**Microphones**
- **Hear yourself** is always there, also without a virtual microphone and while the microphone is
  switched off in Purrametric.

**Know first**
- Windows may go on with the old noise suppression after the update. Restart your PC to be sure you
  have the new one.
- If you hear crackling with Clear on a slow PC, choose Light.

## 0.1.0

The first release: noise suppression, an equalizer and VST plugins for any microphone, speaker or
headphones, for everything on your PC at once.

**What it does**
- **Noise suppression** comes first, so the equalizer and the plugins don't make the noise louder.
  Choose how strong it is.
- The **equalizer** has a curve you drag with the mouse, and a view with sliders. It shows the sound
  before and after while you change it.
- **VST3 and VST2 plugins** run in a program of their own. A plugin that crashes doesn't take your
  sound or Purrametric with it.
- **Presets** are built in, and you can save your own. Files from Equalizer APO, Peace, AutoEq and
  REW can be imported.
- A click on the icon next to the clock opens a small window with your devices and presets.

**Microphones**
- Other programs get the processed sound from your normal microphone. You don't have to choose
  another one in them.
- If you want a separate **virtual microphone**, Purrametric plays into a virtual cable such as the
  free VB-CABLE, which you install yourself.

**Installing and updating**
- There is an installer for normal PCs (x64) and one for PCs with an Arm processor. Both need
  Windows 10 version 2004 or newer.
- Purrametric looks for a newer version twice a day and shows an **Update** button with what changed.
  Nothing is installed until you press it, and you can turn the check off in the settings.
- Uninstalling puts your devices back as they were, and asks whether to keep your presets.
- **Equalizer APO** steps aside on the devices you turn on, so the sound isn't changed twice, and
  comes back when you remove them.

**Know first**
- The installer isn't signed yet, so Windows warns about it. Smart App Control, which some
  Windows 11 PCs have on, blocks it.
- Most plugins are made for x64 and don't load on PCs with an Arm processor.
- Plugins and the virtual microphone need Purrametric running. The equalizer and the noise
  suppression work without it.
- It is new and has been tried on few PCs. If a device doesn't work, please open an issue.
