//! `test/session-targets.test.mjs`: the bridge ID of an mcode session. The other tests are for the targets (a later part).

use asb_core::mcode::live::mcode_bridge_id;

#[test]
fn mcode_bridge_id_is_a_stable_uuid_v5_that_differs_from_opencode_bridge_id_of_the_same_text() {
    // The value of the baseline. `opencodeBridgeId` of this text has no `mcode:` before it, so it is another one.
    let id = mcode_bridge_id("mvs_0123456789abcdef0123456789abcdef");
    assert_eq!(id, "f93d1c27-951a-5241-86da-33e70b232a1b");
    assert_ne!(id, mcode_bridge_id(&format!("mvs_{}", "f".repeat(32))));
}
