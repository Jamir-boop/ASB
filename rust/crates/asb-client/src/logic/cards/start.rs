//! The timing line of the first frame with cards, and the PATH and the sounds of the board on Windows.

use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use asb_core::platform::Platform;

/// The process start in ns since the start of the system, from `/proc/self/stat`. An `i64` ends at 1,067 days of 100 ticks per second here.
fn process_start_ns(stat: &str, ticks_per_second: i64) -> Option<i128> {
    let (_, fields) = stat.rsplit_once(')')?;
    let ticks: i128 = fields.split_ascii_whitespace().nth(19)?.parse().ok()?;
    ticks.checked_mul(1_000_000_000)?.checked_div(ticks_per_second.into())
}

/// The clocks of the timing line
#[derive(Clone, Copy, Debug, Default)]
pub struct StartClocks<'a> {
    /// `/proc/self/stat`
    pub stat: Option<&'a str>,
    /// `SC_CLK_TCK`
    pub ticks_per_second: i64,
    /// `CLOCK_BOOTTIME`, which only Linux has
    pub boot_ns: Option<i64>,
    /// The time since the board started to load, for each system with no process start above
    pub board_ns: i64,
}

/// The ms from the start of the process to now.
pub fn first_cards_ms(clocks: StartClocks) -> i128 {
    let start = clocks.stat.and_then(|stat| process_start_ns(stat, clocks.ticks_per_second));
    let since_start = clocks.boot_ns.and_then(|now| i128::from(now).checked_sub(start?));
    since_start.unwrap_or(clocks.board_ns.into()).max(0) / 1_000_000
}

/// Writes the one timing line for the first frame that has cards, never an error. `board_start` is the time when the program began.
pub fn print_first_cards_time(board_start: Instant, stderr: &mut impl Write) {
    let stat = if cfg!(target_os = "linux") { std::fs::read_to_string("/proc/self/stat").ok() } else { None };
    let (ticks_per_second, boot_ns) = linux_clocks();
    let board_ns = board_start.elapsed().as_nanos() as i64;
    let ms = first_cards_ms(StartClocks { stat: stat.as_deref(), ticks_per_second, boot_ns, board_ns });
    let _ = writeln!(stderr, "ASB board: first cards {ms} ms after start");
}

/// `SC_CLK_TCK` and `CLOCK_BOOTTIME`
#[cfg(target_os = "linux")]
fn linux_clocks() -> (i64, Option<i64>) {
    let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // std has no such calls. They only read a number of the system, and the second one writes it into `time`.
    #[allow(unsafe_code)]
    let (ticks, result) =
        unsafe { (libc::sysconf(libc::_SC_CLK_TCK), libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut time)) };
    (ticks, (result == 0).then(|| time.tv_sec * 1_000_000_000 + time.tv_nsec))
}

#[cfg(not(target_os = "linux"))]
fn linux_clocks() -> (i64, Option<i64>) {
    (0, None)
}

/// Add the first-cards frame callback once for the process. False when it is not added.
/// One board start has one timing line: a second board window in the same process adds no callback.
pub fn add_first_cards_watch(add_callback: impl FnOnce()) -> bool {
    static IS_ADDED: AtomicBool = AtomicBool::new(false);
    let is_first = !IS_ADDED.swap(true, Ordering::Relaxed);
    if is_first {
        add_callback();
    }
    is_first
}

/// The PATH of before `asb_core::linux_system::with_library_folder`, which put `folder` first. `None` when another folder is the first one.
pub fn path_without_library_folder<'a>(path: &'a str, folder: &str) -> Option<&'a str> {
    let (first, rest) = path.split_once(';').unwrap_or((path, ""));
    let is_folder = first.replace('/', "\\").trim_end_matches('\\').eq_ignore_ascii_case(folder);
    (is_folder && !folder.is_empty()).then_some(rest)
}

/// The values of SOUND_FILES in src/asb-sounds.mjs: on Windows the service engine sends each sound for the board to play.
pub const BOARD_SOUND_FILES: [&str; 4] =
    ["opencode_staplebops_01.wav", "opencode_staplebops_02.wav", "opencode_nope_03.wav", "opencode_staplebops_04.wav"];

/// `SND_FILENAME | SND_ASYNC | SND_NODEFAULT`: the call does not wait, and a missing file gives no beep.
const SOUND_FLAGS: u32 = 0x2_0003;

/// Plays an engine sound on Windows; the Linux engine plays its own sounds. `play` is `play_windows_sound`, and `package` the folder of the
/// program. Only the first error of the process goes to `stderr`.
pub fn play_board_sound(
    file: &str,
    package: &Path,
    platform: Platform,
    play: impl FnOnce(&Path, u32) -> Result<(), String>,
    stderr: &mut impl Write,
) {
    static ERROR_SHOWN: AtomicBool = AtomicBool::new(false);
    if !platform.is_windows() {
        return;
    }
    if let Err(error) = play(&package.join("assets").join("sounds").join(file), SOUND_FLAGS)
        && !ERROR_SHOWN.swap(true, Ordering::Relaxed)
    {
        let _ = writeln!(stderr, "ASB cannot play a sound: {error}");
    }
}

/// `winsound.PlaySound(path, flags)`
#[cfg(windows)]
pub fn play_windows_sound(path: &Path, flags: u32) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "winmm")]
    #[allow(unsafe_code)]
    unsafe extern "system" {
        fn PlaySoundW(sound: *const u16, module: *mut std::ffi::c_void, flags: u32) -> i32;
    }
    let path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // No used crate has this call. The path ends with a NUL, and Windows copies it before the call returns.
    #[allow(unsafe_code)]
    let is_playing = unsafe { PlaySoundW(path.as_ptr(), std::ptr::null_mut(), flags) } != 0;
    if is_playing { Ok(()) } else { Err("Failed to play sound".into()) }
}
