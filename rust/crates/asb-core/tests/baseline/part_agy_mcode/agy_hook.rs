//! `test/agy-hook.test.mjs`: the text rule of a typed message. The other tests are for the hook install (a later part).

use asb_core::agy::mailbox::typed_agy_text;

#[test]
fn agy_messages_that_start_with_a_command_or_help_key_get_a_plain_first_line_only_for_peer_messages() {
    for text in ["?x", " /exit", "\n!echo hi"] {
        assert_eq!(typed_agy_text(text, false), format!("Message:\n{text}"));
        assert_eq!(typed_agy_text(text, true), text);
    }
    assert_eq!(typed_agy_text("what?", false), "what?");
    assert_eq!(typed_agy_text("what?", true), "what?");
    assert_eq!(typed_agy_text("a\u{1b}[31mb\r\nc", true), "a[31mb\nc");
}
