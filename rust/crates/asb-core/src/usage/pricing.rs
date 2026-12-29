//! Prices of the tokens (port of `src/usage-pricing.mjs`).
//!
//! Ported from T3 Code (<https://github.com/pingdotgg/t3code>), apps/server/src/usage/usagePricing.ts, commit 3cb16cf. MIT License,
//! Copyright (c) 2026 T3 Tools Inc. See THIRD_PARTY_NOTICES.md.
//! ASB keeps the standard rates of each model and the long-request and 1-hour cache write rates: transcripts give no speed tier that ASB
//! keeps, and the aggregated records have no provider-reported cost.

use std::collections::HashMap;
use std::sync::OnceLock;

use indexmap::IndexMap;
use serde_json::{Map, Value, json};

use super::Tokens;
use super::types::compare_numbers;
use crate::js;

/// The tags of a model name that the usage parsers give to tokens of a long request or a 1-hour cache write: its last bracket group.
const TIER_TAGS: [&str; 5] = ["[200k+]", "[272k+]", "[1h]", "[200k+,1h]", "[272k+,1h]"];

/// The tier tag at the end of a model name (`TIER_TAG.exec(model)`).
pub fn tier_tag(model: &str) -> Option<&'static str> {
    TIER_TAGS.into_iter().find(|tag| model.ends_with(tag))
}

/// The model name with the tag of a prompt size (input tokens with the cached ones) and of a 1-hour cache write.
pub fn tier_model(model: &str, prompt_tokens: f64, is_hour_cache_write: bool) -> String {
    let size = if prompt_tokens > 272_000.0 {
        "272k+"
    } else if prompt_tokens > 200_000.0 {
        "200k+"
    } else {
        ""
    };
    match (size, is_hour_cache_write) {
        ("", false) => model.to_owned(),
        ("", true) => format!("{model}[1h]"),
        (size, false) => format!("{model}[{size}]"),
        (size, true) => format!("{model}[{size},1h]"),
    }
}

/// USD per token above a request size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Band {
    pub input: f64,
    pub output: f64,
    pub cache_read: Option<f64>,
    pub cache_write: Option<f64>,
    pub cache_write_1h: Option<f64>,
}

impl Band {
    fn to_value(self) -> Value {
        let rate = |value: Option<f64>| value.map_or(Value::Null, js::number);
        json!({
            "input": js::number(self.input),
            "output": js::number(self.output),
            "cacheRead": rate(self.cache_read),
            "cacheWrite": rate(self.cache_write),
            "cacheWrite1h": rate(self.cache_write_1h),
        })
    }
}

/// USD per token of one model. A missing cache rate or band is `None`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rate {
    pub base: Band,
    pub above_200k: Option<Band>,
    pub above_272k: Option<Band>,
}

impl Rate {
    pub fn to_value(self) -> Value {
        let mut value = self.base.to_value();
        for (key, band) in [("above200k", self.above_200k), ("above272k", self.above_272k)] {
            value[key] = band.map_or(Value::Null, Band::to_value);
        }
        value
    }
}

fn finite(value: Option<&Value>) -> Option<f64> {
    value.and_then(Value::as_f64)
}

/// The rates of a LiteLLM entry: `above` is the part of the names for a request size. Omits LiteLLM's flex, priority, and batches variants,
/// which transcripts do not record.
fn read_band(entry: &Value, above: &str) -> Option<Band> {
    let rate = |name: &str| finite(entry.get(format!("{name}{above}")));
    Some(Band {
        input: rate("input_cost_per_token")?,
        output: rate("output_cost_per_token")?,
        cache_read: rate("cache_read_input_token_cost"),
        cache_write: rate("cache_creation_input_token_cost"),
        cache_write_1h: rate("cache_creation_input_token_cost_above_1hr"),
    })
}

fn read_token_rates(entry: &Value) -> Option<Rate> {
    Some(Rate {
        base: read_band(entry, "")?,
        above_200k: read_band(entry, "_above_200k_tokens"),
        above_272k: read_band(entry, "_above_272k_tokens"),
    })
}

fn normalize_rate_key(model: &str) -> String {
    js::trim(model).to_lowercase()
}

fn bare_model_name(key: &str) -> &str {
    key.rfind('/').map_or(key, |slash| &key[slash + 1..])
}

