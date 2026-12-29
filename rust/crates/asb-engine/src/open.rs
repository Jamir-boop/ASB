//! The open of a session in its app or terminal (`openSwitchboardThread` and `checkOpenTarget`), and the window that the GNOME Shell extension raises
//! after it.

use std::fs;
use std::io;
use std::rc::Rc;
use std::sync::Arc;

use asb_core::agy::records::valid_agy_record;
use asb_core::agy::screen::KittyTools;
use asb_core::app_raise::{AppQuery, find_desktop_app_id};
use asb_core::claude::remote::claude_remote_deep_link;
use asb_core::claude::rows::open_claude_thread;
use asb_core::focus::{KittyFocus, focus_agy_in_kitty};
use asb_core::js::{self, Units};
use asb_core::kitty_window::{default_kitty, default_kitty_with};
use asb_core::mcode::rows::{McodeTools, focus_mcode_in_kitty, focus_mcode_in_windows_terminal};
use asb_core::opencode::kitty::{WantedSession, find_open_code_kitty_window, focus_open_code_kitty_window};
use asb_core::opencode_app::{cached_open_code_rune_handler, open_code_rune_link};
use asb_core::opener::{
    OpenError, OpenerOptions, open_thread_in_codex, open_thread_in_rune, opener_env, run_opener, scoped_command,
};
use asb_core::path;
use asb_core::pi::{focus_pi_in_kitty, focus_pi_in_windows_terminal, pi_records_dir};
use asb_core::platform::{Env, Platform};
use asb_core::platform_paths::records_dir;
use asb_core::reader::LoadError;
use asb_core::references::is_uuid;
use asb_core::resume::start_detached;
use asb_core::row::{Row, key};
use asb_core::runtime_text::{spawn_message, uninterrupted};
use asb_core::sources::validate_source_launcher;
use asb_core::thread::Thread;

use crate::load::{Kitty, OpenCodePrograms};
use crate::snapshot::Raise;
use crate::tasks::spawn_blocking;
use crate::usage::LocalFuture;

const CLAUDE: &str = "claude-desktop-code";
const NO_OPEN: &str = "This session cannot open from ASB.";
const NO_LINK: &str = "This session has no direct desktop link.";
const NO_OPENCODE: &str = "OpenCode cannot open one session from a link.";
const NO_FOLDER: &str = "The session folder is gone.";

/// The wanted way of an open must be one of the row. `None` is the usual way, and `resume` is a new terminal or a wake.
pub fn check_open_target(row: &Row, via: Option<&str>) -> Result<(), OpenError> {
    let is_open_code = row.text(key::PROVIDER) == "opencode" && !row.flag(key::REMOTE);
    let is_good = match via {
        None => true,
        Some("resume") => {
            (row.flag(key::CAN_RESUME) || row.flag(key::CAN_WAKE))
                && !row.flag(key::REMOTE)
                && !row.flag(key::CAN_FOCUS)
        }
        Some("cli") => is_open_code && (row.flag(key::OPEN_CHOICE) || row.flag(key::OPENS_IN_KITTY)),
        Some("rune") => is_open_code && row.flag(key::OPENS_IN_RUNE),
        Some(_) => false,
    };
    if is_good { Ok(()) } else { Err(error(NO_OPEN)) }
}

fn error(message: impl Into<String>) -> OpenError {
    OpenError(message.into())
}

/// How a row opens.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OpenRequest {
    /// `resume`, `cli`, `rune`, or the usual way of the row.
    pub via: Option<String>,
    /// The launcher of its source; empty for none.
    pub launcher: String,
    /// The xdg-activation token of the click; empty for none.
    pub activation_token: String,
}

/// An open that worked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Opened {
    /// The `method` of the reply.
    pub method: String,
    /// The window for the `asb-raise` event. The reply does not have it.
    pub raise: Option<Raise>,
}

impl Opened {
    fn new(method: impl Into<String>, raise: Option<Raise>) -> Self {
        Self { method: method.into(), raise }
    }

    /// After a focus: its kitty window, when the focus knows the process.
    fn focused(method: &str, focus: KittyFocus) -> Self {
        let title = focus.title.filter(|title| !title.is_empty());
        let pid = focus.kitty_pid.filter(|pid| *pid > 0);
        Self::new(method, pid.map(|pid| Raise::Window { pid, title }))
    }
}

