use std::borrow::Cow;

use anyhow::Result;
use gpui::{AssetSource, SharedString};

macro_rules! embedded {
    ($($path:literal),* $(,)?) => {
        &[$(($path, include_bytes!(concat!("../assets/", $path)))),*]
    };
}

const FILES: &[(&str, &[u8])] = embedded!(
    "icons/band-pass.svg",
    "icons/bell.svg",
    "icons/check.svg",
    "icons/close.svg",
    "icons/curve.svg",
    "icons/down.svg",
    "icons/download.svg",
    "icons/folder.svg",
    "icons/gear.svg",
    "icons/grip.svg",
    "icons/headphones.svg",
    "icons/high-cut.svg",
    "icons/high-shelf.svg",
    "icons/left.svg",
    "icons/line.svg",
    "icons/logo.svg",
    "icons/low-cut.svg",
    "icons/low-shelf.svg",
    "icons/maximize.svg",
    "icons/microphone.svg",
    "icons/minimize.svg",
    "icons/notch.svg",
    "icons/play.svg",
    "icons/plus.svg",
    "icons/redo.svg",
    "icons/restore.svg",
    "icons/right.svg",
    "icons/screen.svg",
    "icons/search.svg",
    "icons/sliders.svg",
    "icons/speakers.svg",
    "icons/stop.svg",
    "icons/trash.svg",
    "icons/undo.svg",
    "icons/warning.svg",
    "icons/window.svg",
);

pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        let file = FILES.iter().find(|(name, _)| *name == path);
        Ok(file.map(|(_, bytes)| Cow::Borrowed(*bytes)))
    }

    fn list(&self, folder: &str) -> Result<Vec<SharedString>> {
        let names = FILES.iter().map(|(name, _)| *name);
        Ok((names.filter(|name| name.starts_with(folder)))
            .map(SharedString::from)
            .collect())
    }
}
