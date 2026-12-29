//! The system that a function works for. The Windows branches take the platform, the environment, and the program runner from the
//! caller, so that their tests run on Linux.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io;
use std::sync::{OnceLock, PoisonError, RwLock};

use indexmap::IndexMap;

use crate::runtime_text::CodedError;
#[cfg(unix)]
use crate::runtime_text::SystemCall as _;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    Linux,
    MacOs,
    Windows,
}

impl Platform {
    /// `process.platform`
    pub const CURRENT: Self = if cfg!(windows) {
        Self::Windows
    } else if cfg!(target_os = "macos") {
        Self::MacOs
    } else {
        Self::Linux
    };

    /// The name that Node.js gives, which ASB writes in its files.
    pub fn name(self) -> &'static str {
        match self {
            Self::Linux => "linux",
            Self::MacOs => "darwin",
            Self::Windows => "win32",
        }
    }

    pub fn is_windows(self) -> bool {
        self == Self::Windows
    }
}

/// The program that ran the baseline code of this process.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Runtime {
    /// The engine and the commands.
    #[default]
    Node,
    /// The Bridge processes.
    Bun,
}

static RUNTIME: OnceLock<Runtime> = OnceLock::new();

/// The one that `program::start` got; Node.js without that call.
pub(crate) fn runtime() -> Runtime {
    RUNTIME.get().copied().unwrap_or_default()
}

pub(crate) fn set_runtime(runtime: Runtime) {
    let _ = RUNTIME.set(runtime);
}

/// `process.env` or a copy of it, in the order of the system.
pub type Env = IndexMap<String, String>;

/// The names that `delete_env` took away.
static DELETED: RwLock<BTreeSet<String>> = RwLock::new(BTreeSet::new());

/// `delete process.env[name]`: `current_env` and the programs of `run_command` no longer have this variable. The real environment stays,
/// because a change of it is not safe while other threads run: a program that starts in another way needs `current_env`.
pub fn delete_env(name: &str) {
    DELETED.write().unwrap_or_else(PoisonError::into_inner).insert(name.to_owned());
}

/// The variables of this process, each name once: the first value of a repeated name counts in Node.js, and the last one in Bun.
pub(crate) fn own_env() -> IndexMap<OsString, OsString> {
    let mut env = IndexMap::new();
    for (name, value) in std::env::vars_os() {
        if runtime() == Runtime::Bun || !env.contains_key(&name) {
            env.insert(name, value);
        }
    }
    let deleted = DELETED.read().unwrap_or_else(PoisonError::into_inner);
    env.retain(|name, _| name.to_str().is_none_or(|name| !deleted.contains(name)));
    env
}

/// `process.env`. A value that is not UTF-8 has replacement characters, as in Node.js.
pub fn current_env() -> Env {
    let text = |text: OsString| text.to_string_lossy().into_owned();
    let env: Env = own_env().into_iter().map(|(name, value)| (text(name), text(value))).collect();
    #[cfg(windows)]
    let env = with_any_case(env);
    env
}

/// On Windows, `process.env` finds a name in any case. So a variable with another case than ASB asks for gets a second entry with that
/// name; Windows itself joins the two again for a new program. `PATH` has its own search (`env_path`).
#[cfg(any(windows, test))]
fn with_any_case(mut env: Env) -> Env {
    /// The names that ASB reads and that are not in capital letters. Add a new one here.
    const MIXED_CASE: [&str; 3] = ["SystemRoot", "npm_config_global", "npm_lifecycle_event"];
    let wanted_name = |name: &String| match MIXED_CASE.iter().find(|wanted| wanted.eq_ignore_ascii_case(name)) {
        Some(wanted) => (*wanted).to_owned(),
        None => name.to_uppercase(),
    };
    let added: Env = env
        .iter()
        .map(|(name, value)| (wanted_name(name), value.clone()))
        .filter(|(name, _)| name != "PATH" && !env.contains_key(name))
        .collect();
    env.extend(added);
    env
}

/// `env[name] || ''`
pub fn env_text<'a>(env: &'a Env, name: &str) -> &'a str {
    env.get(name).map_or("", String::as_str)
}

/// The largest home folder that Node.js takes, in bytes: `PATH_MAX` or `MAX_PATH * 4`, with a NUL. Bun has a limit only on Windows.
const HOME_BUFFER: usize = if cfg!(windows) {
    1040
} else if cfg!(target_os = "macos") {
    1024
} else {
    4096
};

/// `os.homedir()`: the variable counts when it is set, in Node.js also when it is empty. Without it, the folder of the account. An account with no
/// folder is an error, so that ASB does not use folders below the current one.
pub fn home_dir() -> io::Result<String> {
    let variable = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" });
    let counts = |home: &OsString| !home.is_empty() || runtime() == Runtime::Node;
    let home = match variable.filter(counts) {
        Some(home) => Ok(home),
        None => account_home(),
    };
    let code = match home {
        Ok(home) if home.len() < HOME_BUFFER || (cfg!(unix) && runtime() == Runtime::Bun) => {
            return Ok(home.to_string_lossy().into_owned());
        }
        Ok(_) => "ENOBUFS".to_owned(),
        #[cfg(unix)]
        Err(error) if runtime() == Runtime::Bun => return Err(error).with_call("uv_os_homedir"),
        Err(error) => crate::process::error_code(&error),
    };
    Err(system_error("uv_os_homedir", &code))
}

