//! The files of the board in the ASB config folder: `theme.json`, `layout.json`, and `activity-windows.json`.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, ErrorKind, Read as _, Write};
use std::path::{Component, Path, PathBuf};

use asb_core::platform::Platform;
use asb_core::process::{error_code, random_hex};
use asb_core::runtime_text::SystemError;
use asb_core::safe_file::TemporaryFile;
use serde_json::{Map, Value, json};

use super::cards::copy::validate_copy_kind;
use super::cards::times::{validate_drawer_for, validate_mute_for};
use super::cards::{CARD_LIMITS, DEFAULT_CARD_LIMIT, DEFAULT_COLUMN_WIDTH};
use super::colors::{ThemeColors, validate_theme};
use super::pets::validate_pet;
use super::py;
use super::zoom::{DEFAULT_ZOOM, validate_zoom};

/// The file names in `config_dir`
pub const THEME_FILE: &str = "theme.json";
pub const LAYOUT_FILE: &str = "layout.json";
pub const WINDOW_SIZES_FILE: &str = "activity-windows.json";

/// The error of a file of the board, with the text that Python has for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LayoutError {
    /// The content is not valid, or the values of a save are not (`ValueError`). This is also JSON that is nested too deep (D-38): the baseline
    /// does not catch its `RecursionError`.
    Invalid(String),
    /// The system cannot read or write the file (`OSError`).
    System(String),
    /// The last line of an error of a pets file that the baseline does not catch.
    Uncaught(String),
}

impl From<String> for LayoutError {
    fn from(reason: String) -> Self {
        Self::Invalid(reason)
    }
}

impl LayoutError {
    /// `str(error)` of an `OSError` with the path in its text.
    pub fn of_file(error: &io::Error, path: &Path) -> Self {
        Self::System(format!("{}: {}", system_text(error), path_repr(path)))
    }
}

impl fmt::Display for LayoutError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (Self::Invalid(text) | Self::System(text) | Self::Uncaught(text)) = self;
        formatter.write_str(text)
    }
}

impl std::error::Error for LayoutError {}

/// `repr(str(path))`: a byte that is not UTF-8 is a lone surrogate in Python, for example `\udcff`.
// shortcut: a lone surrogate in a Windows path shows as U+FFFD, and a path in a Linux locale that is not UTF-8 shows as UTF-8 (D-53).
fn path_repr(path: &Path) -> String {
    if cfg!(windows) {
        return py::repr_text(&path.to_string_lossy());
    }
    // Each U+FFFD of the text, and what stands for it in the result
    let (mut text, mut marks) = (String::new(), Vec::new());
    for chunk in path.as_os_str().as_encoded_bytes().utf8_chunks() {
        text.push_str(chunk.valid());
        marks.extend(chunk.valid().matches('\u{fffd}').map(str::to_owned));
        for byte in chunk.invalid() {
            text.push('\u{fffd}');
            marks.push(format!("\\udc{byte:02x}"));
        }
    }
    let mut marks = marks.into_iter();
    let shown = |char| if char == '\u{fffd}' { marks.next().unwrap_or_default() } else { String::from(char) };
    py::repr_text(&text).chars().map(shown).collect()
}

/// The number of the system, also of an error of `asb_core`, which has the text of Node.js.
pub(super) fn system_number(error: &io::Error) -> Option<i32> {
    let inner = error.get_ref().and_then(|inner| inner.downcast_ref::<SystemError>());
    error.raw_os_error().or_else(|| inner?.errno)
}

/// `[Errno 13] Permission denied`, with the words of the C library. They are in the language of the user only after `gtk::init` or another
/// `setlocale`.
fn system_text(error: &io::Error) -> String {
    let Some(number) = system_number(error) else { return error.to_string() };
    format!("[{} {number}] {}", if cfg!(windows) { "WinError" } else { "Errno" }, py::locale::strerror(number))
}

/// The error of an open. On Windows, Python opens a file through the C library, which has its own numbers and words.
fn open_error(error: &io::Error, path: &Path) -> LayoutError {
    LayoutError::System(format!("{}: {}", file_text(error), path_repr(path)))
}

fn file_text(error: &io::Error) -> String {
    match system_number(error) {
        Some(2 | 3) if cfg!(windows) => "[Errno 2] No such file or directory".into(),
        Some(5 | 19..=36) if cfg!(windows) => "[Errno 13] Permission denied".into(),
        Some(_) if cfg!(windows) => "[Errno 22] Invalid argument".into(),
        _ => system_text(error),
    }
}

