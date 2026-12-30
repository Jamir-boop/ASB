//! The target of a request, as a browser reads a link.

use url::Url;

/// The path and the query of a target. ASB routes on nothing else, and the gateway forwards only what it read here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequestUrl {
    /// With its percent escapes, but with no `.` or `..` part, also not as `%2e`, and with `/` for each `\`.
    pub path: String,
    /// Decoded.
    pub query: Vec<(String, String)>,
}

impl RequestUrl {
    /// `None` for a target that is no web address. The path of another scheme can have a `\`, which the next server would read as a `/`.
    pub fn parse(target: &str, base: &str) -> Option<Self> {
        let url = Url::parse(base).ok()?.join(target).ok().filter(|url| matches!(url.scheme(), "http" | "https"))?;
        Some(Self {
            path: url.path().into(),
            query: url.query_pairs().map(|(name, value)| (name.into(), value.into())).collect(),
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
