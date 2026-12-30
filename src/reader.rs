//! Reads the region once per interval.

use std::collections::BTreeMap;
use std::io;
use std::sync::Arc;
use std::time::Duration;

use crate::api::Source;

pub struct Config {
    /// `None`: `DMXP_REGION`, or DMXP's default.
    pub region: Option<String>,
    pub interval: Duration,
    pub allow_changes: bool,
    pub allow_contents: bool,
    pub names: BTreeMap<u32, String>,
}

/// Start reading in the background. Fails only if the configuration is unusable; a region that
/// doesn't exist yet is waited for.
pub fn start(_config: Config) -> io::Result<Arc<dyn Source>> {
    todo!()
}