/// The bytes of a file. An open or a read that fails has the text of Python: the path is only in the error of the open, which Python refuses for a
/// folder.
pub(super) fn read_file(path: &Path) -> Result<Vec<u8>, LayoutError> {
    let mut file = File::open(path).map_err(|error| open_error(&error, path))?;
    let mut bytes = Vec::new();
    match file.read_to_end(&mut bytes) {
        Ok(_) => Ok(bytes),
        Err(error) if error.kind() == ErrorKind::IsADirectory => Err(open_error(&error, path)),
        Err(error) => Err(LayoutError::System(file_text(&error))),
    }
}

/// `json.loads(Path(path).read_text())`, in the form of `py::json_loads_lossless`. That one refuses a value with 1,000 levels, which has the
/// form of `py::json_loads` here.
fn read_json(path: &Path) -> Result<Value, LayoutError> {
    let value = py::read_text(&read_file(path)?)
        .and_then(|text| py::json_loads_lossless(&text).or_else(|_| py::json_loads(&text)));
    value.map_err(LayoutError::Invalid)
}

/// `Path(path).exists()`; an empty path is no file.
fn exists(path: &Path) -> Result<bool, LayoutError> {
    if path.as_os_str().is_empty() {
        return Ok(false);
    }
    match fs::metadata(path) {
        Ok(_) => Ok(true),
        // The codes for which Python says that there is no such file. On Windows these are also a drive with no disk (21), a bad name (123),
        // and a link that ends in itself (1921).
        Err(error) if matches!(error_code(&error).as_str(), "ENOENT" | "ENOTDIR" | "EBADF" | "ELOOP") => Ok(false),
        Err(error) if cfg!(windows) && matches!(error.raw_os_error(), Some(21 | 123 | 1921)) => Ok(false),
        // A name with a NUL
        Err(error) if error.raw_os_error().is_none() => Ok(false),
        Err(error) => Err(LayoutError::of_file(&error, path)),
    }
}

/// The number of an `int`, a `float`, or a `bool`: `true` counts as 1.
pub(super) fn number(value: &Value) -> Option<f64> {
    value.as_bool().map(f64::from).or_else(|| py::float_of(value))
}

/// `value == wanted`: `1.0` and `true` are equal to 1.
pub(super) fn equals(value: &Value, wanted: usize) -> bool {
    number(value) == Some(wanted as f64)
}

/// The ASB config folder (configDir in src/platform-paths.mjs); on Linux a relative XDG_CONFIG_HOME stays as it is.
///
/// Give it `std::env::var_os`, and as `home` the value of `HOME`, also an empty one; only without `HOME` the folder of the account. Not
/// `std::env::home_dir`, which takes an empty `HOME` for a missing one. `current_env` and `home_dir` of `asb_core` change a folder name that is not UTF-8.
pub fn config_dir(env: impl Fn(&str) -> Option<OsString>, platform: Platform, home: &Path) -> PathBuf {
    if platform.is_windows() {
        let app_data = env("APPDATA").unwrap_or_default();
        let (base, names) = if is_windows_absolute(&app_data.to_string_lossy()) {
            (Path::new(&app_data), &["asb"][..])
        } else {
            (home, &["AppData", "Roaming", "asb"][..])
        };
        // A lone surrogate has no text.
        let Some(base) = base.to_str() else { return names.iter().fold(base.into(), |folder, name| folder.join(name)) };
        // `ntpath.join`
        let child = |folder: String, name: &&str| {
            let folder = folder.replace('/', "\\");
            let is_drive = folder.ends_with(':') && drive_length(&folder) == folder.len();
            let has_end = folder.is_empty() || folder.ends_with('\\') || is_drive;
            format!("{folder}{}{name}", if has_end { "" } else { "\\" })
        };
        return windows_path_text(&names.iter().fold(base.into(), child)).into();
    }
    // `Path.home()` of an empty HOME, or of one with only slashes, is `/`. A path keeps its `..`, because a link before it can lead to
    // another folder.
    let is_root = home.as_os_str().as_encoded_bytes().iter().all(|byte| *byte == b'/');
    let home = if is_root { Path::new("/") } else { home };
    let xdg = env("XDG_CONFIG_HOME").filter(|folder| !folder.is_empty());
    let path = xdg.map_or_else(|| home.join(".config"), PathBuf::from).join("asb");
    with_two_slashes_of(&path, path.components().filter(|part| *part != Component::CurDir).collect())
}