/// Price Claude's bracketed context variants at the base tier, the only name the rate table knows.
fn strip_variant_suffix(key: &str) -> &str {
    key.find('[').map_or(key, |bracket| &key[..bracket])
}

/// The LiteLLM provider of each model maker that sells its own models.
fn maker_provider(maker: &str) -> Option<&'static str> {
    Some(match maker {
        "Google" => "gemini",
        "xAI" => "xai",
        "Xiaomi MiMo" => "xiaomi_mimo",
        "Moonshot AI" => "moonshot",
        "Z.ai" => "zai",
        "Qwen" => "dashscope",
        "DeepSeek" => "deepseek",
        "MiniMax" => "minimax",
        "Mistral AI" => "mistral",
        _ => return None,
    })
}

/// The first value when all values agree.
fn agreed<T: PartialEq + Copy>(mut values: impl Iterator<Item = T>) -> Option<T> {
    let first = values.next()?;
    values.all(|value| value == first).then_some(first)
}

/// Each missing cache rate or band of a bare name's rate comes from the other keys of that bare name with the same input and output rates,
/// when all of them that have the field agree on it. A field that is set never changes.
fn fill_missing(rate: Rate, others: &[(&str, Rate)]) -> Rate {
    let same = || {
        let is_same = |other: &Rate| other.base.input == rate.base.input && other.base.output == rate.base.output;
        others.iter().map(|(_, other)| *other).filter(is_same)
    };
    let base = Band {
        cache_read: rate.base.cache_read.or_else(|| agreed(same().filter_map(|other| other.base.cache_read))),
        cache_write: rate.base.cache_write.or_else(|| agreed(same().filter_map(|other| other.base.cache_write))),
        cache_write_1h: rate
            .base
            .cache_write_1h
            .or_else(|| agreed(same().filter_map(|other| other.base.cache_write_1h))),
        ..rate.base
    };
    Rate {
        base,
        above_200k: rate.above_200k.or_else(|| agreed(same().filter_map(|other| other.above_200k))),
        above_272k: rate.above_272k.or_else(|| agreed(same().filter_map(|other| other.above_272k))),
    }
}

/// The maker of a model, from its name.
pub fn model_maker(model: &str) -> &'static str {
    let model = js::trim(model.rfind('/').map_or(model, |slash| &model[slash + 1..])).to_lowercase();
    let name = strip_variant_suffix(&model);
    let starts = |prefixes: &[&str]| prefixes.iter().any(|prefix| name.starts_with(prefix));
    // `o1`, `o3`, or `o4`, alone or before a hyphen.
    let is_reasoning = ["o1", "o3", "o4"]
        .iter()
        .any(|prefix| name.strip_prefix(prefix).is_some_and(|rest| rest.is_empty() || rest.starts_with('-')));
    if name.starts_with("claude") || ["opus", "sonnet", "haiku", "fable"].contains(&name) {
        "Anthropic"
    } else if is_reasoning || starts(&["gpt-", "chatgpt", "codex-"]) {
        "OpenAI"
    } else if starts(&["gemini", "gemma"]) {
        "Google"
    } else if starts(&["grok"]) {
        "xAI"
    } else if starts(&["mimo"]) {
        "Xiaomi MiMo"
    } else if starts(&["kimi", "moonshot"]) {
        "Moonshot AI"
    } else if starts(&["glm"]) {
        "Z.ai"
    } else if starts(&["qwen"]) {
        "Qwen"
    } else if starts(&["deepseek"]) {
        "DeepSeek"
    } else if starts(&["minimax"]) {
        "MiniMax"
    } else if starts(&["llama", "muse-spark"]) {
        "Meta"
    } else if starts(&["mistral", "codestral", "devstral", "magistral"]) {
        "Mistral AI"
    } else {
        "Other"
    }
}

/// The date and the key of the newest dated form of a name.
struct Dated {
    date: String,
    key: String,
}

/// The rates of the price list by model name. It does not change after it is made.
#[derive(Default)]
pub struct RateTable {
    rates: IndexMap<String, Rate>,
    /// The rate of each bare name that only resellers sell, at differing rates. The lookup tries it last, after the name variants.
    reseller_medians: HashMap<String, Rate>,
    newest_dated: OnceLock<HashMap<String, Dated>>,
    /// The bytes of the longest key of the table: a longer name has no rate.
    longest_key: usize,
}

