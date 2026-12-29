//! The tray icon on Windows: the calls that `windows_state` decides.
//!
//! No used crate has a safe form of the calls here. Each text for Windows ends with a NUL and lives during its call, and the window, the menu, and the
//! icon belong to the thread that runs the message loop.
#![allow(unsafe_code)]

use std::cell::{Cell, OnceCell, RefCell};
use std::ffi::{CStr, c_void};
use std::io;
use std::os::windows::io::{AsHandle, AsRawHandle};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::ptr::{null, null_mut};
use std::thread;
use std::time::Duration;

use asb_core::linux_system::BoardVersions;
use asb_core::{process, program};
use serde_json::Value;
use windows_sys::Win32::Foundation::{
    FILETIME, GlobalFree, HANDLE, HWND, LPARAM, LRESULT, POINT, WAIT_OBJECT_0, WAIT_TIMEOUT, WPARAM,
};
use windows_sys::Win32::Storage::FileSystem::FileTimeToLocalFileTime;
use windows_sys::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
use windows_sys::Win32::System::Diagnostics::Debug::{SEM_FAILCRITICALERRORS, SetErrorMode};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows_sys::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CreateMutexW, INFINITE, ReleaseMutex, WaitForSingleObject,
};
use windows_sys::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_ERROR, NIIF_WARNING, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFY_ICON_DATA_FLAGS, NOTIFY_ICON_MESSAGE, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconFromResourceEx, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyWindow,
    DispatchMessageW, EndMenu, GetCursorPos, GetMessageW, HICON, HMENU, LR_DEFAULTCOLOR, MB_ICONWARNING, MB_OK,
    MF_SEPARATOR, MF_STRING, MSG, MessageBoxW, PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW,
    SetForegroundWindow, SetTimer, TPM_RIGHTBUTTON, TrackPopupMenu, TranslateMessage, WM_APP, WM_CLOSE, WM_COMMAND,
    WM_NULL, WM_TIMER, WNDCLASSW,
};
use windows_sys::core::w;

use crate::windows_state::{
    Icon, LAUNCHER_WAIT, MENU, NO_WINDOW, NO_WINDOW_CODE, Program, Start, System, TITLE, Tray, request,
};

/// The mouse messages of the icon
const ICON_MESSAGE: u32 = WM_APP;
/// A process ended. Its number is in `wparam`.
const ENDED_MESSAGE: u32 = WM_APP + 1;
const STOP_TIMER: usize = 1;
const CF_UNICODETEXT: u32 = 13;

/// The numbers of the WinForms clipboard: 10 more tries, each after 100 ms, because another program can hold it.
const CLIPBOARD_TRIES: u32 = 10;
const CLIPBOARD_DELAY: Duration = Duration::from_millis(100);

/// Runs the program until its end, and gives the exit code.
pub fn run() -> u8 {
    let result = match Start::of_arguments(std::env::args_os().skip(1)) {
        Start::Tray => run_tray(),
        Start::Open => open(),
        Start::Probe => {
            program::log(&probe());
            Ok(0)
        }
    };
    result.unwrap_or_else(|error| {
        program::log_error(&error.to_string());
        1
    })
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// Starts the program with no console window. It gets no output of the program that started the tray.
fn start(program: Program, root: &str) -> io::Result<Child> {
    let mut command = program.command(root);
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).creation_flags(CREATE_NO_WINDOW);
    process::start(&mut command)
}

/// The exit code of a process that ends within the limit
fn wait(child: &mut Child, limit: Duration) -> Option<i32> {
    // The handle lives as long as the child.
    unsafe { WaitForSingleObject(child.as_raw_handle(), limit.as_millis() as u32) };
    child.try_wait().ok()??.code()
}

fn open() -> io::Result<u8> {
    let root = program::package_root()?.to_string_lossy();
    let mut launcher = start(Program::Launcher(None), &root)?;
    if wait(&mut launcher, LAUNCHER_WAIT) == Some(NO_WINDOW_CODE) {
        unsafe { MessageBoxW(null_mut(), wide(NO_WINDOW).as_ptr(), wide(TITLE).as_ptr(), MB_OK | MB_ICONWARNING) };
    }
    Ok(0)
}

thread_local! {
    static TRAY: OnceCell<Tray<Windows>> = const { OnceCell::new() };
}