/// Runs a system opener with a link: `run_opener` outside tests.
type RunLinkOpener = Box<dyn Fn(&str, &[&str], &OpenerOptions) -> Result<(), OpenError> + Send + Sync>;
/// Starts a program that goes on when ASB ends: `start_detached` outside tests.
type StartDetached = Box<dyn Fn(&str, &[&str], &Env) -> io::Result<()> + Send + Sync>;

/// What an open takes from the system. Tests give their own functions.
pub struct OpenTools {
    pub home: String,
    /// The environment of the engine: a started program gets it.
    pub env: Env,
    pub platform: Platform,
    /// The folders of the live records.
    pub agy_records_dir: String,
    pub pi_records_dir: String,
    /// The home folder, `/proc`, and the start time of a process, for the agy, Pi, and mcode windows.
    pub kitty_tools: KittyTools<'static>,
    /// The mcode windows, and on Windows the program search and the start for Pi too.
    pub mcode: McodeTools<'static>,
    /// `kitty` for Pi, mcode, and OpenCode.
    pub kitty: Kitty,
    /// `kitty` for agy, with a smaller output limit.
    pub agy_kitty: Kitty,
    /// The link type of the installed OpenCode app or Rune, as in the scan.
    pub find_rune: Arc<dyn Fn() -> Option<&'static str> + Send + Sync>,
    pub run_opener: RunLinkOpener,
    pub start: StartDetached,
}

impl OpenTools {
    pub fn system(home: &str, env: &Env) -> Self {
        let platform = Platform::CURRENT;
        let (rune_home, rune_env, opener_env) = (home.to_owned(), env.clone(), env.clone());
        Self {
            home: home.to_owned(),
            env: env.clone(),
            platform,
            agy_records_dir: records_dir("agy", env, home, platform),
            pi_records_dir: pi_records_dir(env, home, platform),
            kitty_tools: KittyTools::system(home),
            mcode: McodeTools::system(home, env),
            kitty: Arc::new(default_kitty),
            agy_kitty: Arc::new(|args: &[&str]| default_kitty_with(args, 512 * 1024)),
            find_rune: Arc::new(move || cached_open_code_rune_handler(&rune_env, &rune_home, platform, js::now_ms())),
            run_opener: Box::new(move |command, args, options| run_opener(command, args, options, &opener_env)),
            start: Box::new(start_detached),
        }
    }

    fn raise_app(&self, query: &AppQuery) -> Option<Raise> {
        find_desktop_app_id(query, &self.env, &self.home, self.platform).map(Raise::App)
    }

    /// All after the lookup of the programs. It waits for files and programs.
    fn open(&self, row: &Row, request: &OpenRequest, programs: Option<&OpenCodePrograms>) -> Result<Opened, OpenError> {
        let is_local = !row.flag(key::REMOTE);
        let can_focus = is_local && row.flag(key::CAN_FOCUS);
        match row.text(key::PROVIDER) {
            "opencode" => self.open_code(row, request, programs),
            "antigravity" if can_focus => self.focus_agy(row),
            "pi" if can_focus => self.focus_pi(row),
            "mcode" if can_focus => self.focus_mcode(row),
            _ if row.text(key::SURFACE) == "cli" || !is_local => Err(error(NO_OPEN)),
            _ => self.open_link(row, request),
        }
    }

    fn open_code(
        &self,
        row: &Row,
        request: &OpenRequest,
        programs: Option<&OpenCodePrograms>,
    ) -> Result<Opened, OpenError> {
        if let Some(programs) = programs.filter(|_| opens_in_kitty(row)) {
            return self.open_in_kitty(row, programs);
        }
        // The row says that it opens in the OpenCode app: the same cached handler must still be there, so a profile save that clears it keeps the
        // refusal.
        if request.via.as_deref() != Some("cli") && row.flag(key::OPENS_IN_RUNE) && !row.flag(key::REMOTE) {
            let id = row.text(key::EXTERNAL_ID);
            if let Some(scheme) = (self.find_rune)().filter(|scheme| open_code_rune_link(scheme, id).is_some()) {
                let method =
                    open_thread_in_rune(id, scheme, self.platform, &self.run_opener, &request.activation_token)?;
                let link_type = format!("x-scheme-handler/{scheme}");
                let raise = self.raise_app(&AppQuery { launcher: "", provider: "", link_type: &link_type });
                return Ok(Opened::new(method, raise));
            }
        }
        Err(error(NO_OPENCODE))
    }

