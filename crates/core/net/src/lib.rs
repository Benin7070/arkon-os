//! Zero-allocation network stack (`Ethernet II`, `ARP`, `IPv4`, `ICMP`, `UDP`, `DNS`) bounded to `hal`.

#![no_std]

pub mod rx;
pub mod stack;
pub mod tx;
pub mod udp_dns;
pub mod wire;

pub use stack::{NetConfig, NetStack};
pub use wire::ETHERTYPE_ARP;
pub use wire::ETHERTYPE_IPV4;