fn run_tray() -> io::Result<u8> {
    // The system frees it at the end of the program.
    let mutex = unsafe { CreateMutexW(null(), 0, w!("Local\\ASB-tray")) };
    if mutex.is_null() {
        return Err(io::Error::last_os_error());
    }
    match unsafe { WaitForSingleObject(mutex, 0) } {
        WAIT_OBJECT_0 => {}
        // Another tray runs in this Windows session.
        WAIT_TIMEOUT => return Ok(0),
        // As in .NET, a mutex whose owner ended without a release is an error.
        _ => return Err(io::Error::other("The mutex of the ASB tray was not released.")),
    }
    let root = program::package_root()?;
    let tray = Tray::start(Windows {
        root: root.to_string_lossy().into_owned(),
        runtime_file: std::env::var_os("LOCALAPPDATA").map(|folder| Path::new(&folder).join("asb\\run\\service.json")),
        ..Windows::default()
    })?;
    let system = &tray.system;
    system.icon.set(load_icon(&root.join("assets\\icons\\asb-tray-32.png"))?);
    system.taskbar_created.set(unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) });
    system.window.set(create_window()?);
    system.menu.set(create_menu()?);
    TRAY.with(|cell| {
        let tray = cell.get_or_init(|| tray);
        // An engine that ended before this line still gives its message to the loop.
        tray.watch_engine()?;
        tray.system.show_icon();
        Ok::<_, io::Error>(())
    })?;
    let mut message = MSG::default();
    // 0 is the end of the loop, and -1 an error.
    while unsafe { GetMessageW(&mut message, null_mut(), 0, 0) } > 0 {
        unsafe {
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    unsafe { ReleaseMutex(mutex) };
    Ok(0)
}

/// 32 px. Windows makes the size that its taskbar needs.
fn load_icon(file: &Path) -> io::Result<HICON> {
    const VERSION: u32 = 0x3_0000;
    let png = std::fs::read(file)?;
    // The data of an icon can be a complete PNG file.
    let icon = unsafe { CreateIconFromResourceEx(png.as_ptr(), png.len() as u32, 1, VERSION, 32, 32, LR_DEFAULTCOLOR) };
    if icon.is_null() { Err(io::Error::last_os_error()) } else { Ok(icon) }
}

/// A hidden window for the messages. Not a message-only one: that gets no `TaskbarCreated`.
fn create_window() -> io::Result<HWND> {
    let name = w!("ASB-tray");
    let window = unsafe {
        let instance = GetModuleHandleW(null());
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            lpszClassName: name,
            ..WNDCLASSW::default()
        };
        RegisterClassW(&class);
        CreateWindowExW(0, name, w!(""), 0, 0, 0, 0, 0, null_mut(), null_mut(), instance, null())
    };
    if window.is_null() { Err(io::Error::last_os_error()) } else { Ok(window) }
}