/// The path, with two slashes at its start if the source has exactly two: Python keeps them.
fn with_two_slashes_of(source: &Path, path: PathBuf) -> PathBuf {
    let source = source.as_os_str().as_encoded_bytes();
    if cfg!(windows) || !source.starts_with(b"//") || source.starts_with(b"///") {
        return path;
    }
    let mut text = OsString::from("/");
    text.push(path);
    text.into()
}

/// `str(PosixPath(path))`: no empty parts and no `.` parts. Two slashes at the start stay.
pub(super) fn posix_path_text(path: &str) -> String {
    let root = match path.len() - path.trim_start_matches('/').len() {
        0 => "",
        2 => "//",
        _ => "/",
    };
    let parts: Vec<&str> = path.split('/').filter(|part| !matches!(*part, "" | ".")).collect();
    if parts.is_empty() && root.is_empty() { ".".into() } else { format!("{root}{}", parts.join("/")) }
}

/// `str(PureWindowsPath(path))`. A drive stays as it is, and also a `..`, because a link before it can lead to another folder.
pub(super) fn windows_path_text(path: &str) -> String {
    let path = path.replace('/', "\\");
    let (drive, rest) = path.split_at(drive_length(&path));
    // `\\server\share`, but not `\\.\device`, has a root.
    let is_share = drive.starts_with('\\')
        && !drive.ends_with('\\')
        && match drive.split('\\').collect::<Vec<_>>()[..] {
            [_, _, server, _] => !matches!(server, "" | "?" | "." | "?."),
            [_, _, _, _, _, _] => true,
            _ => false,
        };
    let root = if rest.starts_with('\\') || is_share { "\\" } else { "" };
    let parts: Vec<&str> = rest.split('\\').filter(|part| !matches!(*part, "" | ".")).collect();
    match parts.first() {
        None if drive.is_empty() && root.is_empty() => ".".into(),
        // Without the point, this name of a file would be a drive.
        Some(first) if drive.is_empty() && root.is_empty() && drive_length(first) > 0 => {
            format!(".\\{}", parts.join("\\"))
        }
        _ => format!("{drive}{root}{}", parts.join("\\")),
    }
}

/// The bytes of the drive in a path that has only backslashes (`ntpath.splitdrive`): one character and `:`, or `\\server\share`.
fn drive_length(path: &str) -> usize {
    if path.starts_with("\\\\") {
        let is_unc = path.get(..8).is_some_and(|start| start.eq_ignore_ascii_case("\\\\?\\UNC\\"));
        let after_server = path.match_indices('\\').filter(|(at, _)| *at >= if is_unc { 8 } else { 2 }).nth(1);
        return after_server.map_or(path.len(), |(at, _)| at);
    }
    let mut chars = path.char_indices();
    match (chars.next(), chars.next()) {
        (Some((_, first)), Some((at, ':'))) if first != '\\' => at + 1,
        _ => 0,
    }
}

/// `ntpath.isabs(path)`: two separators, or one character of any kind as the drive, and a root.
pub(super) fn is_windows_absolute(path: &str) -> bool {
    let start: Vec<char> = path.chars().take(3).map(|char| if char == '/' { '\\' } else { char }).collect();
    matches!(start[..], ['\\', '\\', ..] | [_, ':', '\\'])
}

/// The custom colors, or `None` for the GNOME colors.
pub fn read_theme(path: &Path) -> Result<Option<ThemeColors>, LayoutError> {
    if !exists(path)? {
        return Ok(None);
    }
    let value = read_json(path)?;
    if value.get("mode").and_then(Value::as_str) != Some("custom") {
        return Err(LayoutError::Invalid("The saved ASB theme is not valid. Reset it to GNOME.".into()));
    }
    validate_theme(value.get("colors").unwrap_or(&Value::Null)).map(Some).map_err(LayoutError::Invalid)
}

/// `os.path.abspath(folder)`
fn absolute_folder(folder: &Path) -> io::Result<PathBuf> {
    let folder = std::path::absolute(folder)?;
    let mut result = PathBuf::new();
    for part in folder.components() {
        if part == Component::ParentDir {
            result.pop();
        } else {
            result.push(part);
        }
    }
    Ok(with_two_slashes_of(&folder, result))
}

