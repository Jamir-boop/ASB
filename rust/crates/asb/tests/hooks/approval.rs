//! The approval that the phone shows for a Claude Code request (`test/phone-approvals.test.mjs`).

use asb::hook_wait::claude_approval;
use asb_core::requests::MAX_DISPLAY_TEXT;
use asb_core::requests::checked_approval;
use serde_json::{Map, Value, json};

use super::lossless;

fn approval_of(tool: &str, input: Value, extra: Value) -> Option<Value> {
    let mut hook = json!({ "session_id": "cccccccc-dddd-4eee-8fff-000000000007", "cwd": "/work", "hook_event_name": "PermissionRequest",
        "tool_name": tool, "tool_input": input });
    hook.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    Some(claude_approval(&lossless(&hook))?.to_value())
}

fn approval(tool: &str, input: Value) -> Option<Value> {
    approval_of(tool, input, json!({}))
}

fn display(tool: &str, input: Value) -> Value {
    approval(tool, input).unwrap()["display"].clone()
}

fn mono(label: &str, text: &str) -> Value {
    json!({ "label": label, "text": text, "mono": true })
}

fn plain(label: &str, text: &str) -> Value {
    json!({ "label": label, "text": text, "mono": false })
}

fn text(display: &Value, index: usize) -> &str {
    display[index]["text"].as_str().unwrap()
}

#[test]
fn a_command_is_shown_whole_or_not_at_all_and_a_description_can_be_cut() {
    let list = json!([mono("Command", "ls -la /work"), plain("Description", "List the files")]);
    assert_eq!(
        approval("Bash", json!({ "command": "ls -la /work", "description": "List the files" })).unwrap(),
        json!({ "kind": "tool", "title": "Allow Bash?", "note": true, "display": list })
    );
    assert_eq!(display("Bash", json!({ "command": "ls" })), json!([mono("Command", "ls")]));
    let long = display("Bash", json!({ "command": "ls", "description": "d".repeat(600) }));
    assert_eq!(text(&long, 1), format!("{}…", "d".repeat(499)));
    // The control characters and the invisible and direction marks are removed from a part, a newline stays.
    for (description, shown) in [("a\u{1b}b\nc", "ab\nc"), ("safe\u{202e}txt.exe\u{200b}\u{85}\u{feff}", "safetxt.exe")]
    {
        assert_eq!(text(&display("Bash", json!({ "command": "ls", "description": description })), 1), shown);
    }
    assert_eq!(display("WebSearch", json!({ "query": "a\u{2066}b\u{2069}" })), json!([plain("Query", "ab")]));
    assert_eq!(text(&display("WebSearch", json!({ "query": "q".repeat(700) })), 0).chars().count(), 500);
    assert_eq!(text(&display("Bash", json!({ "command": "x".repeat(MAX_DISPLAY_TEXT) })), 0).len(), MAX_DISPLAY_TEXT);
    assert_eq!(
        text(&display("Bash", json!({ "command": "x".repeat(MAX_DISPLAY_TEXT + 1) })), 0),
        format!("{}…", "x".repeat(MAX_DISPLAY_TEXT - 1))
    );
    assert_eq!(text(&display("Bash", json!({ "command": "echo \u{1b}[31mred" })), 0), "echo [31mred");
    assert_eq!(text(&display("Bash", json!({ "command": "two\nlines\tok" })), 0), "two\nlines\tok");
    for input in [json!({ "command": "" }), json!({ "command": "\u{1b}\u{202e}" }), json!({})] {
        assert_eq!(approval("Bash", input), None);
    }
}

#[test]
fn a_file_or_web_tool_shows_its_target_and_never_its_content() {
    let write = json!({ "file_path": "/work/a.txt", "content": "Secret file content" });
    let edit = |old: &str, new: &str, all: bool| json!({ "file_path": "/work/a.txt", "old_string": old, "new_string": new, "replace_all": all });
    let fetch = json!({ "url": "https://example.com/x", "prompt": "Secret prompt" });
    for (tool, input, expected) in [
        ("Write", write, json!([mono("File", "/work/a.txt"), plain("Size", "19 characters")])),
        (
            "Edit",
            edit("Secret old", "Secret newer", true),
            json!([mono("File", "/work/a.txt"), plain("Change", "10 to 12 characters, all matches")]),
        ),
        ("Edit", edit("a", "", false), json!([mono("File", "/work/a.txt"), plain("Change", "1 to 0 characters")])),
        (
            "NotebookEdit",
            json!({ "notebook_path": "/work/n.ipynb", "new_source": "Secret cell" }),
            json!([mono("File", "/work/n.ipynb")]),
        ),
        ("WebFetch", fetch, json!([mono("URL", "https://example.com/x")])),
        ("SyntheticTool", json!({ "alpha": "Secret", "beta": 1 }), json!([plain("Input", "alpha, beta")])),
    ] {
        assert_eq!(display(tool, input), expected, "{tool}");
    }
    for (tool, input, expected) in [
        (
            "Write",
            json!({ "file_path": format!("/work/{}", "p".repeat(MAX_DISPLAY_TEXT)) }),
            format!("/work/{}…", "p".repeat(MAX_DISPLAY_TEXT - "/work/…".chars().count())),
        ),
        ("Edit", json!({ "file_path": "/work/a\u{7}.txt" }), "/work/a.txt".to_owned()),
        ("NotebookEdit", json!({ "notebook_path": "/work/\u{1b}n.ipynb" }), "/work/n.ipynb".to_owned()),
        (
            "WebFetch",
            json!({ "url": format!("https://example.com/{}", "u".repeat(2000)) }),
            format!("https://example.com/{}…", "u".repeat(1979)),
        ),
        ("WebFetch", json!({ "url": "https://example.com/\0" }), "https://example.com/".to_owned()),
    ] {
        assert_eq!(text(&display(tool, input), 0), expected, "{tool}");
    }
    for (tool, input) in [
        ("Write", json!({ "file_path": "" })),
        ("Edit", json!({ "file_path": "\u{7}" })),
        ("NotebookEdit", json!({ "notebook_path": "\u{1b}" })),
        ("WebFetch", json!({ "url": "\0" })),
    ] {
        assert_eq!(approval(tool, input), None, "{tool}");
    }
}