impl RateTable {
    pub fn len(&self) -> usize {
        self.rates.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rates.is_empty()
    }

    pub fn get(&self, key: &str) -> Option<&Rate> {
        self.rates.get(key)
    }

    fn with_bare_aliases(rates: IndexMap<String, Rate>) -> Self {
        let mut groups: IndexMap<&str, Vec<(&str, Rate)>> = IndexMap::new();
        for (key, rate) in &rates {
            let alias = bare_model_name(key);
            if !alias.is_empty() {
                groups.entry(alias).or_default().push((key, *rate));
            }
        }
        let mut aliases = Vec::new();
        let mut reseller_medians = HashMap::new();
        for (alias, entries) in &groups {
            let (chosen, is_median) = match rates.get(*alias) {
                Some(rate) => (*rate, false),
                None => choose_rate(alias, entries),
            };
            let filled = fill_missing(chosen, entries);
            if is_median {
                reseller_medians.insert((*alias).to_owned(), filled);
            } else {
                aliases.push(((*alias).to_owned(), filled));
            }
        }
        let mut rates = rates;
        rates.extend(aliases);
        // Each reseller median and each dated name is a part of a key.
        let longest_key = rates.keys().map(String::len).max().unwrap_or(0);
        Self { rates, reseller_medians, newest_dated: OnceLock::new(), longest_key }
    }

    /// The newest dated bare key of each name: `<name>-YYYYMMDD` or `<name>-YYYY-MM-DD`.
    fn newest_dated(&self, name: &str) -> Option<&Rate> {
        let index = self.newest_dated.get_or_init(|| {
            let mut index: HashMap<String, Dated> = HashMap::new();
            for key in self.rates.keys() {
                let Some((name, date)) = dated_name(key) else { continue };
                if index.get(name).is_none_or(|newest| date > newest.date) {
                    index.insert(name.to_owned(), Dated { date, key: key.clone() });
                }
            }
            index
        });
        self.rates.get(&index.get(name)?.key)
    }

    /// The rate of the key, else of its bare name. A prefix that LiteLLM does not know (z-ai/glm-5.2) takes the rate of the bare name, which
    /// the maker rule chose.
    fn known_rate(&self, key: &str, bare_name: &str) -> Option<&Rate> {
        let rate_of = |name: &str| if name.len() > self.longest_key { None } else { self.rates.get(name) };
        rate_of(key).or_else(|| rate_of(bare_name))
    }

    /// The newest dated bare key of a name, else the lower median rate of its resellers.
    fn last_resort_rate(&self, bare_name: &str) -> Option<&Rate> {
        if bare_name.len() > self.longest_key {
            return None;
        }
        self.newest_dated(bare_name).or_else(|| self.reseller_medians.get(bare_name))
    }

    /// The rate of a normalized name without its variant: the key, else its bare name. A name with no rate tries, in order, the paid model of a
    /// free variant, the name without `-latest` or `-thinking`, with `-preview`, its newest dated bare key, and the lower median rate of its
    /// resellers.
    fn base_rate(&self, key: &str) -> Option<&Rate> {
        let mut key = key;
        // No ending has a slash, so the bare name starts at the same place in each name on the way.
        let bare_start = key.len() - bare_model_name(key).len();
        // The names on the way that have no rate of their own; the last one is tried first. A list and no recursion, and no search in a name that is
        // longer than each key, because a transcript can hold a name with any number of endings.
        let mut names = Vec::new();
        loop {
            let bare_name = &key[bare_start..];
            if bare_name.is_empty() || is_unpriceable(bare_name) {
                break;
            }
            if let Some(rate) = self.known_rate(key, bare_name) {
                return Some(rate);
            }
            if let Some(paid) = key.strip_suffix(":free").or_else(|| key.strip_suffix("-free")) {
                key = paid;
                continue;
            }
            names.push(key);
            match key.strip_suffix("-latest").or_else(|| key.strip_suffix("-thinking")) {
                Some(plain) => key = plain,
                None => break,
            }
        }
        names.into_iter().rev().find_map(|name| {
            let bare_name = &name[bare_start..];
            if !name.ends_with("-preview") && bare_name.len() <= self.longest_key {
                let preview = format!("{name}-preview");
                let bare_preview = &preview[bare_start..];
                if let Some(rate) =
                    self.known_rate(&preview, bare_preview).or_else(|| self.last_resort_rate(bare_preview))
                {
                    return Some(rate);
                }
            }
            self.last_resort_rate(bare_name)
        })
    }
}

