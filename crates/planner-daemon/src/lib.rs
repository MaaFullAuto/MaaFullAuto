//! Authenticated Windows control plane. Client connections never own operation lifetime.
pub mod account;
pub mod account_view;
pub mod activity_state;
pub mod actor;
pub mod arkgacha;
pub mod auth_helper;
mod boss_key;
pub mod client;
pub mod config_view;
mod daemon_log;
pub mod daily;
mod integrations;
pub mod ledger;
#[cfg(windows)]
pub mod local_rpc;
pub mod logging;
pub mod maintenance;
pub mod production;
pub mod protocol;
pub mod retention;
pub mod runtime;
pub mod security;
pub mod service;
pub mod skland_checkin;
pub mod transport;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
#[derive(Debug, Clone)]
pub struct Options {
    pub config: PathBuf,
    pub state_dir: PathBuf,
    pub web_port: Option<u16>,
    pub web_address: Option<std::net::SocketAddrV4>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Endpoint {
    pub version: u32,
    pub address: std::net::SocketAddrV4,
    pub token: String,
    pub pid: u32,
    pub started_at: String,
    pub generation: String,
}
impl Endpoint {
    pub fn validate(&self) -> Result<()> {
        if self.version != 1
            || *self.address.ip() != std::net::Ipv4Addr::LOCALHOST
            || self.address.port() == 0
            || self.pid == 0
            || self.token.len() != 64
            || !self.token.bytes().all(|b| b.is_ascii_hexdigit())
            || self.generation.len() != 64
            || !self.generation.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err("invalid local control endpoint".into());
        }
        Ok(())
    }
}
pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
pub fn random_id() -> String {
    use rand::RngCore;
    let mut bytes = [0; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    hex::encode(bytes)
}
