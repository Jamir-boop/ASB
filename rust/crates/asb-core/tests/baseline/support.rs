//! Shared parts of the tests. All data is made up, and each test has its own temporary folder.

use std::path::Path;
use std::sync::Mutex;

use asb_core::platform::Env;
use asb_core::process::{RunError, RunOptions, RunOutput};

pub fn env(values: &[(&str, &str)]) -> Env {
    values.iter().map(|(name, value)| ((*name).to_owned(), (*value).to_owned())).collect()
}

/// `folder/part` as a text path with the separator of this system.
pub fn at(folder: impl AsRef<Path>, part: &str) -> String {
    asb_core::path::join(&[folder.as_ref().to_str().unwrap(), part])
}

/// Opens a file or folder so its times can be changed on both Unix and Windows.
fn open_for_times(path: &Path) -> std::io::Result<std::fs::File> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        const FILE_WRITE_ATTRIBUTES: u32 = 0x0100;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        std::fs::OpenOptions::new()
            .access_mode(FILE_WRITE_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)
    }
    #[cfg(not(windows))]
    {
        std::fs::File::open(path)
    }
}

/// Sets the modification time of a file or folder on both Unix and Windows.
pub fn set_modified(path: impl AsRef<Path>, time: std::time::SystemTime) -> std::io::Result<()> {
    open_for_times(path.as_ref())?.set_modified(time)
}

/// `SystemTime` for a non-negative timestamp in milliseconds, keeping sub-millisecond parts exact for 100 ns Windows times.
#[allow(dead_code)]
pub fn time_from_ms(at_ms: f64) -> std::time::SystemTime {
    let whole_ms = at_ms.trunc() as u64;
    let sub_ns = ((at_ms - at_ms.trunc()) * 1_000_000.0).round() as u32;
    std::time::UNIX_EPOCH + std::time::Duration::new(whole_ms / 1000, (whole_ms % 1000) as u32 * 1_000_000 + sub_ns)
}

/// A temporary folder with a short path that has no link: for a socket path, whose limit is 107 bytes, and for a text that has the path. `TMPDIR` can be
/// long or a link.
#[cfg(unix)]
pub fn short_folder() -> tempfile::TempDir {
    tempfile::tempdir_in(Path::new("/tmp").canonicalize().unwrap()).unwrap()
}

/// The same name on Windows, where only the tests of the engine use it.
#[cfg(not(unix))]
#[allow(dead_code)]
pub fn short_folder() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

/// The sorted names in a folder.
#[cfg(unix)]
pub fn names(folder: impl AsRef<Path>) -> Vec<String> {
    asb_core::folder::read_dir_sorted(folder).unwrap()
}

/// `in_own_process` where the process is root in its own namespace, after the shell commands of `setup`: for another `/etc/localtime` or account
/// record. A system that does not allow this has no such test.
#[cfg(target_os = "linux")]
pub fn in_own_namespace(test: &str, setup: &str, variables: &[(&str, &str)]) -> Option<()> {
    if std::env::var_os(MARK).is_some() {
        return Some(());
    }
    let mut command = std::process::Command::new("unshare");
    command.args(["--user", "--map-root-user", "--mount", "sh", "-c", &format!("{setup} && exec \"$0\" \"$@\"")]);
    command.arg(std::env::current_exe().unwrap()).args(["--exact", test, "--nocapture"]);
    let output = output_of(command.envs(variables.iter().copied()).env(MARK, "1")).ok()?;
    let text = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    if !text.contains("running 1 test") {
        println!("skipped: {text}");
        return None;
    }
    assert!(output.status.success() && text.contains("1 passed"), "{variables:?}\n{text}");
    None
}

/// `Command::output` with the start of ASB: a start by std could hold a file of another test.
pub fn output_of(command: &mut std::process::Command) -> std::io::Result<std::process::Output> {
    use std::process::Stdio;
    let command = command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    asb_core::process::start(command)?.wait_with_output()
}

const MARK: &str = "ASB_TEST_OWN_PROCESS";

/// For a test of something that a process has only once (its environment): `None` is the start of the test, and it runs the test again in a new
/// process with these variables. There, the result is `Some`.
pub fn in_own_process(test: &str, variables: &[(&str, &str)]) -> Option<()> {
    if std::env::var_os(MARK).is_some() {
        return Some(());
    }
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command.args(["--exact", test, "--nocapture"]).envs(variables.iter().copied()).env(MARK, "1");
    let output = output_of(&mut command).unwrap();
    let text = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    assert!(output.status.success() && text.contains("1 passed"), "{variables:?}\n{text}");
    None
}

/// For a test in its own process: a read with no end then fails, and does not take the memory of the PC.
#[cfg(target_os = "linux")]
pub fn limit_memory(bytes: u64) {
    use rustix::process::{Resource, Rlimit, setrlimit};
    setrlimit(Resource::As, Rlimit { current: Some(bytes), maximum: Some(bytes) }).unwrap();
}

/// Ignores a signal, as `nohup` does before it starts ASB.
#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
pub fn ignore_signal(signal: i32) {
    // It installs no handler.
    unsafe { libc::signal(signal, libc::SIG_IGN) };
}

/// Blocks a signal for this thread and the threads and programs that it starts.
#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
pub fn block_signal(signal: i32) {
    // The set is a local value.
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigaddset(&mut set, signal);
        assert_eq!(libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut()), 0);
    }
}

