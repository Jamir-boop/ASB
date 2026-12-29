//! Ported tests from `bridge/test/skills.test.ts`. Runs on Linux, macOS, and Windows.

use std::collections::BTreeMap;

fn normalize_lf(raw: &str) -> String {
    raw.replace("\r\n", "\n")
}

fn frontmatter(text: &str) -> BTreeMap<String, String> {
    let rest = text.strip_prefix("---\n").expect("frontmatter start");
    let end = rest.find("\n---\n").expect("frontmatter end");
    rest[..end]
        .split('\n')
        .map(|line| {
            let sep = line.find(": ").expect("frontmatter key: value");
            (line[..sep].to_owned(), line[sep + 2..].to_owned())
        })
        .collect()
}

const EXPECTED_DESC: &str = "Use for asb: session references, messages to Codex tasks or other machines, and messages to Claude Duet or other connector accounts.";
const EXPECTED_CODEX_DESC: &str = "Use for asb: session references, messages to Claude Code or Codex sessions, and messages to Claude Duet or other connector accounts.";

#[test]
fn the_model_can_load_the_claude_skill_and_its_list_entry_is_the_short_description() {
    let claude = normalize_lf(include_str!("../../../../../bridge/agent-skills/claude/bridge/SKILL.md"));
    let got = frontmatter(&claude);
    assert_eq!(got, BTreeMap::from([("name".into(), "bridge".into()), ("description".into(), EXPECTED_DESC.into())]));
}

#[test]
fn the_model_can_load_the_codex_skill_and_its_list_entry_is_the_short_description() {
    let codex = normalize_lf(include_str!("../../../../../bridge/agent-skills/codex/bridge/SKILL.md"));
    let got = frontmatter(&codex);
    assert_eq!(
        got,
        BTreeMap::from([("name".into(), "bridge".into()), ("description".into(), EXPECTED_CODEX_DESC.into())])
    );
}

#[test]
fn codex_allows_implicit_invocation_of_its_skill() {
    let policy = normalize_lf(include_str!("../../../../../bridge/agent-skills/codex/bridge/agents/openai.yaml"));
    assert!(policy.contains("  allow_implicit_invocation: true\n"));
    assert!(!policy.contains("false"));
}

#[test]
fn each_skill_file_stays_under_its_byte_budget() {
    let claude = normalize_lf(include_str!("../../../../../bridge/agent-skills/claude/bridge/SKILL.md"));
    let codex = normalize_lf(include_str!("../../../../../bridge/agent-skills/codex/bridge/SKILL.md"));
    let opencode = normalize_lf(include_str!("../../../../../bridge/agent-skills/opencode/bridge/SKILL.md"));
    assert!(claude.len() <= 2057, "claude skill bytes: {}", claude.len());
    assert!(codex.len() <= 1936, "codex skill bytes: {}", codex.len());
    assert!(opencode.len() <= 1927, "opencode skill bytes: {}", opencode.len());
}

#[test]
fn the_model_can_load_the_opencode_skill_and_its_list_entry_is_the_short_description() {
    let opencode = normalize_lf(include_str!("../../../../../bridge/agent-skills/opencode/bridge/SKILL.md"));
    let got = frontmatter(&opencode);
    assert_eq!(got, BTreeMap::from([("name".into(), "bridge".into()), ("description".into(), EXPECTED_DESC.into())]));
}
