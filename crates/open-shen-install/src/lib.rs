//! Install logic shared by the Open Shen installer and YS Compass.

pub mod astrolabe;
pub mod config;
pub mod detect;
mod error;
pub mod gm;
pub mod keys;
pub mod locations;
pub mod net;
pub mod paths;
pub mod server_config;
pub mod state;

pub use error::Error;
