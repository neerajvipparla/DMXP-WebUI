//! The web server.

use std::io;
use std::net::SocketAddr;
use std::sync::Arc;

use crate::api::Source;

pub struct Server;

impl Server {
    /// Port 0 picks a free port.
    pub fn bind(_address: SocketAddr, _source: Arc<dyn Source>) -> io::Result<Self> {
        todo!()
    }

    pub fn address(&self) -> SocketAddr {
        todo!()
    }

    /// Serves until the process ends.
    pub fn run(self) -> io::Result<()> {
        todo!()
    }
}
