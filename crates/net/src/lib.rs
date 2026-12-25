//! Encrypted, mutually authenticated connections between paired devices.
pub mod client;
pub mod discovery;
pub mod frame;
pub mod links;
pub mod pairing;
pub mod probe;
pub mod tls;
pub mod tunnel;

/// An encrypted connection, whichever side started it.
pub type Stream = tokio_rustls::TlsStream<tokio::net::TcpStream>;