/// Saves the value (in the form of `py::json_loads_lossless`) in one step, or deletes the file when there is no value. An empty path does
/// nothing.
pub fn write_config(path: &Path, value: Option<&Value>) -> Result<(), LayoutError> {
    if path.as_os_str().is_empty() {
        return Ok(());
    }
    let Some(value) = value else {
        return match fs::remove_file(path) {
            Err(error) if error.kind() != ErrorKind::NotFound => Err(LayoutError::of_file(&error, path)),
            _ => Ok(()),
        };
    };
    let folder = path.parent().filter(|folder| !folder.as_os_str().is_empty()).unwrap_or(Path::new("."));
    make_folder(folder, true)?;
    // Python makes the temporary file in the absolute folder, so an error of a relative path also names that folder.
    let folder = absolute_folder(folder).map_err(|error| LayoutError::System(system_text(&error)))?;
    let name = folder.join(format!(".asb-{}", random_hex(4)));
    let mut is_open = false;
    let temporary = TemporaryFile::create(&name, 0o600, |file| {
        is_open = true;
        file.write_all(py::json_dumps_lossless(value).as_bytes())
    });
    let temporary = temporary.map_err(|error| {
        // An error of the write has no path in Python.
        if is_open { LayoutError::System(system_text(&error)) } else { open_error(&error, &name) }
    })?;
    temporary.rename_to(path).map_err(|error| {
        LayoutError::System(format!("{}: {} -> {}", system_text(&error), path_repr(&name), path_repr(path)))
    })
}

/// `folder.mkdir(parents=True, exist_ok=True, mode=0o700)`: only the last folder is private, and one that is there keeps its mode.
#[cfg_attr(not(unix), allow(unused_variables))]
fn make_folder(folder: &Path, is_private: bool) -> Result<(), LayoutError> {
    let builder = fs::DirBuilder::new();
    #[cfg(unix)]
    let builder = {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = builder;
        builder.mode(if is_private { 0o700 } else { 0o777 });
        builder
    };
    let mut result = builder.create(folder);
    if let Err(error) = &result
        && error.kind() == ErrorKind::NotFound
        && let Some(parent) = folder.parent().filter(|parent| !parent.as_os_str().is_empty())
    {
        make_folder(parent, false)?;
        result = builder.create(folder);
    }
    match result {
        Err(error) if !folder.is_dir() => Err(LayoutError::of_file(&error, folder)),
        _ => Ok(()),
    }
}

/// Saves the custom colors, or goes back to the GNOME colors.
pub fn write_theme(path: &Path, colors: Option<&ThemeColors>) -> Result<(), LayoutError> {
    let Some(colors) = colors else { return write_config(path, None) };
    let colors = validate_theme(&colors.to_map().into()).map_err(LayoutError::Invalid)?;
    write_config(path, Some(&json!({ "mode": "custom", "colors": colors.to_map() })))
}

pub fn validate_column_width(value: &Value) -> Result<i32, String> {
    let width = py::float_of(value).filter(|width| py::is_int(value) && (160.0..=600.0).contains(width));
    width.map(|width| width as i32).ok_or_else(|| "Column width must be a whole number from 160 to 600 pixels.".into())
}

pub fn validate_card_limit(value: &Value) -> Result<usize, String> {
    let limit =
        CARD_LIMITS.into_iter().map(|(limit, _)| limit).find(|limit| py::is_int(value) && equals(value, *limit));
    limit.ok_or_else(|| "Cards on the board must be 50, 100, 200, 500, or All.".into())
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BoardView {
    #[default]
    Compact,
    Comfortable,
}

impl BoardView {
    pub fn name(self) -> &'static str {
        match self {
            Self::Compact => "compact",
            Self::Comfortable => "comfortable",
        }
    }
}

fn validate_view(value: &Value) -> Result<BoardView, String> {
    let view =
        [BoardView::Compact, BoardView::Comfortable].into_iter().find(|view| value.as_str() == Some(view.name()));
    view.ok_or_else(|| "Choose Compact or Comfortable view.".into())
}

/// The machine IDs of the folded Filters popover sections ("" is this machine): at most 64 strings of at most 64 characters.
fn valid_folded_machines<'a>(machines: impl ExactSizeIterator<Item = Option<&'a str>>) -> Option<Vec<String>> {
    if machines.len() > 64 {
        return None;
    }
    let machine =
        |machine: Option<&str>| machine.filter(|machine| py::code_points(machine).len() <= 64).map(str::to_owned);
    machines.map(machine).collect()
}

