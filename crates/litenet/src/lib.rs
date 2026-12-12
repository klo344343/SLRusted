//! Reimplementation of the Northwood fork of LiteNetLib (protocol id 13), the UDP transport
//! under SCP:SL's Mirror networking.
//!
//! [`Host`] is a sans-IO state machine (`receive` datagrams, `update` timers, `poll_transmit`
//! and `poll_event`); [`UdpHost`] drives it over a real socket.

mod channel;
pub mod data;
pub mod host;
pub mod packet;
pub mod udp;

pub use data::{DataReader, DataWriter, Malformed};
pub use host::{Config, ConnectionState, DisconnectReason, Event, Host, Limits, PeerId, SendError};
pub use packet::DeliveryMethod;
pub use udp::{DatagramIo, ReceivePollStats, UdpHost};