/// One call of a fake program.
#[derive(Clone, Debug, PartialEq)]
pub struct Call {
    pub program: String,
    pub args: Vec<String>,
    pub env: Option<Env>,
    pub timeout_ms: Option<u128>,
    pub max_buffer: usize,
    pub windows_hide: bool,
}

/// A fake `execFile` that keeps its calls: `answer` gives the stdout of a program, or `None` when it does not start.
pub struct FakeRun<F> {
    answer: F,
    calls: Mutex<Vec<Call>>,
}

impl<F: Fn(&str) -> Option<String>> FakeRun<F> {
    pub fn new(answer: F) -> Self {
        Self { answer, calls: Mutex::default() }
    }

    pub fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }

    pub fn count(&self) -> usize {
        self.calls().len()
    }

    pub fn run(&self, program: &str, args: &[&str], options: &RunOptions) -> Result<RunOutput, RunError> {
        self.calls.lock().unwrap().push(Call {
            program: program.into(),
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
            env: options.env.cloned(),
            timeout_ms: options.timeout.map(|timeout| timeout.as_millis()),
            max_buffer: options.max_buffer,
            windows_hide: options.windows_hide,
        });
        (self.answer)(program)
            .map(|stdout| RunOutput { stdout, stderr: String::new() })
            .ok_or_else(|| RunError { code: Some("ENOENT".into()), ..RunError::default() })
    }
}

/// Runs `work` on a thread where the kernel refuses one system call with this error: for a fault that a test cannot make with files.
/// `call` is one of the names below.
#[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
pub fn with_refused_call<T: Send>(call: &str, errno: rustix::io::Errno, work: impl FnOnce() -> T + Send) -> T {
    with_call_result(call, errno.raw_os_error(), work)
}

/// `with_refused_call`, where an error number of 0 is the result 0. `SIGTERM` is a `kill` with this signal only, and `thread` the start of a thread,
/// not of a program.
#[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
#[allow(unsafe_code)]
pub fn with_call_result<T: Send>(call: &str, errno: i32, work: impl FnOnce() -> T + Send) -> T {
    use std::ffi::{c_int, c_long};

    #[repr(C)]
    struct Step {
        code: u16,
        jump_true: u8,
        jump_false: u8,
        value: u32,
    }
    #[repr(C)]
    struct Program {
        length: u16,
        steps: *const Step,
    }
    unsafe extern "C" {
        fn prctl(option: c_int, ...) -> c_int;
    }
    let numbers: &[u32] = match (call, cfg!(target_arch = "x86_64")) {
        ("access", true) => &[21, 269, 439],
        ("access", false) => &[48, 439],
        ("fsync", true) => &[74],
        ("fsync", false) => &[82],
        ("unlink", true) => &[87, 263],
        ("unlink", false) => &[35],
        ("pidfd_open", _) => &[434],
        ("close_range", _) => &[436],
        ("getuid", true) => &[102],
        ("getuid", false) => &[174],
        ("close", true) => &[3],
        ("close", false) => &[57],
        ("kill" | "SIGTERM", true) => &[62],
        ("kill" | "SIGTERM", false) => &[129],
        ("thread", true) => &[56],
        ("thread", false) => &[220],
        _ => panic!("{call}"),
    };
    let refuse = 0x0005_0000 | errno.cast_unsigned();
    let step = |code, jump_true, value| Step { code, jump_true, jump_false: 0, value };
    // Load the number of the call, compare it with each one of the list, and allow it or give the error.
    let mut steps = vec![step(0x20, 0, 0)];
    if call == "SIGTERM" {
        // The second argument, for the comparison below. Another call goes on to `allow`.
        steps.extend([step(0x15, 1, numbers[0]), step(0x06, 0, 0x7fff_0000), step(0x20, 0, 24)]);
    }
    if call == "thread" {
        // Without `clone3`, glibc calls `clone`, whose first argument has the flag CLONE_THREAD for a thread.
        const NO_CLONE3: u32 = 0x0005_0000 | 38;
        steps.extend([step(0x15, 5, 435), step(0x15, 1, numbers[0]), step(0x06, 0, 0x7fff_0000), step(0x20, 0, 16)]);
        steps.extend([step(0x45, 3, 0x0001_0000), step(0x06, 0, 0x7fff_0000), step(0x06, 0, NO_CLONE3)]);
    }
    let numbers: &[u32] = match call {
        "SIGTERM" => &[15],
        "thread" => &[],
        _ => numbers,
    };
    steps.extend(numbers.iter().enumerate().map(|(index, number)| step(0x15, (numbers.len() - index) as u8, *number)));
    steps.extend([step(0x06, 0, 0x7fff_0000), step(0x06, 0, refuse)]);
    std::thread::scope(|scope| {
        let thread = scope.spawn(move || {
            let program = Program { length: steps.len() as u16, steps: steps.as_ptr() };
            // PR_SET_NO_NEW_PRIVS, and PR_SET_SECCOMP with a filter: only for this thread. The kernel copies the program.
            let done = unsafe {
                prctl(38, 1 as c_long, 0 as c_long, 0 as c_long, 0 as c_long) == 0
                    && prctl(22, 2 as c_long, &raw const program) == 0
            };
            assert!(done, "{}", std::io::Error::last_os_error());
            work()
        });
        thread.join().unwrap()
    })
}