/// The options of the board in `layout.json`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoardLayout {
    pub column_width: i32,
    pub view: BoardView,
    /// 0 shows all cards.
    pub card_limit: usize,
    /// One of `COPY_KINDS`
    pub copy_kind: &'static str,
    /// One of `PETS`
    pub pet: &'static str,
    /// One of `MUTE_CHOICES`
    pub mute_for: &'static str,
    /// One of `DRAWER_CHOICES`
    pub drawer_for: &'static str,
    pub zoom: i32,
    pub background_counts: bool,
    pub sounds: bool,
    /// In the form of `py::json_loads_lossless`, because ASB writes them again.
    pub folded_machines: Vec<String>,
}

impl Default for BoardLayout {
    fn default() -> Self {
        Self {
            column_width: DEFAULT_COLUMN_WIDTH,
            view: BoardView::Compact,
            card_limit: DEFAULT_CARD_LIMIT,
            copy_kind: "absolute",
            pet: "off",
            mute_for: "30m",
            drawer_for: "always",
            zoom: DEFAULT_ZOOM,
            background_counts: false,
            sounds: true,
            folded_machines: Vec::new(),
        }
    }
}

const LAYOUT_KEYS: [&str; 13] = [
    "version",
    "columnWidth",
    "view",
    "showAppPills",
    "cardLimit",
    "copyKind",
    "pet",
    "muteFor",
    "drawerFor",
    "zoom",
    "backgroundCounts",
    "sounds",
    "foldedMachines",
];

pub fn read_layout(path: &Path) -> Result<BoardLayout, LayoutError> {
    if !exists(path)? {
        return Ok(BoardLayout::default());
    }
    parse_layout(&read_json(path)?).map_err(LayoutError::Invalid)
}

fn parse_layout(value: &Value) -> Result<BoardLayout, String> {
    let layout = value.as_object().filter(|layout| {
        layout.keys().all(|key| LAYOUT_KEYS.contains(&key.as_str()))
            && layout.contains_key("columnWidth")
            && layout.get("version").is_some_and(|version| equals(version, 1))
    });
    let layout = layout.ok_or("The saved layout is not valid. Reset the width.")?;
    fn option<T>(
        layout: &Map<String, Value>,
        key: &str,
        default: T,
        validate: impl Fn(&Value) -> Result<T, String>,
    ) -> Result<T, String> {
        layout.get(key).map_or(Ok(default), validate)
    }
    let view = option(layout, "view", BoardView::Compact, validate_view)?;
    let folded = layout.get("foldedMachines").and_then(Value::as_array);
    let folded = folded.and_then(|machines| valid_folded_machines(machines.iter().map(Value::as_str)));
    Ok(BoardLayout {
        column_width: validate_column_width(&layout["columnWidth"])?,
        view,
        card_limit: option(layout, "cardLimit", DEFAULT_CARD_LIMIT, validate_card_limit)?,
        copy_kind: match layout.get("copyKind").and_then(Value::as_str) {
            Some("relative" | "session-id") => "absolute",
            _ => option(layout, "copyKind", "absolute", validate_copy_kind)?,
        },
        pet: option(layout, "pet", "off", validate_pet)?,
        drawer_for: option(layout, "drawerFor", "always", validate_drawer_for)?,
        mute_for: option(layout, "muteFor", "30m", validate_mute_for)?,
        zoom: option(layout, "zoom", DEFAULT_ZOOM, validate_zoom)?,
        // Off unless saved as true; an invalid value reads as off.
        background_counts: layout.get("backgroundCounts").and_then(Value::as_bool).unwrap_or(false),
        // On unless saved as false.
        sounds: layout.get("sounds").and_then(Value::as_bool).unwrap_or(true),
        // Nothing folded unless saved; an invalid value reads as nothing folded.
        folded_machines: without_repeats(folded.unwrap_or_default()),
    })
}

fn without_repeats(machines: Vec<String>) -> Vec<String> {
    let mut seen = BTreeSet::new();
    machines.into_iter().filter(|machine| seen.insert(machine.clone())).collect()
}

/// Saves all options. To change some of the options of a file, change them in the result of `read_layout`: a file that is not valid then stays.
pub fn write_layout(path: &Path, layout: &BoardLayout) -> Result<(), LayoutError> {
    let value = layout_value(layout).map_err(LayoutError::Invalid)?;
    write_config(path, Some(&value))
}

