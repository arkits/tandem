//! Tandem core: a KDE Connect (protocol v8) implementation.

pub mod contacts;
mod core;
pub mod db;
pub mod desktop;
pub mod fakephone;
pub mod identity;
pub mod model;
pub mod packet;
pub mod sms;
pub mod spam;
pub mod store;
pub mod tls;

pub use crate::core::{Config, Core, PacketHook};
pub use desktop::{Desktop, NoDesktop};
pub use model::*;
pub use packet::Packet;
