//! Local URLs and sandbox port claims belong to the serve lease.
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Service {
    pub ports: Vec<u16>,
    pub forwards: Vec<ServiceForward>,
    pub started: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceForward {
    #[serde(default)]
    pub kind: ForwardKind,
    pub remote_port: u16,
    pub url: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForwardKind {
    #[default]
    Serve,
    Forward,
}
