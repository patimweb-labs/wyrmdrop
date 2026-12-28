//! What is said. The outer messages are for the server, the inner ones only
//! exist inside the encrypted channel.
use crate::files::Manifest;
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use std::time::Duration;

pub const ALIVE: Duration = Duration::from_secs(10);
/// How long a transfer survives without one of the devices.
pub const LEASE: Duration = Duration::from_secs(600);
/// Longest text to or from the server.
pub const TEXT: usize = 4096;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ToServer {
    /// Whoever sends uses the traffic of the server and needs its word.
    Open {
        access: String,
    },
    Claim {
        place: u16,
    },
    /// Comes back to a transfer.
    Resume {
        pass: String,
    },
    /// The present connection is of no use. Both start a new one.
    Again {
        round: u8,
    },
    Alive {},
    Leave {},
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ToDevice {
    Opened {
        place: u16,
        seconds: u64,
        pass: String,
    },
    Claimed {
        pass: String,
    },
    /// Both are there. From here on frames carry this number in front.
    Paired {
        round: u8,
        port: u16,
    },
    /// The other one is away for the moment.
    Alone {},
    Alive {},
    Closed {
        reason: String,
    },
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Inner {
    /// Where this device can be reached directly. Empty: only over the server.
    Paths {
        addresses: Vec<SocketAddr>,
    },
    /// The sender has decided.
    Way {
        direct: bool,
    },
    Hello {
        name: String,
    },
    Offer {
        manifest: Manifest,
    },
    /// The files that are wanted, with the blocks that are already there.
    Accept {
        wanted: Vec<Wanted>,
    },
    /// All of the file was sent.
    End {
        file: u32,
        sha256: String,
    },
    /// The source is not what was offered any more.
    Changed {
        file: u32,
    },
    Saved {
        file: u32,
        fine: bool,
    },
    /// So many bytes of data were written since the start of this connection.
    Written {
        bytes: u64,
    },
    Pause {
        on: bool,
    },
    Finished {},
    Cancel {},
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Wanted {
    pub file: u32,
    /// Blocks from a to before b are intact.
    pub have: Vec<(u32, u32)>,
}
/// First byte of a frame inside the channel.
pub const PART: u8 = 0;
pub const LAST: u8 = 1;
pub const DATA: u8 = 2;
/// A list of very many files is long, but not endless.
pub const LARGEST: usize = 48 << 20;
