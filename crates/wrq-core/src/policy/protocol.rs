//! The protocol version carried by every runner and exec request.
//! A format change requires matching versions; there is no previous-version decoder.

/// The protocol version this build speaks. Version 6 uses explicit time formats.
pub const PROTOCOL_VERSION: u32 = 6;

/// Maximum seconds the coordinator defers a pool intake reply.
pub const INTAKE_REPLY_SECS: u64 = 600;

/// Whether this build can read `peer` without a compatibility decoder.
pub const fn accepts(peer: u32) -> bool {
    accepts_from(PROTOCOL_VERSION, peer)
}

/// Whether two builds speak the same nonzero wire version.
pub const fn accepts_from(current: u32, peer: u32) -> bool {
    current != 0 && peer == current
}
