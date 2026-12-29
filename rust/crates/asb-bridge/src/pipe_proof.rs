//! The client end of a Windows pipe whose server is proved. The logic takes the calls of Windows from a trait, so its tests run on each system.

use std::io;
use std::rc::Rc;
use std::time::Duration;

use tokio::time::{Instant, sleep};

use crate::abort::timed_out;
#[cfg(windows)]
pub use crate::pipe_proof::system::{System, host_name};
use crate::platform::{is_provable_pipe, unverified_process};

/// A handle of Windows. 0 is no handle, and so is -1 for a pipe.
pub type Handle = isize;

/// The calls of Windows for the proof. `None` and `false` are a failed call.
pub trait WindowsApi {
    /// `CreateFileW` with no security attributes and no template
    fn create_file(&self, path: &str, access: u32, share: u32, creation: u32, flags: u32) -> Handle;
    /// `GetNamedPipeServerProcessId`
    fn pipe_server(&self, pipe: Handle) -> Option<u32>;
    /// `OpenProcess`, not inherited
    fn open_process(&self, access: u32, pid: u32) -> Handle;
    /// The creation FILETIME of `GetProcessTimes`
    fn creation_time(&self, process: Handle) -> Option<u64>;
    /// `OpenProcessToken`
    fn open_token(&self, process: Handle, access: u32) -> Option<Handle>;
    /// The bytes of the SID of `GetTokenInformation(TokenUser)`. Two equal SIDs have equal bytes.
    fn token_user(&self, token: Handle) -> Option<Vec<u8>>;
    /// `SetNamedPipeHandleState` with only a mode
    fn set_pipe_mode(&self, pipe: Handle, mode: u32) -> bool;
    /// `WriteFile`: the count of written bytes
    fn write_file(&self, pipe: Handle, bytes: &[u8]) -> Option<usize>;
    /// `ReadFile`: the count of read bytes
    fn read_file(&self, pipe: Handle, buffer: &mut [u8]) -> Option<usize>;
    /// `PeekNamedPipe`: the count of bytes that wait
    fn waiting_bytes(&self, pipe: Handle) -> Option<usize>;
    /// `CloseHandle`
    fn close_handle(&self, handle: Handle);
}

/// Closes its handle at the end of the scope.
struct Owned<A: WindowsApi + ?Sized> {
    api: Rc<A>,
    handle: Handle,
}

impl<A: WindowsApi + ?Sized> Owned<A> {
    fn new(api: &Rc<A>, handle: Handle) -> Option<Self> {
        (handle != 0).then(|| Self { api: Rc::clone(api), handle })
    }
}

impl<A: WindowsApi + ?Sized> Drop for Owned<A> {
    fn drop(&mut self) {
        self.api.close_handle(self.handle);
    }
}

const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
const TOKEN_QUERY: u32 = 0x8;
const PIPE_NOWAIT: u32 = 1;

/// Claude on Windows records the creation FILETIME as a decimal text.
#[cfg(windows)]
pub(crate) fn process_creation_time(api: &System, pid: u32) -> io::Result<String> {
    let process = Owned::new(&Rc::new(*api), api.open_process(PROCESS_QUERY_LIMITED_INFORMATION, pid));
    let time = process.and_then(|process| api.creation_time(process.handle));
    time.map(|time| time.to_string()).ok_or_else(unverified_process)
}

/// A proved pipe. The end of the scope closes it.
pub struct ProvedPipe<A: WindowsApi + ?Sized> {
    pipe: Owned<A>,
    pending: Vec<u8>,
}

/// Opens the client end of a local pipe and proves its server before any byte: the PID of the registry, its creation time, and this Windows user.
/// A failed check closes the handle.
pub fn pipe_proof<A: WindowsApi + ?Sized>(
    path: &str,
    pid: u32,
    proc_start: &str,
    api: &Rc<A>,
) -> io::Result<ProvedPipe<A>> {
    if !is_provable_pipe(path) {
        return Err(io::Error::other("Invalid peer socket"));
    }
    let unproved = || Err(io::Error::other("The pipe server is not the registered process"));
    prove(path, pid, proc_start, api).unwrap_or_else(unproved)
}

