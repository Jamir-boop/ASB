//! `test/usage-pricing.test.mjs`. Cases from T3 Code's usagePricing.test.ts (MIT, Copyright (c) 2026 T3 Tools Inc.) that apply to the standard
//! rates.

use asb_core::usage::Tokens;
use asb_core::usage::pricing::{
    Band, Cost, Rate, RateTable, lookup_rate, model_maker, parse_rate_table, price_tokens, rate_table_from_models,
    rate_table_models,
};
use serde_json::{Map, Value, json};

const TOKENS: Tokens = Tokens { uncached: 1200.0, cache_read: 54000.0, cache_write: 3000.0, output: 900.0 };

fn rate(input: f64) -> Value {
    json!({ "input_cost_per_token": input, "output_cost_per_token": input * 5.0 })
}

fn cached_rate(input: f64, cache_read: f64) -> Value {
    with(&rate(input), &json!({ "cache_read_input_token_cost": cache_read }))
}

fn with(base: &Value, changes: &Value) -> Value {
    let mut result = base.clone();
    result.as_object_mut().unwrap().extend(changes.as_object().unwrap().clone());
    result
}

fn table(entries: &[(&str, Value)]) -> RateTable {
    let document: Map<_, _> = entries.iter().map(|(key, value)| ((*key).to_owned(), value.clone())).collect();
    parse_rate_table(&Value::Object(document))
}

/// The base rates of a key of the table.
fn base(table: &RateTable, key: &str) -> Option<Band> {
    table.get(key).map(|rate| rate.base)
}

fn input(table: &RateTable, model: &str) -> Option<f64> {
    lookup_rate(table, model).map(|rate| rate.input)
}

fn assert_same(a: &RateTable, b: &RateTable) {
    assert_eq!(rate_table_models(a), rate_table_models(b));
}

/// The table after a save and a load.
fn through_disk(table: &RateTable) -> RateTable {
    rate_table_from_models(&asb_core::js::parse(&asb_core::js::stringify(&rate_table_models(table))).unwrap())
}

#[test]
fn the_cost_formula_on_fixed_rates_with_the_savings() {
    let table = table(&[(
        "claude-test-5",
        json!({ "input_cost_per_token": 5e-6, "output_cost_per_token": 2.5e-5, "cache_read_input_token_cost": 5e-7,
            "cache_creation_input_token_cost": 6.25e-6, "mode": "chat" }),
    )]);
    let wanted = Cost {
        uncached: 0.006,
        cache_read: 0.027,
        cache_write: 0.01875,
        output: 0.0225,
        total: 0.07425,
        savings: 0.243,
    };
    assert_eq!(price_tokens(&table, "claude-test-5", TOKENS), Some(wanted));
}

#[test]
fn a_missing_cache_rate_is_null_and_falls_back_to_the_input_rate() {
    let table = table(&[("gpt-test-1", rate(1e-6))]);
    let wanted = Band { input: 1e-6, output: 1e-6 * 5.0, cache_read: None, cache_write: None, cache_write_1h: None };
    assert_eq!(lookup_rate(&table, "gpt-test-1"), Some(wanted));
    assert_eq!(table.get("gpt-test-1"), Some(&Rate { base: wanted, above_200k: None, above_272k: None }));
    let cost = price_tokens(&table, "gpt-test-1", TOKENS).unwrap();
    assert_eq!((cost.cache_read, cost.cache_write, cost.savings), (0.054, 0.003, 0.0));
}

#[test]
fn an_unknown_model_a_bare_family_name_a_synthetic_model_and_a_model_with_no_output_rate_are_unpriced() {
    let table = table(&[
        ("claude-test-5", rate(1e-6)),
        ("opus", rate(1e-6)),
        ("broken", json!({ "input_cost_per_token": 1e-6 })),
        ("sample_spec", json!({ "input_cost_per_token": "one", "output_cost_per_token": "two" })),
    ]);
    for model in ["kimi-test", "opus", "<synthetic>", "broken"] {
        assert_eq!(price_tokens(&table, model, TOKENS), None, "{model}");
    }
    assert_eq!(table.len(), 2);
}

#[test]
fn matches_the_model_name_case_insensitively_trimmed_and_without_a_bracketed_variant() {
    let table = table(&[("claude-test-5-1", cached_rate(1e-5, 2.5e-7))]);
    let wanted = lookup_rate(&table, "claude-test-5-1");
    assert!(wanted.is_some());
    // ASB, not T3 Code: a prefix that LiteLLM does not know takes the rate of the bare name.
    for model in ["claude-test-5-1[1m]", " Claude-Test-5-1 ", "anthropic/Claude-Test-5-1[1m]"] {
        assert_eq!(lookup_rate(&table, model), wanted, "{model}");
    }
}

