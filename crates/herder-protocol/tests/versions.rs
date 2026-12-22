//! The wire versions are pinned: peers check them for equality, so changing one cuts every
//! peer on an older release off. See `AGENTS.md`, Product rules.

use herder_protocol::{PROTOCOL_VERSION, REPLICATION_VERSION};

#[test]
fn the_wire_versions_change_only_on_purpose() {
    assert_eq!(
        (PROTOCOL_VERSION, REPLICATION_VERSION),
        (6, 3),
        "a wire version changed. Every app or machine on an older herder will be refused \
         until it updates. Keep the protocol compatible instead (serde defaults, keep serving \
         what older peers send). Bump only in an owner-approved [CONTRACT] work item, and \
         update this test there."
    );
}
