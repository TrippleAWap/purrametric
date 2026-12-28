//! Tells Windows about the audio part as a whole.

use std::path::{Path, PathBuf};

use link::APO_CLASS;
use windows::Win32::Media::Audio::Apo::{
    APO_FLAG_DEFAULT, APO_FLAG_INPLACE, IAudioProcessingObject,
};
use windows::core::{Interface, Result};

use crate::registry::{self, Key, Value, Values};
use crate::slots::braced;

const EFFECTS: &str = r"SOFTWARE\Classes\AudioEngine\AudioProcessingObjects";

fn class_key() -> String {
    format!(r"SOFTWARE\Classes\CLSID\{}", braced(&APO_CLASS))
}

fn effect_key(class: &str) -> String {
    format!(r"{EFFECTS}\{class}")
}

pub fn register(dll: &Path) -> Result<()> {
    let class = Key::create(&class_key())?;
    class.set("", &Value::text("Purrametric audio effects"))?;
    let server = Key::create(&(class_key() + r"\InprocServer32"))?;
    server.set("", &Value::text(&dll.to_string_lossy()))?;
    server.set("ThreadingModel", &Value::text("Both"))?;

    // The same as Microsoft's RegisterAPO writes. The audio engine goes by these alone.
    let effect = Key::create(&effect_key(&braced(&APO_CLASS)))?;
    effect.set("FriendlyName", &Value::text("Purrametric"))?;
    effect.set("Copyright", &Value::text("The Purrametric contributors"))?;
    let numbers = [
        ("MajorVersion", 1),
        ("MinorVersion", 0),
        ("Flags", (APO_FLAG_INPLACE.0 | APO_FLAG_DEFAULT.0) as u32),
        ("MinInputConnections", 1),
        ("MaxInputConnections", 1),
        ("MinOutputConnections", 1),
        ("MaxOutputConnections", 1),
        ("MaxInstances", u32::MAX),
        ("NumAPOInterfaces", 1),
    ];
    for (name, number) in numbers {
        effect.set(name, &Value::number(number))?;
    }
    let interface = braced(&IAudioProcessingObject::IID);
    effect.set("APOInterface0", &Value::text(&interface))
}

pub fn unregister() -> Result<()> {
    registry::delete_tree(&effect_key(&braced(&APO_CLASS)))?;
    registry::delete_tree(&class_key())
}

/// Whether the audio part is there and Windows knows it.
pub fn is_complete() -> bool {
    let is_effect = matches!(Key::open(&effect_key(&braced(&APO_CLASS))), Ok(Some(_)));
    is_effect && installed_dll().is_some_and(|dll| dll.is_file())
}

pub fn installed_dll() -> Option<PathBuf> {
    let server = Key::open(&(class_key() + r"\InprocServer32")).ok()??;
    let path = server.values().ok()?.get("")?.as_text()?;
    Some(PathBuf::from(path))
}

/// Drivers can also register an effect for one device alone, with a value among its effects.
pub fn is_effect_registered(class: &str, effects: &Values) -> bool {
    effects.get(&format!("{class},100")).is_some()
        || matches!(Key::open(&effect_key(class)), Ok(Some(_)))
}
