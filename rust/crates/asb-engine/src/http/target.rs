//! The target of a request, as `new URL(request.url, base)` reads it.

use asb_core::node_url::NodeUrl;
use url::Url;

/// The path and the query of `new URL(target, base)`. ASB routes on nothing else.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequestUrl {
    /// `url.pathname`, with its percent escapes.
    pub path: String,
    /// `[...url.searchParams]`, decoded.
    pub query: Vec<(String, String)>,
}

impl RequestUrl {
    /// `None` where `new URL` throws.
    pub fn parse(target: &str, base: &str) -> Option<Self> {
        let found = NodeUrl::parse(target, Some(&Url::parse(base).ok()?))?;
        Some(Self {
            path: found.text(found.url.path()),
            query: found.url.query_pairs().map(|(name, value)| (name.into(), value.into())).collect(),
        })
    }

    /// `url.searchParams.get(name)`
    pub fn get(&self, name: &str) -> Option<&str> {
        self.query.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str())
    }

    /// `url.searchParams.getAll(name)`
    pub fn get_all<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        self.query.iter().filter(move |(key, _)| key == name).map(|(_, value)| value.as_str())
    }
}