/// Saves the options with the default column width. With all options at their defaults, there is no file.
pub fn reset_layout_width(path: &Path, layout: &BoardLayout) -> Result<(), LayoutError> {
    let layout = BoardLayout { column_width: DEFAULT_COLUMN_WIDTH, ..layout.clone() };
    if layout == BoardLayout::default() { write_config(path, None) } else { write_layout(path, &layout) }
}

/// The content of the file. An option with its default value is not in it.
fn layout_value(layout: &BoardLayout) -> Result<Value, String> {
    let default = BoardLayout::default();
    let card_limit = validate_card_limit(&layout.card_limit.into())?;
    let copy_kind = validate_copy_kind(&layout.copy_kind.into())?;
    let pet = validate_pet(&layout.pet.into())?;
    let drawer_for = validate_drawer_for(&layout.drawer_for.into())?;
    let mute_for = validate_mute_for(&layout.mute_for.into())?;
    let zoom = validate_zoom(&layout.zoom.into())?;
    let mut folded: Vec<&str> = layout.folded_machines.iter().map(String::as_str).collect();
    folded.sort_by_cached_key(|machine| py::code_points(machine));
    folded.dedup();
    let folded = valid_folded_machines(folded.into_iter().map(Some)).ok_or("Cannot save the folded machines.")?;
    let mut value = Map::new();
    let mut add = |key: &str, option: Value, is_saved: bool| {
        if is_saved {
            value.insert(key.into(), option);
        }
    };
    add("version", 1.into(), true);
    add("columnWidth", validate_column_width(&layout.column_width.into())?.into(), true);
    add("view", layout.view.name().into(), layout.view != default.view);
    add("cardLimit", card_limit.into(), card_limit != default.card_limit);
    add("copyKind", copy_kind.into(), true);
    add("pet", pet.into(), pet != default.pet);
    add("drawerFor", drawer_for.into(), drawer_for != default.drawer_for);
    add("muteFor", mute_for.into(), mute_for != default.mute_for);
    add("zoom", zoom.into(), zoom != default.zoom);
    add("backgroundCounts", true.into(), layout.background_counts);
    add("sounds", false.into(), !layout.sounds);
    add("foldedMachines", folded.clone().into(), !folded.is_empty());
    Ok(value.into())
}

/// The kinds of windows in `activity-windows.json`
pub const ACTIVITY_SIZE_KINDS: [&str; 2] = ["messages", "usage"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowSize {
    pub width: i32,
    pub height: i32,
    pub is_maximized: bool,
}

impl WindowSize {
    fn is_valid(self) -> bool {
        [self.width, self.height].iter().all(|size| (360..=16384).contains(size))
    }

    fn of(entry: &Value) -> Option<Self> {
        let size = |key: &str| {
            let value = entry.get(key).filter(|value| py::is_int(value))?;
            // A larger number is not valid either.
            py::float_of(value).map(|size| size as i32)
        };
        let size =
            Self { width: size("width")?, height: size("height")?, is_maximized: entry.get("maximized")?.as_bool()? };
        size.is_valid().then_some(size)
    }
}

/// The saved size of each kind of window, in the order of the file.
pub type WindowSizes = Vec<(&'static str, WindowSize)>;

/// The saved Messages and Usage window sizes; a missing, broken, or invalid file or kind gives none.
pub fn read_window_sizes(path: &Path) -> WindowSizes {
    let value = read_json(path).ok().filter(|value| value.get("version").is_some_and(|version| equals(version, 1)));
    let size = |kind: &'static str| Some((kind, value.as_ref()?.get(kind).and_then(WindowSize::of)?));
    ACTIVITY_SIZE_KINDS.into_iter().filter_map(size).collect()
}

/// Save one window size next to layout.json; layout.json keeps its keys, because older ASB versions reject unknown keys there.
pub fn write_window_size(path: &Path, kind: &str, size: WindowSize) -> Result<(), LayoutError> {
    let Some(kind) = ACTIVITY_SIZE_KINDS.into_iter().find(|known| *known == kind && size.is_valid()) else {
        return Ok(());
    };
    let mut sizes = read_window_sizes(path);
    match sizes.iter_mut().find(|(known, _)| *known == kind) {
        Some((_, saved)) => *saved = size,
        None => sizes.push((kind, size)),
    }
    let mut value = Map::from_iter([("version".to_owned(), Value::from(1))]);
    value.extend(sizes.into_iter().map(|(kind, size)| {
        let WindowSize { width, height, is_maximized } = size;
        (kind.to_owned(), json!({ "width": width, "height": height, "maximized": is_maximized }))
    }));
    write_config(path, Some(&value.into()))
}
