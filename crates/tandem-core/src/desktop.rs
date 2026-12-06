//! Services of the computer Tandem runs on, provided by the app.
//!
//! The engine calls these when a phone asks the computer to do something
//! (set the clipboard, change the volume, move the pointer, pause music).
//! Every method has a do-nothing default, so a host only implements what its
//! platform supports, and turning a feature off is a matter of returning
//! `None` or ignoring the call.
//!
//! Methods are called from the engine's runtime threads. Slow ones (anything
//! that spawns a process) run on the blocking pool; `input` is called inline
//! so pointer events keep their order, and must be fast.

use crate::model::{Battery, InputEvent, MediaAction, MediaPlayer, Volume};

pub trait Desktop: Send + Sync + 'static {
    /// Current clipboard text, or `None` if clipboard sync is off.
    fn clipboard(&self) -> Option<String> {
        None
    }
    fn set_clipboard(&self, _text: &str) {}

    /// Output volume, or `None` if the phone may not control it.
    fn volume(&self) -> Option<Volume> {
        None
    }
    fn set_volume(&self, _level: i64) {}
    fn set_muted(&self, _muted: bool) {}

    /// Remote input from the phone. Ignore it when remote input is off.
    fn input(&self, _event: &InputEvent) {}

    /// Media players on this computer the phone may control.
    fn media_players(&self) -> Vec<MediaPlayer> {
        Vec::new()
    }
    fn media_control(&self, _player: &str, _action: MediaAction) {}

    /// This computer's battery, if it has one.
    fn battery(&self) -> Option<Battery> {
        None
    }
}

/// A host with no desktop integration (tests, the CLI).
pub struct NoDesktop;
impl Desktop for NoDesktop {}