/// The ID of an item is its place from 1.
fn create_menu() -> io::Result<HMENU> {
    let menu = unsafe { CreatePopupMenu() };
    for (id, item) in (1..).zip(&MENU) {
        let is_added = match item {
            Some((label, _)) => unsafe { AppendMenuW(menu, MF_STRING, id, wide(label).as_ptr()) },
            None => unsafe { AppendMenuW(menu, MF_SEPARATOR, 0, null()) },
        };
        if is_added == 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(menu)
}

unsafe extern "system" fn window_proc(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let is_handled = TRAY.try_with(|tray| tray.get().is_some_and(|tray| take_message(tray, message, wparam, lparam)));
    if is_handled.unwrap_or(false) { 0 } else { unsafe { DefWindowProcW(window, message, wparam, lparam) } }
}

/// False for a message of no interest.
fn take_message(tray: &Tray<Windows>, message: u32, wparam: WPARAM, lparam: LPARAM) -> bool {
    match message {
        ICON_MESSAGE => tray.mouse(lparam as u32),
        WM_COMMAND => {
            let item = (wparam & 0xffff).checked_sub(1).and_then(|place| MENU.get(place)).copied().flatten();
            if let Some((_, item)) = item {
                tray.select(item);
            }
        }
        ENDED_MESSAGE => tray.ended(wparam as u32),
        WM_TIMER => tray.stop(),
        // Only Quit ASB and the engine end the tray.
        WM_CLOSE => {}
        // The Explorer started again and has no icon.
        message if message == tray.system.taskbar_created.get() => tray.system.show_icon(),
        _ => return false,
    }
    true
}

struct Windows {
    /// The folder of the ASB package
    root: String,
    runtime_file: Option<PathBuf>,
    window: Cell<HWND>,
    menu: Cell<HMENU>,
    icon: Cell<HICON>,
    is_icon_shown: Cell<bool>,
    taskbar_created: Cell<u32>,
    /// The processes that `exit_code` did not give yet
    children: RefCell<Vec<(u32, Child)>>,
    last_process: Cell<u32>,
}

impl Default for Windows {
    fn default() -> Self {
        Self {
            root: String::new(),
            runtime_file: None,
            window: Cell::new(null_mut()),
            menu: Cell::new(null_mut()),
            icon: Cell::new(null_mut()),
            is_icon_shown: Cell::default(),
            taskbar_created: Cell::default(),
            children: RefCell::default(),
            last_process: Cell::default(),
        }
    }
}

impl Windows {
    fn notify(
        &self,
        message: NOTIFY_ICON_MESSAGE,
        flags: NOTIFY_ICON_DATA_FLAGS,
        change: impl FnOnce(&mut NOTIFYICONDATAW),
    ) {
        let mut data = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.window.get(),
            uID: 1,
            uFlags: flags,
            ..NOTIFYICONDATAW::default()
        };
        change(&mut data);
        // It copies the data. A taskbar that does not run yet asks for the icon later.
        unsafe { Shell_NotifyIconW(message, &data) };
    }

    fn show_icon(&self) {
        self.notify(NIM_ADD, NIF_MESSAGE | NIF_ICON | NIF_TIP, |data| {
            data.uCallbackMessage = ICON_MESSAGE;
            data.hIcon = self.icon.get();
            copy_text(&mut data.szTip, TITLE);
        });
        self.is_icon_shown.set(true);
    }

    fn with_child<T>(&self, process: u32, work: impl FnOnce(&mut Child) -> T) -> Option<T> {
        self.children.borrow_mut().iter_mut().find(|(number, _)| *number == process).map(|(_, child)| work(child))
    }
}

/// Copies as much as there is room for, with a NUL at the end.
fn copy_text(target: &mut [u16], text: &str) {
    let room = target.len() - 1;
    for (unit, char) in target[..room].iter_mut().zip(text.encode_utf16()) {
        *unit = char;
    }
}

impl System for Windows {
    fn local_time(&self) -> i64 {
        let (mut time, mut local) = (FILETIME::default(), FILETIME::default());
        // They only write these two values.
        unsafe {
            GetSystemTimeAsFileTime(&mut time);
            FileTimeToLocalFileTime(&time, &mut local);
        }
        i64::from(local.dwHighDateTime) << 32 | i64::from(local.dwLowDateTime)
    }

    fn post(&self, route: &str, body: &str) -> Result<Value, String> {
        request::post(self.runtime_file.as_deref().ok_or_else(String::new)?, route, body)
    }

    fn start(&self, program: Program) -> io::Result<u32> {
        let child = start(program, &self.root)?;
        let number = self.last_process.get() + 1;
        self.last_process.set(number);
        self.children.borrow_mut().push((number, child));
        Ok(number)
    }

    fn watch(&self, process: u32) -> io::Result<()> {
        let handle = self.with_child(process, |child| child.as_handle().try_clone_to_owned());
        let Some(handle) = handle.transpose()? else { return Ok(()) };
        // A window handle is a number that each thread can use.
        let window = self.window.get() as isize;
        let wait = move || unsafe {
            WaitForSingleObject(handle.as_raw_handle(), INFINITE);
            PostMessageW(window as HWND, ENDED_MESSAGE, process as WPARAM, 0);
        };
        thread::Builder::new().stack_size(64 * 1024).spawn(wait).map(drop)
    }

    fn exit_code(&self, process: u32) -> Option<i32> {
        let code = self.with_child(process, |child| child.try_wait().ok()??.code())??;
        self.children.borrow_mut().retain(|(number, _)| *number != process);
        Some(code)
    }

    fn end(&self, process: u32, limit: Duration) {
        self.with_child(process, |child| {
            if wait(child, limit).is_none() {
                let _ = child.kill();
            }
        });
    }

    fn set_clipboard(&self, text: Option<&str>) -> bool {
        let is_open = (0..=CLIPBOARD_TRIES).any(|number| {
            if number > 0 {
                thread::sleep(CLIPBOARD_DELAY);
            }
            unsafe { OpenClipboard(self.window.get()) != 0 }
        });
        if !is_open {
            return false;
        }
        let is_set = unsafe { EmptyClipboard() } != 0 && text.is_none_or(put_on_clipboard);
        unsafe { CloseClipboard() };
        is_set
    }

