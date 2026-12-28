//! Encrypted, mutually authenticated connections between paired devices.
pub mod client;
pub mod discovery;
pub mod frame;
pub mod links;
pub mod nearby;
pub mod packed;
pub mod pairing;
pub mod pipe;
pub mod probe;
pub mod sign;
pub mod tls;

/// An encrypted connection, whichever side started it.
pub type Stream = tokio_rustls::TlsStream<tokio::net::TcpStream>;