fn prove<A: WindowsApi + ?Sized>(
    path: &str,
    pid: u32,
    proc_start: &str,
    api: &Rc<A>,
) -> Option<io::Result<ProvedPipe<A>>> {
    // Read and write, no sharing, OPEN_EXISTING, SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION: the server can identify this process but cannot
    // act as it.
    let handle = api.create_file(path, 0xC000_0000, 0, 3, 0x0011_0000);
    let pipe = Owned::new(api, handle).filter(|_| handle != -1)?;
    if api.pipe_server(handle)? != pid {
        return None;
    }
    // One handle gives the creation time and the user, so a reused PID cannot pass.
    let owner = Owned::new(api, api.open_process(PROCESS_QUERY_LIMITED_INFORMATION, pid))?;
    let Some(time) = api.creation_time(owner.handle) else { return Some(Err(unverified_process())) };
    if time.to_string() != proc_start {
        return None;
    }
    let own = Owned::new(api, api.open_process(PROCESS_QUERY_LIMITED_INFORMATION, std::process::id()))?;
    if user_of(api, own.handle)? != user_of(api, owner.handle)? || !api.set_pipe_mode(handle, PIPE_NOWAIT) {
        return None;
    }
    Some(Ok(ProvedPipe { pipe, pending: Vec::new() }))
}

fn user_of<A: WindowsApi + ?Sized>(api: &Rc<A>, process: Handle) -> Option<Vec<u8>> {
    let token = Owned::new(api, api.open_token(process, TOKEN_QUERY)?)?;
    api.token_user(token.handle)
}

/// A write that is larger than the free part of the pipe can write nothing, so each call gets this many bytes at most.
const PIPE_CHUNK: usize = 4096;
// shortcut: polls a PIPE_NOWAIT handle; use overlapped I/O if a live check shows lost or slow writes.
const PAUSE: Duration = Duration::from_millis(5);

fn check_time(deadline: Instant) -> io::Result<()> {
    if Instant::now() >= deadline { Err(timed_out()) } else { Ok(()) }
}

impl<A: WindowsApi + ?Sized> ProvedPipe<A> {
    /// The deadline counts only after a pause: a write that goes out at once wins, as in the baseline.
    pub async fn write(&self, mut bytes: &[u8], deadline: Instant) -> io::Result<()> {
        while !bytes.is_empty() {
            let chunk = &bytes[..bytes.len().min(PIPE_CHUNK)];
            let written = self.pipe.api.write_file(self.pipe.handle, chunk);
            let written = written.ok_or_else(|| io::Error::other("Pipe write failed"))?;
            bytes = &bytes[written.min(chunk.len())..];
            if written == 0 {
                sleep(PAUSE).await;
                check_time(deadline)?;
            }
        }
        Ok(())
    }

    /// The first line, without its line end. More than `max_bytes` with no line end is an error.
    pub async fn read_line(&mut self, max_bytes: usize, deadline: Instant) -> io::Result<String> {
        let Owned { api, handle } = &self.pipe;
        loop {
            if let Some(end) = self.pending.iter().position(|byte| *byte == b'\n') {
                let rest = self.pending.split_off(end + 1);
                let line = std::mem::replace(&mut self.pending, rest);
                return Ok(String::from_utf8_lossy(&line[..end]).into_owned());
            }
            if self.pending.len() >= max_bytes {
                return Err(io::Error::other("Pipe line too long"));
            }
            check_time(deadline)?;
            // The call fails when the server closed the pipe and no data is left.
            let waiting = api.waiting_bytes(*handle);
            let waiting = waiting.ok_or_else(|| io::Error::other("Pipe closed before a full line"))?;
            if waiting == 0 {
                sleep(PAUSE).await;
                continue;
            }
            let mut chunk = vec![0; waiting.min(max_bytes - self.pending.len())];
            let count = api.read_file(*handle, &mut chunk).ok_or_else(|| io::Error::other("Pipe read failed"))?;
            self.pending.extend_from_slice(&chunk[..count.min(chunk.len())]);
        }
    }
}