    /// The live window of the session, else a new one: `kitty --directory <cwd> <opencode> --session <id>`. A detached start of kitty itself gives the
    /// window its own session, so there is no `--detach`.
    fn open_in_kitty(&self, row: &Row, programs: &OpenCodePrograms) -> Result<Opened, OpenError> {
        let (id, cwd) = (row.text(key::EXTERNAL_ID), row.text(key::CWD));
        if !uninterrupted(|| fs::metadata(cwd)).is_ok_and(|info| info.is_dir()) {
            return Err(error(NO_FOLDER));
        }
        let session = WantedSession { id, title: row.text(key::TITLE), cwd, matched_pid: row.hidden.terminal_pid };
        let kitty = |args: &[&str]| (self.kitty)(args);
        let window = find_open_code_kitty_window(&session, &self.kitty_tools.proc_dir, kitty);
        if let Some(focus) = window.and_then(|window| focus_open_code_kitty_window(&window, kitty)) {
            return Ok(Opened::focused("opencode-kitty-focus", focus));
        }
        let args = ["--directory", cwd, &programs.opencode, "--session", id];
        (self.start)(&programs.kitty, &args, &self.env)
            .map_err(|failed| error(spawn_message(&failed, &programs.kitty)))?;
        Ok(Opened::new("opencode-kitty", None))
    }

    fn focus_agy(&self, row: &Row) -> Result<Opened, OpenError> {
        let source_dir = row.hidden.source_dir.as_deref().filter(|folder| !folder.is_empty());
        let KittyTools { home, proc_dir, start_of, .. } = &self.kitty_tools;
        let focus = focus_agy_in_kitty(
            source_dir.unwrap_or(&self.agy_records_dir),
            row.text(key::EXTERNAL_ID),
            proc_dir,
            |record, id| valid_agy_record(record, id, home),
            start_of,
            |args: &[&str]| (self.agy_kitty)(args),
        )?;
        Ok(Opened::focused("antigravity-kitty-focus", focus))
    }

    fn focus_pi(&self, row: &Row) -> Result<Opened, OpenError> {
        let (id, folder) = (row.text(key::EXTERNAL_ID), &self.pi_records_dir);
        let KittyTools { proc_dir, start_of, .. } = &self.kitty_tools;
        if self.platform.is_windows() {
            let start = |program: &str, args: &[&str]| (self.start)(program, args, &self.env);
            focus_pi_in_windows_terminal(folder, id, start_of, &self.mcode.find_executable, start)?;
            return Ok(Opened::new("pi-wt-focus", None));
        }
        let focus = focus_pi_in_kitty(folder, id, proc_dir, start_of, |args: &[&str]| (self.kitty)(args))?;
        Ok(Opened::focused("pi-kitty-focus", focus))
    }

    fn focus_mcode(&self, row: &Row) -> Result<Opened, OpenError> {
        let id = row.text(key::EXTERNAL_ID);
        if self.platform.is_windows() {
            focus_mcode_in_windows_terminal(id, &self.mcode)?;
            return Ok(Opened::new("mcode-wt-focus", None));
        }
        let kitty = |args: &[&str]| (self.kitty)(args);
        let focus = focus_mcode_in_kitty(&self.mcode.records_dir, id, &self.kitty_tools, kitty)?;
        Ok(Opened::focused("mcode-kitty-focus", focus))
    }