#[test]
fn keeps_the_canonical_rate_separate_from_a_reseller_in_either_order() {
    let canonical = ("claude-test-5", cached_rate(1e-5, 1e-6));
    let reseller = ("deepinfra/anthropic/claude-test-5", rate(1e-5));
    for entries in [[canonical.clone(), reseller.clone()], [reseller, canonical]] {
        let table = table(&entries);
        let cache_read = |model: &str| lookup_rate(&table, model).unwrap().cache_read;
        assert_eq!(cache_read("claude-test-5"), Some(1e-6));
        assert_eq!(cache_read("deepinfra/anthropic/claude-test-5"), None);
        assert_eq!(cache_read("other/claude-test-5"), Some(1e-6));
    }
}

#[test]
fn adds_a_bare_alias_when_every_qualified_entry_has_the_same_rate_and_the_lower_median_rate_of_resellers_that_differ() {
    let same = table(&[("provider-a/example-model", rate(1.0)), ("provider-b/example-model", rate(1.0))]);
    assert_eq!(lookup_rate(&same, "example-model"), lookup_rate(&same, "provider-a/example-model"));
    let ambiguous = table(&[("provider-a/example-model", rate(1.0)), ("provider-b/example-model", rate(3.0))]);
    assert_eq!(input(&ambiguous, "provider-a/example-model"), Some(1.0));
    assert_eq!(input(&ambiguous, "provider-b/example-model"), Some(3.0));
    assert_eq!(input(&ambiguous, "example-model"), Some(1.0));
}

#[test]
fn the_disk_form_of_a_table_gives_the_same_table_and_bad_entries_are_dropped() {
    let table = table(&[("gpt-test-1", cached_rate(1e-6, 1e-7)), ("claude-test-5", rate(2e-6))]);
    assert_same(&through_disk(&table), &table);
    let mut models = rate_table_models(&table);
    models["bad"] = json!({ "input": 1, "output": "x", "cacheRead": null, "cacheWrite": null });
    assert_eq!(rate_table_from_models(&models).len(), 2);
}

#[test]
fn model_makers_follow_every_contract_example_and_family_rule() {
    for (model, maker) in [
        ("claude-opus-5-5", "Anthropic"),
        ("opus", "Anthropic"),
        ("claude-opus-4-6[1m]", "Anthropic"),
        ("sonnet", "Anthropic"),
        ("haiku", "Anthropic"),
        ("fable", "Anthropic"),
        ("gpt-6.1-sol", "OpenAI"),
        ("codex-auto-review", "OpenAI"),
        ("o3-mini", "OpenAI"),
        ("o4", "OpenAI"),
        ("o1", "OpenAI"),
        ("chatgpt-test", "OpenAI"),
        ("omni-x", "Other"),
        ("anthropic/claude-sonnet-4-5", "Anthropic"),
        ("gemini-3.1-pro", "Google"),
        ("gemma", "Google"),
        ("grok", "xAI"),
        ("mimo-v2.6-pro", "Xiaomi MiMo"),
        ("kimi-k3", "Moonshot AI"),
        ("moonshot", "Moonshot AI"),
        ("glm-5.3-flash-free", "Z.ai"),
        ("qwen3.7-plus", "Qwen"),
        ("deepseek-v4.1-flash-free", "DeepSeek"),
        ("minimax-m3.1-flash-free", "MiniMax"),
        ("muse-spark-1.3-contributor-free", "Meta"),
        ("llama", "Meta"),
        ("devstral-small", "Mistral AI"),
        ("mistral", "Mistral AI"),
        ("codestral", "Mistral AI"),
        ("magistral", "Mistral AI"),
        ("space-bunny-free", "Other"),
        ("Tools/summaries", "Other"),
        ("", "Other"),
        ("route/  GPT-Test[large]", "OpenAI"),
    ] {
        assert_eq!(model_maker(model), maker, "{model}");
    }
}

