//! The colors of the board window for the phone (`palette.json`).

use std::cell::RefCell;
use std::io;
use std::rc::Rc;

use asb_core::js::{self, Lossless};
use asb_core::local_http::exact_keys;
use asb_core::machine_group::has_fields;
use asb_core::process::error_code;
use asb_core::runtime_text::read_text;
use serde_json::{Value, json};
use tokio::sync::Mutex;
use tokio::task::spawn_blocking;

use crate::snapshot::Invalidation;
use crate::state_file::{replace_state_file, temporary_of};

use super::Inner;
use super::routes::{Answer, Exchange, status_of};

const KEYS: [&str; 7] = ["background", "text", "accent", "muted", "divider", "success", "warning"];
const WARNING: &str =
    "ASB could not read its saved palette. The phone gets the palette at the next window theme apply.";

/// A checked palette with colors in lower case, in a fixed order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Palette {
    pub accent: String,
    /// Its JSON.
    pub text: Rc<str>,
}

/// `colors` has one key with the names of more colors in it: 1.26.0 throws there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BrokenColors;

impl Palette {
    /// `None` for a value that is not exactly a palette.
    fn read(value: &Lossless) -> Result<Option<Self>, BrokenColors> {
        let is_color = |value: &Value| {
            let digits = value.as_str().and_then(|text| text.strip_prefix('#'));
            digits.is_some_and(|digits| digits.len() == 6 && digits.bytes().all(|byte| byte.is_ascii_hexdigit()))
        };
        let Some(colors) = value.get("colors") else { return Ok(None) };
        if !has_fields(value, &["mode", "colors"]) || !has_fields(colors, &KEYS) {
            return Ok(None);
        }
        let (mode, colors) = (value.get("mode").map(Lossless::to_value).unwrap_or_default(), colors.to_value());
        let has_colors = colors.as_object().is_some_and(|colors| colors.values().all(is_color));
        if !matches!(mode.as_str(), Some("gnome" | "custom")) || !has_colors {
            return Ok(None);
        }
        if !exact_keys(&colors, &KEYS, &[]) {
            return Err(BrokenColors);
        }
        let color = |key: &str| colors[key].as_str().unwrap_or_default().to_ascii_lowercase();
        let ordered: serde_json::Map<String, Value> =
            KEYS.iter().map(|key| ((*key).to_owned(), color(key).into())).collect();
        let text = js::stringify(&json!({ "mode": mode, "colors": ordered }));
        Ok(Some(Self { accent: color("accent"), text: text.into() }))
    }
}

pub(super) struct PaletteStore {
    file: String,
    palette: RefCell<Option<Palette>>,
    /// The saves run one at a time.
    turn: Mutex<()>,
}

impl PaletteStore {
    pub fn read(file: &str, log: &dyn Fn(&str)) -> Self {
        let palette = match file {
            "" => None,
            _ => match read_text(file) {
                Err(error) if error_code(&error) == "ENOENT" => None,
                text => {
                    let value = text.ok().and_then(|text| js::parse_lossless(&text).ok());
                    let palette = value.and_then(|value| Palette::read(&value).ok().flatten());
                    if palette.is_none() {
                        log(WARNING);
                    }
                    palette
                }
            },
        };
        Self { file: file.to_owned(), palette: palette.into(), turn: Mutex::default() }
    }

    /// Empty for no palette.
    pub fn accent(&self) -> String {
        self.palette.borrow().as_ref().map(|palette| palette.accent.clone()).unwrap_or_default()
    }

    /// The JSON of the palette or `null`.
    pub fn json(&self) -> Rc<str> {
        self.palette.borrow().as_ref().map_or_else(|| "null".into(), |palette| palette.text.clone())
    }

    /// `false` for the same palette. The value in memory changes only after the file has the new one.
    async fn save(&self, palette: Palette) -> io::Result<bool> {
        let _turn = self.turn.lock().await;
        if self.palette.borrow().as_ref() == Some(&palette) {
            return Ok(false);
        }
        if !self.file.is_empty() {
            let (file, content) = (self.file.clone(), palette.text.to_string());
            let write = move || replace_state_file(&file, &temporary_of(&file), content.as_bytes(), || Ok(()));
            spawn_blocking(write).await.map_err(io::Error::other)??;
        }
        self.palette.replace(Some(palette));
        Ok(true)
    }
}

impl Inner {
    /// Local programs can forge Host and Origin; only the ASB window holds the launcher's token.
    pub(super) async fn palette(&self, exchange: &mut Exchange) -> Answer {
        const INVALID: &str = "Invalid ASB palette.";
        const FAILED: &str = "Cannot save the ASB palette.";
        if !self.is_token_allowed(&exchange.request) {
            return Answer::error(403, "Use the palette route from the ASB window.");
        }
        let body = match exchange.body().await {
            Ok(body) => body,
            Err(error) => {
                let status = status_of(&error);
                return Answer::error(status, if status == 400 { INVALID } else { FAILED });
            }
        };
        let palette = match Palette::read(&body) {
            Ok(Some(palette)) => palette,
            Ok(None) => return Answer::error(400, INVALID),
            Err(BrokenColors) => return Answer::error(500, FAILED),
        };
        let Ok(is_changed) = self.palette.save(palette).await else { return Answer::error(500, FAILED) };
        if is_changed {
            self.snapshot.invalidate("asb-palette", Invalidation::IN_PLACE);
        }
        Answer::json(200, &json!({ "changed": is_changed }))
    }
}
