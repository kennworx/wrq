//! The protocol version every `wrq vm` verb carries.
//!
//! Decided in the state ticket (`DESIGN.md`, section 1): the version is bumped only when the wire
//! format breaks, a mismatch is refused with an explicit line saying which side to update, and a
//! newer build keeps accepting the previous version for one release.

/// The protocol version this build speaks.
pub const PROTOCOL_VERSION: u32 = 5;

/// Maximum seconds the coordinator defers a pool intake reply.
pub const INTAKE_REPLY_SECS: u64 = 600;

/// The oldest version this build serves. Protocol 5 carries a paused outcome as
/// `{"kind", "text"}` where 3 and 4 carry the text, so an older peer would fail to parse any
/// list that holds a paused job: it is refused with an update message instead.
pub const OLDEST_SERVED: u32 = 5;

/// Whether a peer that speaks `peer` can be served by this build: the same version, or the one
/// before it, and never one older than [`OLDEST_SERVED`].
pub fn accepts(peer: u32) -> bool {
    peer >= OLDEST_SERVED && accepts_from(PROTOCOL_VERSION, peer)
}

/// [`accepts`] for a build that speaks `current`, so the previous-version rule can be tested
/// before there is a second version.
pub fn accepts_from(current: u32, peer: u32) -> bool {
    peer == current || (current > 1 && peer == current - 1)
}
