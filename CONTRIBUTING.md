# Contributing

Bug reports help most when they say which device it is, and what Windows shows for it under
**Settings > System > Sound > (the device) > Audio enhancements**.

## Where things are

| Folder | What it is |
|---|---|
| `apps/purrametric` | the window and the icon next to the clock, made with GPUI |
| `apps/host` | a second program for plugins, the soundboard, the virtual microphone and changes that need an administrator |
| `crates/apo` | the DLL that Windows' audio engine loads |
| `crates/chain` | settings, presets, and the maths of filters |
| `crates/dsp`, `crates/dpdfnet`, `crates/rnnoise` | equalizer and noise suppression |
| `crates/link` | shared memory between the audio engine, the host and the window |
| `crates/setup` | adds the DLL to Windows and to devices, and removes it again |
| `crates/devices` | audio devices, recording and playing |
| `crates/plugins` | loads VST2 and VST3 |
| `crates/sounds` | plays sound files for the soundboard |
| `crates/import` | reads presets of other programs |
| `crates/update`, `installer`, `tools/release` | updates and releases |

## Building

You need Rust (the version in `rust-toolchain.toml` installs itself) and the C++ build tools with the
Windows SDK from Visual Studio.

```powershell
cargo run -p purrametric --features demo     # no audio, nothing is changed on the PC
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

`tools/remote.sh` lets a Linux machine do the compiling over SSH.

## Trying the audio part

Use a virtual cable, not the device you listen to. From a terminal with administrator rights:

```powershell
purrametric-host.exe admin install --apo "C:\Program Files\Purrametric\apo\<version>\purrametric_apo.dll"
purrametric-host.exe admin attach "{0.0.0.00000000}.{…}"
cargo run -p setup --example measure         # says how to list devices and measure a tone
purrametric-host.exe admin uninstall
```

The DLL has to be in a folder that only administrators can write to and that the audio engine can
read. What was done is in `setup.log` next to the program.

## Rules for `crates/apo`

It runs inside Windows' audio engine, together with the sound of every program.

- The audio thread never allocates, waits, locks or reads files. The tests check allocations.
- Nothing may panic out of the DLL.
- Everything in shared memory was written by a less trusted process. Read a value once and check it.

## Releasing

1. Change the version in `Cargo.toml`, run `cargo update --workspace`, and write its section in
   `CHANGELOG.md`. The app shows that text to everybody who updates.
2. Commit, then run `tools/release/check.sh` and the two commands it prints.

GitHub builds, tests, installs and removes it on a clean PC, signs the list of files, and publishes.