#[test]
fn first_party_aliases_resolve_reseller_differences_including_old_cached_tables() {
    let first = table(&[
        ("xiaomi_mimo/mimo-v2.6-pro", cached_rate(1e-7, 3.6e-9)),
        ("opencode_go/mimo-v2.6-pro", cached_rate(1e-7, 3.625e-9)),
    ]);
    let own = first.get("xiaomi_mimo/mimo-v2.6-pro");
    assert_eq!(first.get("mimo-v2.6-pro"), own);
    let mut cached = rate_table_models(&first);
    cached.as_object_mut().unwrap().retain(|key, _| key.contains('/'));
    assert_eq!(rate_table_from_models(&cached).get("mimo-v2.6-pro"), own);
    // Resellers that differ: no alias in the table, and the lookup takes their lower median rate.
    for entries in [
        [("x/test", rate(2.0)), ("y/test", rate(1.0))],
        [("gemini/test", rate(1.0)), ("xai/test", rate(2.0))],
        [("route/xai/test", rate(1.0)), ("y/test", rate(2.0))],
    ] {
        let resellers = table(&entries);
        assert_eq!(resellers.get("test"), None);
        assert_eq!(input(&resellers, "test"), Some(1.0));
    }
    assert_eq!(base(&table(&[("x/test", rate(1.0)), ("y/test", rate(1.0))]), "test").unwrap().input, 1.0);
    let bare = table(&[("test", rate(3.0)), ("gemini/test", rate(1.0)), ("y/test", rate(2.0))]);
    assert_eq!(base(&bare, "test").unwrap().input, 3.0);
}

#[test]
fn the_entry_of_the_model_maker_gives_the_rate_when_the_qualified_entries_differ() {
    let glm = table(&[("dashscope/glm-5.2", rate(2.0)), ("zai/glm-5.2", rate(1.0)), ("y/glm-5.2", rate(3.0))]);
    assert_eq!(base(&glm, "glm-5.2").unwrap().input, 1.0);
    let mimo = table(&[
        ("opencode_go/mimo-v2.6-pro", cached_rate(1e-7, 3.625e-9)),
        ("xiaomi_mimo/mimo-v2.6-pro", cached_rate(1e-7, 3.6e-9)),
    ]);
    assert_eq!(base(&mimo, "mimo-v2.6-pro").unwrap().cache_read, Some(3.6e-9));
    // DashScope is not DeepSeek, so a DeepSeek model with only resellers takes their lower median rate.
    let deepseek = table(&[("dashscope/deepseek-test", rate(2.0)), ("y/deepseek-test", rate(1.0))]);
    assert_eq!(input(&deepseek, "deepseek-test"), Some(1.0));
    let same = table(&[("dashscope/glm-test", rate(1.0)), ("y/glm-test", rate(1.0))]);
    assert_eq!(base(&same, "glm-test").unwrap().input, 1.0);
}

#[test]
fn a_prefix_that_lite_llm_does_not_know_takes_the_rate_of_the_bare_name_with_the_maker_rule() {
    let rates = table(&[
        ("dashscope/glm-5.2", rate(2.0)),
        ("zai/glm-5.2", rate(1.0)),
        ("openrouter/z-ai/glm-5.2", rate(4.0)),
        ("deepseek/deepseek-test", rate(1.0)),
        ("together/deepseek-ai/deepseek-test", rate(1.5)),
        ("a/x-test", rate(1.0)),
        ("b/x-test", rate(2.0)),
    ]);
    assert_eq!(input(&rates, "z-ai/glm-5.2"), Some(1.0));
    assert_eq!(input(&rates, "Z-AI/GLM-5.2"), Some(1.0));
    // A key of the table wins over the bare name.
    assert_eq!(input(&rates, "openrouter/z-ai/glm-5.2"), Some(4.0));
    assert_eq!(input(&rates, "deepseek-ai/deepseek-test"), Some(1.0));
    // Resellers that differ give the lower median rate; unknown and bare family names stay Unpriced.
    assert_eq!(input(&rates, "vendor/x-test"), Some(1.0));
    assert_eq!(input(&rates, "vendor/kimi-test"), None);
    assert_eq!(price_tokens(&table(&[("opus", rate(1.0))]), "vendor/opus", TOKENS), None);
}

/// A LiteLLM entry with the long-request bands and the 1-hour cache write rates.
fn tiered() -> Value {
    json!({
        "input_cost_per_token": 1e-6, "output_cost_per_token": 4e-6, "cache_read_input_token_cost": 1e-7,
        "cache_creation_input_token_cost": 1.25e-6, "cache_creation_input_token_cost_above_1hr": 2e-6,
        "input_cost_per_token_above_200k_tokens": 2e-6, "output_cost_per_token_above_200k_tokens": 6e-6,
        "cache_read_input_token_cost_above_200k_tokens": 2e-7, "cache_creation_input_token_cost_above_200k_tokens": 2.5e-6,
        "cache_creation_input_token_cost_above_1hr_above_200k_tokens": 4e-6,
        "input_cost_per_token_above_272k_tokens": 3e-6, "output_cost_per_token_above_272k_tokens": 8e-6,
    })
}