    fn show_balloon(&self, text: &str, icon: Icon, time: Duration) {
        if !self.is_icon_shown.get() {
            return;
        }
        self.notify(NIM_MODIFY, NIF_INFO, |data| {
            data.dwInfoFlags = match icon {
                Icon::Warning => NIIF_WARNING,
                Icon::Error => NIIF_ERROR,
            };
            data.Anonymous.uTimeout = time.as_millis() as u32;
            copy_text(&mut data.szInfoTitle, TITLE);
            copy_text(&mut data.szInfo, text);
        });
    }

    /// The menu closes after a click outside it only for the window in the foreground.
    fn show_menu(&self) {
        let mut place = POINT::default();
        let window = self.window.get();
        // The menu runs its own message loop, and gives the selected item later as `WM_COMMAND`. The empty message ends the menu mode for the next menu.
        unsafe {
            GetCursorPos(&mut place);
            SetForegroundWindow(window);
            TrackPopupMenu(self.menu.get(), TPM_RIGHTBUTTON, place.x, place.y, 0, window, null());
            PostMessageW(window, WM_NULL, 0, 0);
        }
    }

    fn stop_later(&self, time: Duration) {
        unsafe { SetTimer(self.window.get(), STOP_TIMER, time.as_millis() as u32, None) };
    }

    fn stop(&self) {
        self.is_icon_shown.set(false);
        self.notify(NIM_DELETE, 0, |_| {});
        // The end of the window drops the clicks that waited.
        unsafe {
            EndMenu();
            DestroyWindow(self.window.get());
            PostQuitMessage(0);
        }
    }
}

/// The clipboard is open and empty.
fn put_on_clipboard(text: &str) -> bool {
    let text = wide(text);
    // Windows owns the memory after `SetClipboardData`.
    unsafe {
        let memory = GlobalAlloc(GMEM_MOVEABLE, size_of_val(&text[..]));
        let target: *mut c_void = if memory.is_null() { null_mut() } else { GlobalLock(memory) };
        if target.is_null() {
            return false;
        }
        target.cast::<u16>().copy_from_nonoverlapping(text.as_ptr(), text.len());
        GlobalUnlock(memory);
        let is_set = !SetClipboardData(CF_UNICODETEXT, memory as HANDLE).is_null();
        if !is_set {
            GlobalFree(memory);
        }
        is_set
    }
}

/// `--probe`: the versions of the libraries of the board, from the folders where Windows looks for them. This program links no GTK, so it also runs where the
/// board cannot start.
fn probe() -> String {
    // A library that needs a missing one gives an error, and no window of Windows.
    unsafe { SetErrorMode(SEM_FAILCRITICALERRORS) };
    let gtk = [c"gtk_get_major_version", c"gtk_get_minor_version", c"gtk_get_micro_version"];
    let adw = [c"adw_get_major_version", c"adw_get_minor_version", c"adw_get_micro_version"];
    let glib = [c"glib_major_version", c"glib_minor_version", c"glib_micro_version"];
    // GTK and Libadwaita have a function for each number.
    type Version = unsafe extern "C" fn() -> u32;
    let call = |symbol: *const c_void| unsafe { std::mem::transmute::<*const c_void, Version>(symbol)() };
    // GLib has a variable.
    let read = |symbol: *const c_void| unsafe { *symbol.cast::<u32>() };
    let versions = BoardVersions {
        gtk: library_version("libgtk-4-1.dll", gtk, call),
        adw: library_version("libadwaita-1-0.dll", adw, call),
        glib: library_version("libglib-2.0-0.dll", glib, read),
        tray_host: None,
    };
    serde_json::to_string(&versions).unwrap_or_default()
}

fn library_version(file: &str, names: [&CStr; 3], read: impl Fn(*const c_void) -> u32) -> Option<[u32; 3]> {
    // It stays open until the end of the program.
    let library = unsafe { LoadLibraryW(wide(file).as_ptr()) };
    if library.is_null() {
        return None;
    }
    let mut version = [0; 3];
    for (number, name) in version.iter_mut().zip(names) {
        let symbol = unsafe { GetProcAddress(library, name.as_ptr().cast()) }?;
        *number = read(symbol as *const c_void);
    }
    Some(version)
}