/// The real calls. No used crate has them in a safe form. Each pointer is to a local value that lives until the call ends, and each length is the
/// one of its buffer. A wrong handle gives a failed call.
#[cfg(windows)]
#[allow(unsafe_code)]
mod system {
    use std::ptr;

    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME};
    use windows_sys::Win32::Security::{GetLengthSid, GetTokenInformation, TOKEN_USER, TokenUser};
    use windows_sys::Win32::Storage::FileSystem::{CreateFileW, ReadFile, WriteFile};
    use windows_sys::Win32::System::Pipes::{GetNamedPipeServerProcessId, PeekNamedPipe, SetNamedPipeHandleState};
    use windows_sys::Win32::System::SystemInformation::{ComputerNameDnsHostname, GetComputerNameExW};
    use windows_sys::Win32::System::Threading::{GetProcessTimes, OpenProcess, OpenProcessToken};

    use super::{Handle, WindowsApi};

    #[derive(Clone, Copy)]
    pub struct System;

    impl WindowsApi for System {
        fn create_file(&self, path: &str, access: u32, share: u32, creation: u32, flags: u32) -> Handle {
            let path: Vec<u16> = path.encode_utf16().chain([0]).collect();
            // The path ends with a zero.
            unsafe {
                CreateFileW(path.as_ptr(), access, share, ptr::null(), creation, flags, ptr::null_mut()) as Handle
            }
        }

        fn pipe_server(&self, pipe: Handle) -> Option<u32> {
            let mut pid = 0;
            // It writes only `pid`.
            (unsafe { GetNamedPipeServerProcessId(pipe as _, &mut pid) } != 0).then_some(pid)
        }

        fn open_process(&self, access: u32, pid: u32) -> Handle {
            // It takes only numbers.
            unsafe { OpenProcess(access, 0, pid) as Handle }
        }

        fn creation_time(&self, process: Handle) -> Option<u64> {
            let mut times = [FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 }; 4];
            let [creation, exit, kernel, user] = &mut times;
            // It writes only the four times.
            let done = unsafe { GetProcessTimes(process as _, creation, exit, kernel, user) } != 0;
            done.then(|| u64::from(times[0].dwHighDateTime) << 32 | u64::from(times[0].dwLowDateTime))
        }

        fn open_token(&self, process: Handle, access: u32) -> Option<Handle> {
            let mut token = ptr::null_mut();
            // It writes only `token`.
            (unsafe { OpenProcessToken(process as _, access, &mut token) } != 0).then_some(token as Handle)
        }

        fn token_user(&self, token: Handle) -> Option<Vec<u8>> {
            // Aligned for TOKEN_USER, whose SID the call puts in the same buffer.
            let mut buffer = [0u64; 32];
            let mut length = 0;
            let size = size_of_val(&buffer) as u32;
            // The buffer starts with a TOKEN_USER after a good call, and its SID is valid as long as the buffer.
            unsafe {
                if GetTokenInformation(token as _, TokenUser, buffer.as_mut_ptr().cast(), size, &mut length) == 0 {
                    return None;
                }
                let sid = (*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid;
                Some(std::slice::from_raw_parts(sid.cast::<u8>(), GetLengthSid(sid) as usize).to_vec())
            }
        }

        fn set_pipe_mode(&self, pipe: Handle, mode: u32) -> bool {
            // It reads only `mode`.
            unsafe { SetNamedPipeHandleState(pipe as _, &mode, ptr::null(), ptr::null()) != 0 }
        }

        fn write_file(&self, pipe: Handle, bytes: &[u8]) -> Option<usize> {
            let mut count = 0;
            // It reads at most the length of `bytes`; the handle is not overlapped.
            let done =
                unsafe { WriteFile(pipe as _, bytes.as_ptr(), bytes.len() as u32, &mut count, ptr::null_mut()) } != 0;
            done.then_some(count as usize)
        }

        fn read_file(&self, pipe: Handle, buffer: &mut [u8]) -> Option<usize> {
            let mut count = 0;
            let size = buffer.len() as u32;
            // It writes at most the length of `buffer`; the handle is not overlapped.
            let done = unsafe { ReadFile(pipe as _, buffer.as_mut_ptr(), size, &mut count, ptr::null_mut()) } != 0;
            done.then_some(count as usize)
        }

        fn waiting_bytes(&self, pipe: Handle) -> Option<usize> {
            let mut count = 0;
            // With no buffer it writes only `count`.
            let done =
                unsafe { PeekNamedPipe(pipe as _, ptr::null_mut(), 0, ptr::null_mut(), &mut count, ptr::null_mut()) }
                    != 0;
            done.then_some(count as usize)
        }

        fn close_handle(&self, handle: Handle) {
            // Only `Owned` calls this, once for each handle.
            unsafe { CloseHandle(handle as _) };
        }
    }

    /// `os.hostname()`: the DNS name, which `COMPUTERNAME` cuts at 15 characters.
    pub fn host_name() -> String {
        let mut buffer = [0u16; 256];
        let mut length = buffer.len() as u32;
        // It writes at most `length` characters, and then puts the count there.
        let done = unsafe { GetComputerNameExW(ComputerNameDnsHostname, buffer.as_mut_ptr(), &mut length) } != 0;
        String::from_utf16_lossy(&buffer[..if done { length as usize } else { 0 }])
    }
}