fn band_200k(input: f64, output: f64) -> Value {
    json!({ "input_cost_per_token_above_200k_tokens": input, "output_cost_per_token_above_200k_tokens": output })
}

#[test]
fn the_tier_fields_of_a_lite_llm_entry_are_read_and_a_band_needs_its_input_and_output_rates() {
    let half = with(&rate(1e-6), &json!({ "input_cost_per_token_above_200k_tokens": 2e-6 }));
    let table = table(&[("m", tiered()), ("half", half)]);
    let band = |input, output, cache_read, cache_write, cache_write_1h| Band {
        input,
        output,
        cache_read,
        cache_write,
        cache_write_1h,
    };
    let wanted = Rate {
        base: band(1e-6, 4e-6, Some(1e-7), Some(1.25e-6), Some(2e-6)),
        above_200k: Some(band(2e-6, 6e-6, Some(2e-7), Some(2.5e-6), Some(4e-6))),
        above_272k: Some(band(3e-6, 8e-6, None, None, None)),
    };
    assert_eq!(table.get("m"), Some(&wanted));
    assert_eq!(table.get("half").unwrap().above_200k, None);
}

#[test]
fn a_tagged_model_takes_the_rates_of_its_band_and_its_1_hour_cache_write_rate() {
    let table =
        table(&[("m", tiered()), ("p", with(&rate(1e-6), &band_200k(2e-6, 6e-6))), ("n", cached_rate(1e-6, 1e-7))]);
    for (model, wanted) in [
        ("m", [1e-6, 4e-6, 1e-7, 1.25e-6]),
        ("m[272k+]", [3e-6, 8e-6, 1e-7, 1.25e-6]),
        ("m[200k+]", [2e-6, 6e-6, 2e-7, 2.5e-6]),
        ("m[1h]", [1e-6, 4e-6, 1e-7, 2e-6]),
        ("m[200k+,1h]", [2e-6, 6e-6, 2e-7, 4e-6]),
        // The 272k band has no 1-hour rate: the base one.
        ("m[272k+,1h]", [3e-6, 8e-6, 1e-7, 2e-6]),
    ] {
        let rate = lookup_rate(&table, model).unwrap();
        assert_eq!([rate.input, rate.output, rate.cache_read.unwrap(), rate.cache_write.unwrap()], wanted, "{model}");
    }
    // With no 272k band, the 200k band.
    assert_eq!(input(&table, "p[272k+]"), Some(2e-6));
    // A variant that is not a tag, and a tag that is not the last group, are the base rate.
    assert_eq!(lookup_rate(&table, "m[1m]"), lookup_rate(&table, "m"));
    assert_eq!(lookup_rate(&table, "m[1h][1m]"), lookup_rate(&table, "m"));
    assert_eq!(input(&table, "m[1m][200k+]"), Some(2e-6));
    // A model without tier fields: every tag has the base prices.
    for tag in ["[200k+]", "[272k+]", "[1h]", "[200k+,1h]", "[272k+,1h]"] {
        assert_eq!(price_tokens(&table, &format!("n{tag}"), TOKENS), price_tokens(&table, "n", TOKENS), "{tag}");
    }
    assert_eq!(price_tokens(&table, "unknown[1h]", TOKENS), None);
    let wanted = Cost {
        uncached: 0.0024,
        cache_read: 0.0108,
        cache_write: 0.012,
        output: 0.0054,
        total: 0.0306,
        savings: 0.0972,
    };
    assert_eq!(price_tokens(&table, "m[200k+,1h]", TOKENS), Some(wanted));
}