/// The `ERR_SYSTEM_ERROR` of `node:os`.
fn system_error(call: &str, code: &str) -> io::Error {
    let text = crate::runtime_text::text_of(code);
    let text = format!("A system error occurred: {call} returned {code} ({text})");
    io::Error::other(CodedError::new("ERR_SYSTEM_ERROR", text))
}

/// `os.userInfo().username`: the name in the account record of the effective user.
#[cfg(unix)]
#[allow(unsafe_code)]
pub fn user_name() -> io::Result<String> {
    // As in `account_home`.
    let name = text_in_record(
        |record| record.pw_name,
        |record, buffer, found| unsafe {
            libc::getpwuid_r(libc::geteuid(), record, buffer.as_mut_ptr(), buffer.len(), found)
        },
    );
    name.map(|name| name.to_string_lossy().into_owned())
        .map_err(|error| system_error("uv_os_get_passwd", &crate::process::error_code(&error)))
}

/// The home folder in the account record of the effective user, as libuv reads it. `std::env::home_dir` takes the real user, and it refuses a record
/// that is longer than its buffer.
#[cfg(unix)]
#[allow(unsafe_code)]
fn account_home() -> io::Result<OsString> {
    // No used crate has this call. `home_in_record` gives valid addresses and the length of the buffer.
    home_in_record(|record, buffer, found| unsafe {
        libc::getpwuid_r(libc::geteuid(), record, buffer.as_mut_ptr(), buffer.len(), found)
    })
}

/// The home folder in the account record of the user with this name.
#[cfg(unix)]
#[allow(unsafe_code)]
pub fn home_of_user(name: &str) -> io::Result<OsString> {
    let name = std::ffi::CString::new(name)?;
    // As above, and the name ends with a NUL.
    home_in_record(|record, buffer, found| unsafe {
        libc::getpwnam_r(name.as_ptr(), record, buffer.as_mut_ptr(), buffer.len(), found)
    })
}

#[cfg(unix)]
fn home_in_record(
    read: impl FnMut(&mut libc::passwd, &mut [libc::c_char], &mut *mut libc::passwd) -> libc::c_int,
) -> io::Result<OsString> {
    text_in_record(|record| record.pw_dir, read)
}

/// One text of the record that `read` finds. `read` gives an error number, and it puts the texts of the record in the buffer.
#[cfg(unix)]
#[allow(unsafe_code)]
fn text_in_record(
    field: fn(&libc::passwd) -> *mut libc::c_char,
    mut read: impl FnMut(&mut libc::passwd, &mut [libc::c_char], &mut *mut libc::passwd) -> libc::c_int,
) -> io::Result<OsString> {
    use std::ffi::CStr;
    use std::os::unix::ffi::OsStrExt;

    let mut buffer = vec![0; 2000];
    loop {
        let mut found = std::ptr::null_mut();
        // All bytes of the record are zero or set by the call, its texts are in `buffer`, and both live until the copy.
        let (error, text) = unsafe {
            let mut record: libc::passwd = std::mem::zeroed();
            let error = read(&mut record, &mut buffer, &mut found);
            let text = (error == 0 && !found.is_null())
                .then(|| std::ffi::OsStr::from_bytes(CStr::from_ptr(field(&record)).to_bytes()).to_owned());
            (error, text)
        };
        match error {
            0 => return text.ok_or_else(|| io::Error::from_raw_os_error(libc::ENOENT)),
            libc::EINTR => {}
            libc::ERANGE => buffer.resize(buffer.len() * 2, 0),
            error => return Err(io::Error::from_raw_os_error(error)),
        }
    }
}

#[cfg(not(unix))]
fn account_home() -> io::Result<OsString> {
    std::env::home_dir().map(OsString::from).ok_or_else(|| io::ErrorKind::NotFound.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// No baseline test: a directory service can give a record with a long list of texts.
    #[cfg(unix)]
    #[test]
    fn a_long_account_record_gets_a_larger_buffer() {
        let mut sizes = Vec::new();
        let home = home_in_record(|record, buffer, found| {
            sizes.push(buffer.len());
            if buffer.len() < 20_000 {
                return libc::ERANGE;
            }
            for (unit, byte) in buffer.iter_mut().zip(*b"/home/x\0") {
                *unit = byte as libc::c_char;
            }
            record.pw_dir = buffer.as_mut_ptr();
            *found = record;
            0
        });
        assert_eq!(home.unwrap(), "/home/x");
        assert_eq!(sizes, [2000, 4000, 8000, 16_000, 32_000]);
        assert_eq!(home_in_record(|_, _, _| 0).unwrap_err().raw_os_error(), Some(libc::ENOENT));
    }

    /// No baseline test: Node.js on Windows finds a name of `process.env` in any case, and a copy keeps the names of the system.
    #[test]
    fn a_windows_environment_has_the_names_that_asb_asks_for() {
        let system = [
            ("Path", "p"),
            ("claude_config_dir", "c"),
            ("SYSTEMROOT", "r"),
            ("LocalAppData", "x"),
            ("LOCALAPPDATA", "l"),
        ];
        let env = with_any_case(system.iter().map(|(name, value)| ((*name).into(), (*value).into())).collect());
        for (name, value) in [("CLAUDE_CONFIG_DIR", "c"), ("SystemRoot", "r"), ("LOCALAPPDATA", "l"), ("PATH", "")] {
            assert_eq!(env_text(&env, name), value, "{name}");
        }
        assert_eq!(crate::platform_paths::env_path(&env, Platform::Windows), "p");
        assert_eq!(env.len(), system.len() + 2);
    }
}
