//! Oxplow's own model access: providers configured once (keys in the OS
//! encrypted secrets), used everywhere through roles. See `.context/ai-providers.md`.

pub mod capabilities;
pub mod client;
pub mod config;
pub mod fixture;
pub mod parts;
pub mod secrets;