/// Synthetic messages are unbilled; bare family names are generation-ambiguous and remain unpriced.
fn is_unpriceable(bare_name: &str) -> bool {
    ["<synthetic>", "synthetic", "opus", "sonnet", "haiku", "fable"].contains(&bare_name)
}

/// The rate of a bare name that is no key itself, and if it is only a reseller median.
fn choose_rate(alias: &str, entries: &[(&str, Rate)]) -> (Rate, bool) {
    let (_, first) = entries[0];
    if entries.iter().all(|(_, rate)| *rate == first) {
        return (first, false);
    }
    // The rate of the model's own company resolves reseller differences.
    let own_key = maker_provider(model_maker(alias)).map(|provider| format!("{provider}/{alias}"));
    if let Some((_, rate)) = own_key.and_then(|own_key| entries.iter().find(|(key, _)| *key == own_key)) {
        return (*rate, false);
    }
    // Resellers only: the lower median entry by input rate, then output rate, then key.
    let mut sorted = entries.to_vec();
    sorted.sort_by(|(a_key, a), (b_key, b)| {
        compare_numbers(a.base.input, b.base.input)
            .then_with(|| compare_numbers(a.base.output, b.base.output))
            .then_with(|| js::utf16_compare(a_key, b_key))
    });
    (sorted[(sorted.len() - 1) / 2].1, true)
}

/// The name and the date without hyphens of a dated bare key: `/^(.+)-(\d{8}|\d{4}-\d{2}-\d{2})$/`.
fn dated_name(key: &str) -> Option<(&str, String)> {
    if key.contains('/') {
        return None;
    }
    let split = |date_length: usize| {
        let (name, date) = key.split_at_checked(key.len().checked_sub(date_length)?)?;
        Some((name.strip_suffix('-')?, date))
    };
    let is_date = |date: &str, hyphens: &[usize]| {
        date.bytes()
            .enumerate()
            .all(|(at, byte)| if hyphens.contains(&at) { byte == b'-' } else { byte.is_ascii_digit() })
    };
    let (name, date) = split(8)
        .filter(|(_, date)| is_date(date, &[]))
        .or_else(|| split(10).filter(|(_, date)| is_date(date, &[4, 7])))?;
    let is_line = !name.is_empty() && !name.contains(['\n', '\r', '\u{2028}', '\u{2029}']);
    is_line.then(|| (name, date.replace('-', "")))
}

/// `Object.entries(value)`: an array has its indexes as keys.
fn entries(value: &Value) -> Vec<(String, &Value)> {
    match value {
        Value::Array(items) => items.iter().enumerate().map(|(index, item)| (index.to_string(), item)).collect(),
        Value::Object(map) => map.iter().map(|(key, item)| (key.clone(), item)).collect(),
        _ => Vec::new(),
    }
}

/// The rate table of a LiteLLM price document. Drops models missing input or output rates to avoid understating cost.
pub fn parse_rate_table(document: &Value) -> RateTable {
    let mut rates = IndexMap::new();
    for (name, entry) in entries(document) {
        let key = normalize_rate_key(&name);
        if let (Some(rate), false) = (read_token_rates(entry), key.is_empty()) {
            rates.insert(key, rate);
        }
    }
    RateTable::with_bare_aliases(rates)
}

/// A cache rate of the ASB disk cache: `null` or a finite number. The outer `None` is a value that is not valid.
fn saved_rate(value: Option<&Value>) -> Option<Option<f64>> {
    match value? {
        Value::Null => Some(None),
        value => value.as_f64().map(Some),
    }
}

/// `saved_rate` for a field that an older cache does not have.
fn later_rate(value: Option<&Value>) -> Option<Option<f64>> {
    value.map_or(Some(None), |value| saved_rate(Some(value)))
}

fn saved_band(value: Option<&Value>) -> Option<Option<Band>> {
    match value {
        None | Some(Value::Null) => Some(None),
        Some(band) => Some(Some(Band {
            input: finite(band.get("input"))?,
            output: finite(band.get("output"))?,
            cache_read: saved_rate(band.get("cacheRead"))?,
            cache_write: saved_rate(band.get("cacheWrite"))?,
            cache_write_1h: saved_rate(band.get("cacheWrite1h"))?,
        })),
    }
}