#[test]
fn an_mcp_tool_shows_its_server_and_the_names_of_its_input() {
    let input = json!({ "text": "Secret value", "count": 2 });
    let named =
        approval_of("mcp__spike__echo_test", input, json!({ "mcp_server": { "name": "spike", "source": "x" } }));
    assert_eq!(named.unwrap()["display"], json!([plain("Server", "spike"), plain("Input", "text, count")]));
    assert_eq!(text(&display("mcp__other__tool", json!({})), 0), "other");
    let many: Map<_, _> = (0..25).map(|index| (format!("k{index}"), json!("Secret"))).collect();
    let shown = display("mcp__spike__echo_test", Value::Object(many));
    let mut names: Vec<_> = (0..20).map(|index| format!("k{index}")).collect();
    names.push("…".to_owned());
    assert_eq!(text(&shown, 1), names.join(", "));
}

#[test]
fn a_subagent_call_says_so_in_the_title() {
    let subagent = json!({ "agent_id": "a-1", "agent_type": "general-purpose" });
    let title = approval_of("Bash", json!({ "command": "ls" }), subagent).unwrap()["title"].clone();
    assert_eq!(title, "Allow Bash for a subagent?");
}

#[test]
fn a_plan_is_shown_whole_up_to_16000_characters_and_never_its_file_path() {
    let plan = "Step 1\tmake c.txt\nStep 2\tcheck it";
    let input = json!({ "plan": plan, "planFilePath": "/work/plans/secret-slug.md" });
    let after = plain("After approval", "Bypass permissions mode, if this session allows it");
    let list = json!([plain("Plan", plan), after]);
    let expected = json!({ "kind": "plan", "title": "Approve this plan?", "note": true, "display": list });
    assert_eq!(approval_of("ExitPlanMode", input, json!({ "permission_mode": "plan" })), Some(expected.clone()));
    assert!(approval("ExitPlanMode", json!({ "plan": "p".repeat(MAX_DISPLAY_TEXT) })).is_some());
    assert_eq!(
        text(&display("ExitPlanMode", json!({ "plan": "p".repeat(MAX_DISPLAY_TEXT + 1) })), 0),
        format!("{}…", "p".repeat(MAX_DISPLAY_TEXT - 1))
    );
    for (raw, shown) in [("a\u{202e}b", "ab"), ("a\u{200b}b", "ab"), ("\u{feff}a", "a"), ("a\u{1b}b", "ab")] {
        assert_eq!(text(&display("ExitPlanMode", json!({ "plan": raw })), 0), shown);
    }
    for input in [json!({ "plan": "\u{202e}" }), json!({ "plan": 1 }), json!({ "plan": "" }), json!({})] {
        assert_eq!(approval("ExitPlanMode", input), None);
    }
    // `agent_id: null` is not a subagent; a non-null `agent_id` keeps a plan on the PC.
    assert_eq!(approval_of("ExitPlanMode", json!({ "plan": plan }), json!({ "agent_id": null })), Some(expected));
    assert_eq!(approval_of("ExitPlanMode", json!({ "plan": plan }), json!({ "agent_id": "a-1" })), None);
}

#[test]
fn permission_suggestions_add_allow_always_label() {
    let suggestions = json!([{ "type": "addRules", "rules": [{ "toolName": "Bash", "ruleContent": "ls" }] }]);
    let with =
        approval_of("Bash", json!({ "command": "ls" }), json!({ "permission_suggestions": suggestions })).unwrap();
    assert_eq!(with["allowAlwaysLabel"], "Always allow");
    assert!(checked_approval(&lossless(&with)).is_some());
    for extra in [json!({}), json!({ "permission_suggestions": [] }), json!({ "permission_suggestions": null })] {
        let without = approval_of("Bash", json!({ "command": "ls" }), extra).unwrap();
        assert_eq!(without.get("allowAlwaysLabel"), None);
    }
}

#[test]
fn the_engine_takes_each_approval_of_the_client() {
    for (tool, input) in [
        ("Bash", json!({ "command": "x".repeat(MAX_DISPLAY_TEXT), "description": "d".repeat(600) })),
        ("Write", json!({ "file_path": "/work/a.txt", "content": "text" })),
        ("Edit", json!({ "file_path": "/work/a.txt", "old_string": "a", "new_string": "" })),
        ("WebFetch", json!({ "url": "https://example.com/x" })),
        ("ExitPlanMode", json!({ "plan": "p".repeat(MAX_DISPLAY_TEXT) })),
    ] {
        assert!(checked_approval(&lossless(&approval(tool, input).unwrap())).is_some(), "{tool}");
    }
}