#[test]
fn the_disk_form_keeps_the_tier_fields_an_old_entry_gets_null_tier_fields_and_a_bad_tier_field_drops_the_model() {
    let table = table(&[("m", tiered()), ("n", rate(1e-6))]);
    assert_same(&through_disk(&table), &table);
    let old = rate_table_from_models(
        &json!({ "n": { "input": 1e-6, "output": 5e-6, "cacheRead": null, "cacheWrite": null } }),
    );
    let base = Band { input: 1e-6, output: 5e-6, cache_read: None, cache_write: None, cache_write_1h: None };
    assert_eq!(old.get("n"), Some(&Rate { base, above_200k: None, above_272k: None }));
    for bad in [
        json!({ "cacheWrite1h": "x" }),
        json!({ "above200k": { "input": 1 } }),
        json!({ "above272k": { "input": 1, "output": 2, "cacheRead": "x", "cacheWrite": null, "cacheWrite1h": null } }),
        json!({ "above200k": 5 }),
    ] {
        let mut models = rate_table_models(&table);
        models["bad"] = with(&models["m"], &bad);
        assert_eq!(rate_table_from_models(&models).len(), 2, "{bad}");
    }
}

#[test]
fn a_bare_alias_needs_the_same_tier_rates_too_else_resellers_with_the_same_base_rates_go_by_key() {
    let other = with(&tiered(), &json!({ "output_cost_per_token_above_272k_tokens": 9e-6 }));
    for entries in [
        [("provider-b/tiered-model", other), ("provider-a/tiered-model", tiered())],
        [("provider-a/tiered-model", tiered()), ("provider-b/tiered-model", tiered())],
    ] {
        let table = table(&entries);
        let own = lookup_rate(&table, "provider-a/tiered-model[272k+]");
        assert_eq!(lookup_rate(&table, "tiered-model[272k+]"), own);
    }
}

#[test]
fn a_bare_name_sold_only_by_resellers_at_different_rates_takes_the_lower_median_rate_with_its_bands() {
    let band = band_200k(9.0, 10.0);
    let rates = table(&[
        ("r1/maker-flash-1", rate(4.0)),
        ("r2/maker-flash-1", with(&rate(2.0), &band)),
        ("r3/maker-flash-1", rate(1.0)),
        ("r4/maker-flash-1", rate(3.0)),
        ("r5/maker/maker-flash-1", cached_rate(2.0, 0.5)),
        ("deepseek/deepseek-test", rate(8.0)),
        ("r1/deepseek-test", rate(1.0)),
    ]);
    // Sorted by input, then output, then key: r3 (1), r2 (2), r5 (2), r4 (3), r1 (4); the lower median is index floor(4 / 2) = 2, r5.
    // r5 has no band, and r2 has the same input and output rates, so its band fills the gap.
    assert_eq!(lookup_rate(&rates, "maker-flash-1"), base(&rates, "r5/maker/maker-flash-1"));
    assert_eq!(lookup_rate(&rates, "Other-Org/Maker-Flash-1"), base(&rates, "r5/maker/maker-flash-1"));
    let above = lookup_rate(&rates, "maker-flash-1[200k+]").unwrap();
    assert_eq!((above.input, above.output, above.cache_read), (9.0, 10.0, Some(0.5)));
    let even = table(&[
        ("a/even-model", rate(1.0)),
        ("b/even-model", with(&rate(2.0), &band)),
        ("c/even-model", rate(3.0)),
        ("d/even-model", rate(4.0)),
    ]);
    // A tier tag uses the band of the median rate.
    let wanted = Band { input: 9.0, output: 10.0, cache_read: None, cache_write: None, cache_write_1h: None };
    assert_eq!(lookup_rate(&even, "even-model[200k+]"), Some(wanted));
    // The maker's own entry still wins.
    assert_eq!(input(&rates, "deepseek-test"), Some(8.0));
}

#[test]
fn a_free_variant_has_the_rate_of_its_paid_model_else_it_stays_unpriced() {
    let table = table(&[
        ("maker-pro", cached_rate(2.0, 0.2)),
        ("a/maker-flash-1017", rate(1.0)),
        ("b/maker-flash-1017", rate(3.0)),
        ("zero-free", rate(0.0)),
    ]);
    assert_eq!(lookup_rate(&table, "vendor/maker-pro:free"), base(&table, "maker-pro"));
    assert_eq!(lookup_rate(&table, "maker-pro-free"), base(&table, "maker-pro"));
    assert_eq!(input(&table, "vendor/maker-flash-1017-free"), Some(1.0));
    assert_eq!(input(&table, "hungerg-free"), None);
    assert_eq!(input(&table, "opus:free"), None);
    // A free model that has its own rate keeps it.
    assert_eq!(input(&table, "zero-free"), Some(0.0));
}