fn saved_rates(rate: &Value) -> Option<Rate> {
    Some(Rate {
        base: Band {
            input: finite(rate.get("input"))?,
            output: finite(rate.get("output"))?,
            cache_read: saved_rate(rate.get("cacheRead"))?,
            cache_write: saved_rate(rate.get("cacheWrite"))?,
            cache_write_1h: later_rate(rate.get("cacheWrite1h"))?,
        },
        above_200k: saved_band(rate.get("above200k"))?,
        above_272k: saved_band(rate.get("above272k"))?,
    })
}

/// The rate table of the ASB disk cache: the `models` object that `rate_table_models` made. A missing tier field is null.
pub fn rate_table_from_models(models: &Value) -> RateTable {
    let rates = entries(models).into_iter().filter_map(|(key, rate)| Some((key, saved_rates(rate)?))).collect();
    RateTable::with_bare_aliases(rates)
}

pub fn rate_table_models(table: &RateTable) -> Value {
    Value::Object(table.rates.iter().map(|(key, rate)| (key.clone(), rate.to_value())).collect::<Map<_, _>>())
}

/// The rate of a tagged model is its tier rate: the band of its size tag (272k+ falls back to the 200k band), and the 1-hour cache write rate
/// for a 1h tag. A missing tier rate falls back to the base rate.
fn tier_rate(rate: &Rate, tag: &str) -> Band {
    let base = rate.base;
    let band = if tag.contains("272k+") {
        rate.above_272k.or(rate.above_200k)
    } else if tag.contains("200k+") {
        rate.above_200k
    } else {
        None
    };
    let band = band.map_or(base, |band| Band {
        cache_read: band.cache_read.or(base.cache_read),
        cache_write: band.cache_write.or(base.cache_write),
        cache_write_1h: band.cache_write_1h.or(base.cache_write_1h),
        ..band
    });
    if tag.contains("1h") { Band { cache_write: band.cache_write_1h.or(band.cache_write), ..band } } else { band }
}

/// The rate of a model name of a record, with its tier.
pub fn lookup_rate(table: &RateTable, model: &str) -> Option<Band> {
    let rate = table.base_rate(strip_variant_suffix(&normalize_rate_key(model)))?;
    Some(tier_tag(js::trim(model)).map_or(rate.base, |tag| tier_rate(rate, tag)))
}

/// `Math.round(value)`: a half goes up.
pub(super) fn round(value: f64) -> f64 {
    let floor = value.floor();
    if value - floor >= 0.5 { floor + 1.0 } else { floor }
}

pub fn round_usd(value: f64) -> f64 {
    round(value * 1e6) / 1e6
}

/// USD by token type, the total, and the cache savings.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Cost {
    pub uncached: f64,
    pub cache_read: f64,
    pub cache_write: f64,
    pub output: f64,
    pub total: f64,
    pub savings: f64,
}

impl Cost {
    pub fn to_value(self) -> Value {
        json!({
            "uncached": js::number(self.uncached),
            "cacheRead": js::number(self.cache_read),
            "cacheWrite": js::number(self.cache_write),
            "output": js::number(self.output),
            "total": js::number(self.total),
            "savings": js::number(self.savings),
        })
    }
}

/// The cost of the tokens; `None` for a model with no rate (Unpriced). Missing cache rates fall back to input pricing; Anthropic normally
/// discounts reads and charges extra for writes.
pub fn price_tokens(table: &RateTable, model: &str, tokens: Tokens) -> Option<Cost> {
    let rate = lookup_rate(table, model)?;
    let cache_read_rate = rate.cache_read.unwrap_or(rate.input);
    let uncached = tokens.uncached * rate.input;
    let cache_read = tokens.cache_read * cache_read_rate;
    let cache_write = tokens.cache_write * rate.cache_write.unwrap_or(rate.input);
    let output = tokens.output * rate.output;
    Some(Cost {
        uncached: round_usd(uncached),
        cache_read: round_usd(cache_read),
        cache_write: round_usd(cache_write),
        output: round_usd(output),
        total: round_usd(uncached + cache_read + cache_write + output),
        savings: round_usd(tokens.cache_read * (rate.input - cache_read_rate)),
    })
}