    /// A Codex or Claude app: only the link that ASB itself makes from the ID of the session.
    fn open_link(&self, row: &Row, request: &OpenRequest) -> Result<Opened, OpenError> {
        let (provider, link) = (row.text(key::PROVIDER), row.text(key::APP_DEEP_LINK));
        if !row.flag(key::CAN_OPEN) || !is_own_link(row, link) {
            return Err(error(NO_LINK));
        }
        let token = &request.activation_token;
        if !request.launcher.is_empty() {
            let launcher = validate_source_launcher(&Units::from(&*request.launcher), Platform::CURRENT)
                .map_err(|failed| error(failed.to_string()))?
                .to_string_lossy();
            let env = opener_env(token, &self.env, self.platform);
            let scoped = scoped_command(&launcher, &[link], &env, Platform::CURRENT);
            let args: Vec<&str> = scoped.args.iter().map(String::as_str).collect();
            (self.start)(&scoped.command, &args, &env)
                .map_err(|failed| error(spawn_message(&failed, &scoped.command)))?;
            let raise = self.raise_app(&AppQuery { launcher: &launcher, provider, link_type: "" });
            return Ok(Opened::new(format!("{provider}-source-launcher"), raise));
        }
        let method = if provider == "codex" {
            open_thread_in_codex(link, self.platform, &self.run_opener, token)?
        } else {
            let (provider, app_deep_link) = (provider.to_owned(), link.to_owned());
            let thread = Thread { provider, app_deep_link, ..Thread::default() };
            open_claude_thread(&thread, self.platform, &self.run_opener, token)?
        };
        Ok(Opened::new(method, self.raise_app(&AppQuery { launcher: "", provider, link_type: "" })))
    }
}

/// `^ses_[A-Za-z0-9]{1,64}$`
fn is_open_code_id(id: &str) -> bool {
    id.strip_prefix("ses_")
        .is_some_and(|id| (1..=64).contains(&id.len()) && id.bytes().all(|byte| byte.is_ascii_alphanumeric()))
}

/// The rule of the scan for a row that opens in kitty, checked again: a changed row never starts a program.
fn opens_in_kitty(row: &Row) -> bool {
    !row.flag(key::REMOTE)
        && !row.flag(key::ARCHIVED)
        && is_open_code_id(row.text(key::EXTERNAL_ID))
        && path::is_absolute(row.text(key::CWD))
}

fn is_own_link(row: &Row, link: &str) -> bool {
    let external_id = row.text(key::EXTERNAL_ID);
    match row.text(key::PROVIDER) {
        "codex" => {
            let id = if external_id.is_empty() { row.text(key::ID) } else { external_id };
            is_uuid(id) && link.strip_prefix("codex://threads/") == Some(id)
        }
        CLAUDE => {
            let is_local = external_id.strip_prefix("local_").is_some_and(is_uuid)
                && link.strip_prefix("claude://code/continue?session=") == Some(external_id);
            is_local || (!link.is_empty() && link == claude_remote_deep_link(external_id))
        }
        _ => false,
    }
}

/// The lookup of `kitty` and `opencode`: `Loader::open_code_programs`.
pub type FindPrograms = Box<dyn Fn() -> LocalFuture<Result<Option<Rc<OpenCodePrograms>>, LoadError>>>;

/// Opens sessions.
pub struct Opener {
    tools: Arc<OpenTools>,
    find_programs: FindPrograms,
}

impl Opener {
    pub fn new(tools: OpenTools, find_programs: FindPrograms) -> Self {
        Self { tools: Arc::new(tools), find_programs }
    }

    /// Opens the session of a row (`openSwitchboardThread`). An error has the text for the user. A launcher or a terminal goes on without ASB; a system
    /// opener has 5 s.
    pub async fn open(&self, row: &Row, request: OpenRequest) -> Result<Opened, OpenError> {
        let via = request.via.as_deref();
        check_open_target(row, via)?;
        let is_kitty = via == Some("cli") || (via.is_none() && row.flag(key::OPENS_IN_KITTY));
        let programs = if is_kitty && row.text(key::PROVIDER) == "opencode" && self.tools.platform == Platform::Linux {
            (self.find_programs)().await.map_err(|failed| error(failed.message))?.as_deref().cloned()
        } else {
            None
        };
        let (tools, row) = (self.tools.clone(), row.clone());
        let work = spawn_blocking(move || tools.open(&row, &request, programs.as_ref()));
        work.await.unwrap_or_else(|failed| Err(error(failed.to_string())))
    }
}
