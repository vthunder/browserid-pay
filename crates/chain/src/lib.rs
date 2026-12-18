//! What every browserid-pay service needs to act on the SBO database as its
//! own delegated identity: provisioning (one human approval at the broker),
//! device-model envelope assembly, reads and submits through an sbo-daemon
//! (which holds the repo's TurboDA credentials and refreshes issuer DNSSEC
//! evidence at write time), and the provider-listing convention.

pub mod agreement;
pub mod daemon;
pub mod identity;
pub mod listing;
pub mod note;
pub mod provision;
pub mod record;
pub mod ruling;
pub mod seal;
pub mod terms;

pub use daemon::{ChainReader, ChainWriter, DaemonReader, DaemonWriter, LogWriter, ObjectView};
pub use identity::{assemble_device_wire, Identity, ProvisionSpec, SetupState, StoredGrant, StoredIdentity, WriteSpec};
pub use listing::{ensure_listing, listing_path, LISTING_ID};
pub use provision::{Pending, Provisioned};
pub use record::{is_record, RecordReader, RecordWriter};

/// `+` in a query string decodes to a space; the repo selector carries one.
pub fn encode_repo(repo: &str) -> String {
    repo.replace('+', "%2B")
}

/// The SBO repo browserid-pay lives in. **App 506 — mingo's chain**, shared
/// since 2026-09-18 (`browserid-pay-4v59`); app 530 was browserid-pay's own and
/// is abandoned.
///
/// One definition so a repoint cannot be half-done. Every service still reads
/// its own env var first (`PAY_CHAIN_AUDIENCE`, `JUDGE_CHAIN_AUDIENCE`, `REPO`);
/// this is only the default.
///
/// Note this string is also the **warrant audience**, so changing it invalidates
/// consent granted against the old one — deliberate, and visible to the human on
/// the next consent card.
pub const DEFAULT_REPO: &str = "sbo+raw://avail:turing:506/";
