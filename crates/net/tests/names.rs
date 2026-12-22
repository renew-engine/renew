//! Every public module can be glob-imported alongside every other one:
//! no two modules export the same name, so nothing a caller writes is
//! ambiguous.

#![allow(
    unused_imports,
    reason = "the point is that these imports coexist; only some names are used"
)]

use renew_net::codec::*;
use renew_net::connection::*;
use renew_net::predict::*;
use renew_net::replicate::*;
use renew_net::rollback::*;
use renew_net::transport::*;
use renew_net::wire::*;
use renew_net::*;

#[test]
fn every_module_can_be_glob_imported_together() {
    let transport: Option<TransportConfigError> = None;
    let rollback: Option<RollbackConfigError> = None;
    let replicate: Option<ReplicateConfigError> = None;
    let send: Option<SendError> = None;
    let snapshot: Option<SnapshotSendError> = None;
    assert!(transport.is_none() && rollback.is_none() && replicate.is_none());
    assert!(send.is_none() && snapshot.is_none());
    // The lockstep names keep their meaning next to the rollback ones.
    assert_eq!(DIGEST_HISTORY, 16);
    assert_eq!(HEADER_BYTES, 16);
    assert_eq!(MAGIC, *b"RNWL");
    assert_ne!(INPUT_PACKET_MAGIC, MAGIC);
    let rollback_names = (
        DIGESTS_KEPT,
        INPUT_PACKET_HEADER_BYTES,
        INPUT_PACKET_VERSION,
    );
    assert_ne!(rollback_names, (DIGEST_HISTORY.into(), HEADER_BYTES, 0));
}