#[test]
fn a_name_with_no_rate_tries_latest_and_thinking_off_preview_on_then_its_newest_dated_bare_key() {
    let table = table(&[
        ("maker-3", rate(1.0)),
        ("maker-3.1-pro-preview", rate(2.0)),
        ("maker-3.1-pro-preview-latest", rate(9.0)),
        ("claude-test-4-20250514", rate(3.0)),
        ("claude-test-4-20250201", rate(4.0)),
        ("claude-test-4-2025-06-01", rate(5.0)),
        ("claude-test-4-2025060", rate(6.0)),
        ("opus-20240229", rate(7.0)),
        ("r1/maker-3.1-pro", rate(8.0)),
        ("r2/maker-3.1-pro", rate(9.0)),
    ]);
    for (model, wanted) in [
        ("maker-3-latest", 1.0),
        ("maker-3-thinking", 1.0),
        // A -preview key wins over the reseller median of the bare name.
        ("maker-3.1-pro", 2.0),
        ("vendor/maker-3.1-pro", 2.0),
        // The largest date of the bare keys: 2025-06-01 beats 20250514; 7 digits are no date.
        ("claude-test-4", 5.0),
        // A key of the table is never replaced by a variant.
        ("claude-test-4-20250201", 4.0),
    ] {
        assert_eq!(input(&table, model), Some(wanted), "{model}");
    }
    for family in ["opus", "sonnet", "haiku", "fable", "synthetic", "opus-latest"] {
        assert_eq!(input(&table, family), None, "{family}");
    }
    // A name with thousands of endings must not use the stack.
    assert_eq!(input(&table, &format!("maker-3{}", "-latest".repeat(3_000))), Some(1.0));
}

/// The usage report looks up the names on the engine's one thread, so a name of 1 MB of endings must not hold it.
#[test]
fn a_name_of_one_megabyte_of_endings_takes_no_time() {
    let table = table(&[
        ("maker-3", rate(1.0)),
        ("maker-4-preview", rate(2.0)),
        ("maker-5-20250514", rate(3.0)),
        ("r1/maker-6", rate(4.0)),
        ("r2/maker-6", rate(5.0)),
    ]);
    let start = std::time::Instant::now();
    for ending in ["-latest", "-thinking", ":free", "-free"] {
        let endings = ending.repeat(1_000_000 / ending.len());
        for (name, wanted) in [
            ("maker-3", Some(1.0)),
            ("vendor/maker-3", Some(1.0)),
            ("maker-4", Some(2.0)),
            ("maker-5", Some(3.0)),
            ("vendor/maker-6", Some(4.0)),
            ("unknown", None),
        ] {
            assert_eq!(input(&table, &format!("{name}{endings}")), wanted, "{name} {ending}");
        }
    }
    // 24 lookups. One took more than 30 seconds when each step searched the whole name.
    assert!(start.elapsed() < std::time::Duration::from_secs(10), "{:?}", start.elapsed());
}

#[test]
fn a_missing_cache_rate_or_band_of_a_bare_name_comes_from_same_priced_keys_of_that_name_that_agree() {
    let vertex =
        with(&cached_rate(3.0, 0.3), &with(&band_200k(6.0, 12.0), &json!({ "cache_creation_input_token_cost": 4 })));
    let table = table(&[
        ("claude-test-4-5", rate(3.0)),
        ("vertex/claude-test-4-5", vertex),
        ("bedrock/claude-test-4-5", with(&rate(3.0), &band_200k(6.0, 12.0))),
        ("cheap/claude-test-4-5", with(&cached_rate(2.0, 0.1), &band_200k(5.0, 10.0))),
        ("gem-3-pro", rate(2.0)),
        ("a/gem-3-pro", cached_rate(2.0, 0.2)),
        ("b/gem-3-pro", cached_rate(2.0, 0.25)),
        ("set-model", cached_rate(1.0, 0.5)),
        ("a/set-model", cached_rate(1.0, 0.1)),
    ]);
    let filled = table.get("claude-test-4-5").unwrap();
    assert_eq!((filled.base.cache_read, filled.base.cache_write), (Some(0.3), Some(4.0)));
    assert_eq!(filled.above_200k.unwrap().input, 6.0);
    // The source keys do not change.
    assert_eq!(base(&table, "bedrock/claude-test-4-5").unwrap().cache_read, None);
    // Same-priced keys that disagree fill nothing; a set field never changes.
    assert_eq!(lookup_rate(&table, "gem-3-pro").unwrap().cache_read, None);
    assert_eq!(lookup_rate(&table, "set-model").unwrap().cache_read, Some(0.5));
    // The disk form keeps the filled rates.
    assert_same(&through_disk(&table), &table);
}
