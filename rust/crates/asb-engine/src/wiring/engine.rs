//! The whole engine: the switchboard with the phone gateway, the machine group, the message relay, and the updater.
//! The command around it (the runtime record, the tray, the signals, and the exit) is not here.

use std::cell::{Cell, OnceCell, RefCell};
use std::io;
use std::net::SocketAddr;
use std::rc::Rc;
use std::sync::{Arc, mpsc};
use std::time::Duration;

use asb_bridge::relay::receipts::ForwardError;
use asb_bridge::relay::server::EngineCall;
use asb_core::activity::messages::Machine;
use asb_core::claude::registry::ClaudeRegistry;
use asb_core::claude::remote::ClaudeSources;
use asb_core::js::{self, Lossless};
use asb_core::machine_group::{AsbVersion, group_path};
use asb_core::memory_trim::{MemoryTrim, forget_malloc_env, resident_bytes, system_trim};
use asb_core::path;
use asb_core::platform::{Env, Platform};
use asb_core::platform_paths::{config_dir, state_dir};
use asb_core::positions::{PositionOptions, ReaderPositions, reader_positions_path, reader_sections};
use asb_core::process::{RunOptions, run_command};
use asb_core::program::log_error;
use asb_core::requests::RequestKind;
use asb_core::row::local_machine_name;
use tokio::sync::Mutex;
use tokio::task::{spawn_blocking, spawn_local};
use tokio::time::Instant;

use super::{BoardParts, RunBridge, Switchboard, SwitchboardOptions};
use crate::HttpError;
use crate::coverage::{CliCall, CliRun};
use crate::gateway::{Device, Gateway, GatewayOptions, PhoneEvents, ReferenceScopes, host_name};
use crate::group::{GroupOptions, MachineGroup, MemberClient, NetworkClient, Reply};
use crate::http::tls::web_client;
use crate::questions::{RequestStore, SOCKET_GRACE};
use crate::relay::{BindRequest, MemberRelay, RelayOptions, RelaySupervisor, TargetBinder};
use crate::snapshot::Invalidation;
use crate::sounds::Sound;
use crate::targets::Binding;
use crate::tasks::scan_work;
use crate::update::{MachineUpdate, UpdateOptions};
use crate::usage::{LocalFuture, fetch_rates};

/// The output limit of one run of `asb bridge`.
const MAX_BRIDGE_OUTPUT: usize = 4 * 1024 * 1024;

/// What the command `asb engine run` gives.
pub struct EngineOptions {
    /// The environment of the engine, also with the glibc settings of its start.
    pub env: Env,
    pub home: String,
    pub platform: Platform,
    /// 0 takes a free one, for tests: the gateway then has no port of this server.
    pub port: u16,
    /// The folder of the ASB package.
    pub root: String,
    pub asb: AsbVersion,
    /// The token of the ASB window and of `asb`. Never in a log, an error, or an argument.
    pub source_token: String,
    /// The program and its first arguments for `asb bridge`. A status blocks, so it runs in its own process.
    pub bridge_command: Vec<String>,
    pub play_sound: Option<Rc<dyn Fn(Sound)>>,
    /// The stop route of the server.
    pub on_stop: Rc<dyn Fn()>,
    /// The last changes to the options of each part, for tests.
    pub change_board: Box<dyn FnOnce(&mut SwitchboardOptions)>,
    pub change_gateway: Box<dyn FnOnce(&mut GatewayOptions)>,
    pub change_group: Box<dyn FnOnce(&mut GroupOptions)>,
    pub change_relay: Box<dyn FnOnce(&mut RelayOptions)>,
}

impl EngineOptions {
    pub fn new(env: &Env, home: &str, port: u16, root: &str, asb: AsbVersion) -> Self {
        Self {
            env: env.clone(),
            home: home.to_owned(),
            platform: Platform::CURRENT,
            port,
            root: root.to_owned(),
            asb,
            source_token: String::new(),
            bridge_command: Vec::new(),
            play_sound: None,
            on_stop: Rc::new(|| {}),
            change_board: Box::new(|_| {}),
            change_gateway: Box::new(|_| {}),
            change_group: Box::new(|_| {}),
            change_relay: Box::new(|_| {}),
        }
    }
}

/// The parts that the earlier ones use at a request.
#[derive(Default)]
struct Late {
    board: OnceCell<Switchboard>,
    gateway: OnceCell<Gateway>,
    relay: OnceCell<RelaySupervisor>,
}

impl Late {
    fn invalidate(&self, reason: &str, change: Invalidation) {
        if let Some(board) = self.board.get() {
            board.server().invalidate_dashboard(reason, change);
        }
    }

    /// The check goes on alone.
    fn check_relay(&self) {
        if let Some(relay) = self.relay.get() {
            drop(relay.check());
        }
    }

    fn is_on(&self, switch: fn(&Gateway) -> bool) -> bool {
        self.gateway.get().is_some_and(switch)
    }
}

/// A switch of Preferences > Phone, or a phone, changed.
struct SwitchEvents {
    late: Rc<Late>,
    group: MachineGroup,
    requests: RequestStore,
    claude: Arc<asb_core::claude::desktop::ClaudeReader>,
}

impl PhoneEvents for SwitchEvents {
    fn phone_paired(&self, device: Rc<Device>) -> LocalFuture<()> {
        let group = self.group.clone();
        Box::pin(async move { group.phone_paired((&*device).into()).await })
    }

    fn phone_revoked(&self, id: String) -> LocalFuture<()> {
        let group = self.group.clone();
        Box::pin(async move { group.phone_revoked(&id).await })
    }

    /// The reader has the question text only while the switch is on, and a change makes the rows again.
    fn send_text(&self, is_on: bool) {
        if self.claude.use_question_text(is_on) {
            self.late.invalidate("phone-text", Invalidation::HARD);
        }
    }

    fn answer(&self, is_on: bool) {
        if !is_on {
            self.requests.close_all(Some(RequestKind::Question));
        }
        self.late.check_relay();
    }

    fn approve(&self, is_on: bool) {
        if !is_on {
            self.requests.close_all(Some(RequestKind::Approval));
        }
    }

    /// The rows get or lose `canMessage`.
    fn message(&self, _is_on: bool) {
        self.late.check_relay();
        self.late.invalidate("phone-message", Invalidation::HARD);
    }
}

/// The switchboard as the binder of the relay.
struct LateBinder(Rc<Late>);

impl TargetBinder for LateBinder {
    fn bind(&self, request: BindRequest) -> LocalFuture<Result<Binding, &'static str>> {
        match self.0.board.get() {
            Some(board) => board.bind(request),
            None => Box::pin(async { Err("") }),
        }
    }
}

/// The engine for the relay: the homes and the remote peers, the messages for a member, and the receipts. A reply that is not 2xx is an error.
fn relay_engine(late: Rc<Late>) -> EngineCall {
    Rc::new(move |path, body| {
        let late = late.clone();
        Box::pin(async move {
            let (board, relay) = late.board.get().zip(late.relay.get()).ok_or(ForwardError::Other)?;
            let body = body.unwrap_or(Lossless::Null);
            let reply = match path {
                "/api/relay/homes" => {
                    let sources = board.sources().await.map_err(|_| ForwardError::Other)?;
                    return relay.homes(sources).await.map_err(|_| ForwardError::Other);
                }
                "/api/relay/remote-peers" => return Ok(relay.remote_peers()),
                "/api/relay/send" => relay.send(body).await,
                _ => {
                    let server = board.server().clone();
                    relay.send_receipt(body, move |id, reason| server.message_dropped(id, reason)).await
                }
            };
            if (200..300).contains(&reply.status) {
                Ok(reply.body)
            } else {
                Err(ForwardError::HttpStatus(reply.status))
            }
        })
    })
}

/// Gives memory back to the system some seconds after a scan.
fn memory_trim() -> Box<dyn Fn()> {
    let Some(trim) = system_trim() else { return Box::new(|| {}) };
    let (start, state) = (Instant::now(), Rc::new(RefCell::new(MemoryTrim::of_system(Some(trim)))));
    let now_ms = move || start.elapsed().as_secs_f64() * 1000.0;
    Box::new(move || {
        let Some(wait_ms) = state.borrow_mut().scan_ended(now_ms()) else { return };
        let state = state.clone();
        spawn_local(async move {
            tokio::time::sleep(Duration::from_secs_f64(wait_ms / 1000.0)).await;
            state.borrow_mut().run(now_ms(), resident_bytes, trim);
        });
    })
}

/// Runs `asb bridge` with the environment of the engine.
fn bridge_runner(command: Vec<String>, env: Env) -> RunBridge {
    Rc::new(move |CliCall { args, timeout, env: more }| {
        let (command, mut env) = (command.clone(), env.clone());
        env.extend(more);
        let run = move || {
            let [program, first @ ..] = &command[..] else { return CliRun::default() };
            let args: Vec<&str> = first.iter().chain(&args).map(String::as_str).collect();
            let options = RunOptions {
                env: Some(&env),
                timeout: Some(timeout),
                max_buffer: MAX_BRIDGE_OUTPUT,
                windows_hide: true,
                ..RunOptions::default()
            };
            match run_command(program, &args, &options) {
                Ok(output) => CliRun { code: Some(0), stdout: output.stdout, stderr: output.stderr },
                Err(error) => CliRun { code: error.exit_code, stdout: error.stdout, stderr: error.stderr },
            }
        };
        Box::pin(async move { spawn_blocking(run).await.map_err(io::Error::other) })
    })
}

struct Parts {
    port: u16,
    board: Switchboard,
    gateway: Gateway,
    group: MachineGroup,
    relay: RelaySupervisor,
    update: MachineUpdate,
    client: Rc<dyn MemberClient>,
    positions: Arc<ReaderPositions>,
    /// Gives the key of the positions one time.
    positions_key: RefCell<Option<mpsc::Sender<Option<Vec<u8>>>>>,
    machine_id: Rc<RefCell<String>>,
    scopes: Rc<RefCell<Option<ReferenceScopes>>>,
    address: Cell<Option<SocketAddr>>,
    /// The start holds it: a stop waits for the end of the step that runs.
    starting: Mutex<()>,
    is_stopping: Cell<bool>,
    stop_step: Cell<&'static str>,
}

/// The engine. A copy is the same one. It needs a `LocalSet`.
#[derive(Clone)]
pub struct Engine(Rc<Parts>);

impl Engine {
    /// Makes the parts. Nothing runs before `start`.
    pub fn new(options: EngineOptions) -> io::Result<Self> {
        let EngineOptions { mut env, home, platform, port, root, asb, source_token, bridge_command, .. } = options;
        // The relay and the apps that ASB opens get only the values of the user.
        forget_malloc_env(&mut env);
        let host_name = host_name().unwrap_or_default();
        let late: Rc<Late> = Rc::default();
        let client: Rc<dyn MemberClient> = Rc::new(NetworkClient::default());
        let update = MachineUpdate::new(UpdateOptions::new(asb.clone(), &root, &env, platform, &home));
        let changed = late.clone();
        let mut group = GroupOptions {
            on_change: Box::new(move || {
                changed.invalidate("peer-sessions", Invalidation::SOFT);
                changed.check_relay();
            }),
            client: client.clone(),
            updater: Some(Rc::new(update.clone())),
            ..GroupOptions::new(&group_path(&env, platform, &home), asb.clone(), &local_machine_name(&host_name))
        };
        (options.change_group)(&mut group);
        let group = MachineGroup::new(group);

        let (claude_registry, claude) = (Arc::<ClaudeRegistry>::default(), ClaudeSources::default());
        let (state, config) = (state_dir(&env, platform, &home), config_dir(&env, platform, &home));

        let wanted = late.clone();
        let for_answers = Box::new(move || -> LocalFuture<bool> {
            let late = wanted.clone();
            Box::pin(async move {
                match late.board.get() {
                    Some(board) => board.has_phone_message_source().await,
                    None => false,
                }
            })
        });
        let binder = Rc::new(LateBinder(late.clone()));
        let mut relay = RelayOptions {
            env: env.clone(),
            platform,
            ..RelayOptions::new(
                &home,
                relay_engine(late.clone()),
                Rc::new(group.clone()),
                client.clone(),
                binder,
                claude_registry.clone(),
                for_answers,
            )
        };
        (options.change_relay)(&mut relay);
        let relay = RelaySupervisor::new(relay);
        let _ = late.relay.set(relay.clone());

        let requests = RequestStore::new(Arc::new(js::now_ms), SOCKET_GRACE);
        let mut gateway = GatewayOptions {
            platform,
            files_dir: Some(path::join(&[&state, "phone-files"])),
            peer: Some(Rc::new(group.clone())),
            events: Rc::new(SwitchEvents {
                late: late.clone(),
                group: group.clone(),
                requests: requests.clone(),
                claude: claude.local.clone(),
            }),
            ..GatewayOptions::new(port, &asb.version, &host_name, env.clone(), &home)
        };
        (options.change_gateway)(&mut gateway);
        let gateway = Gateway::new(gateway).map_err(io::Error::other)?;
        let _ = late.gateway.set(gateway.clone());

        let parts = BoardParts {
            claude_registry,
            group: group.clone(),
            relay: Rc::new(relay.clone()),
            phone: Rc::new(gateway.clone()),
            run_bridge: bridge_runner(bridge_command, env.clone()),
        };
        let mut board = SwitchboardOptions::new(&env, &home, &root, asb, parts)?;
        board.claude = claude;
        let (positions_key, key) = mpsc::channel();
        let file = reader_positions_path(&env, platform, &home);
        let positions = PositionOptions {
            platform,
            // A stopped engine gives no key.
            ..PositionOptions::new(file, move || key.recv().ok().flatten())
        };
        let positions = Arc::new(ReaderPositions::new(positions, reader_sections(&board.codex, &board.claude)));

        let machine_id: Rc<RefCell<String>> = Rc::default();
        let scopes: Rc<RefCell<Option<ReferenceScopes>>> = Rc::default();
        let (own_id, own_group, own_scopes) = (machine_id.clone(), group.clone(), scopes.clone());
        let switch = |read: fn(&Gateway) -> bool| -> Rc<dyn Fn() -> bool> {
            let late = late.clone();
            Rc::new(move || late.is_on(read))
        };
        let phones = gateway.clone();
        board.source_token = source_token;
        board.platform = platform;
        board.saved_list_file = path::join(&[&state, "last-list.json"]);
        board.layout_file = path::join(&[&config, "layout.json"]);
        board.fetch_rates = fetch_rates(web_client(&env).map_err(io::Error::other)?);
        board.play_sound = options.play_sound;
        board.machine = Rc::new(move || Machine { machine_id: own_id.borrow().clone(), name: own_group.self_name() });
        board.reference_scopes = Rc::new(move || own_scopes.borrow().clone());
        board.positions = Some(positions.clone());
        board.on_scan_done = memory_trim();
        board.requests = requests;
        board.devices = Rc::new(move || {
            let gateway = phones.clone();
            Box::pin(async move { gateway.devices().await })
        });
        board.answer_ready = switch(Gateway::answer_ready);
        board.approve_ready = switch(Gateway::approve_ready);
        board.message_ready = switch(Gateway::message_ready);
        board.send_text_ready = switch(Gateway::send_text_ready);
        board.on_stop = options.on_stop;
        (options.change_board)(&mut board);
        let board = Switchboard::new(board);
        let _ = late.board.set(board.clone());

        group.set_gateway(Rc::new(gateway.clone()));
        group.set_server(Rc::new(board.clone()));
        let coverage = board.coverage().clone();
        let bridge = Box::new(move || -> Reply {
            let coverage = coverage.clone();
            Box::pin(async move { Ok(coverage.report().await) })
        });
        group.set_relay(MemberRelay { relay: relay.clone(), bridge });
        Ok(Self(Rc::new(Parts {
            port,
            board,
            gateway,
            group,
            relay,
            update,
            client,
            positions,
            positions_key: RefCell::new(Some(positions_key)),
            machine_id,
            scopes,
            address: Cell::default(),
            starting: Mutex::default(),
            is_stopping: Cell::default(),
            stop_step: Cell::new("startup"),
        })))
    }

    pub fn board(&self) -> &Switchboard {
        &self.0.board
    }

    pub fn gateway(&self) -> &Gateway {
        &self.0.gateway
    }

    pub fn group(&self) -> &MachineGroup {
        &self.0.group
    }

    pub fn relay(&self) -> &RelaySupervisor {
        &self.0.relay
    }

    /// The address of the loopback server, after `start`.
    pub fn address(&self) -> Option<SocketAddr> {
        self.0.address.get()
    }

    /// A stop began.
    pub fn is_stopping(&self) -> bool {
        self.0.is_stopping.get()
    }

    /// The step of the stop that runs now, for the log of a stop that takes too long.
    pub fn stop_step(&self) -> &'static str {
        self.0.stop_step.get()
    }

    /// Starts the parts, and ends early after a call of `stop`. Only a server that cannot listen is an error; the caller then calls `stop`. After it
    /// comes the runtime record, and then `finish_update`.
    pub async fn start(&self) -> io::Result<()> {
        let Parts { board, gateway, group, relay, .. } = &*self.0;
        let _starting = self.0.starting.lock().await;
        // The identity comes before the listen: a phone that reads right after it gets rows with a machine ID, which are the keys of its rows.
        let machine_id = gateway.identity().await;
        self.0.machine_id.replace(machine_id.clone());
        let key = gateway.reader_positions_key().await.map(|key| key.to_vec());
        if let Some(sender) = self.0.positions_key.take() {
            let _ = sender.send(key);
        }
        let positions = self.0.positions.clone();
        // The first scan waits for this work.
        scan_work(move || positions.ready());
        if !machine_id.is_empty() {
            self.0.scopes.replace(gateway.reference_scopes().await);
        }
        if self.is_stopping() {
            return Ok(());
        }
        self.0.address.set(Some(board.server().listen(self.0.port).await?));
        if self.is_stopping() {
            return Ok(());
        }
        let no_phones = |error: &str| log_error(&format!("Cannot start ASB phone access: {error}"));
        match gateway.start().await {
            Ok(status) if status.error.is_empty() => {}
            Ok(status) => no_phones(&status.error),
            Err(error) => no_phones(&error.message),
        }
        if self.is_stopping() {
            return Ok(());
        }
        if let Err(HttpError { message, .. }) = group.start().await {
            log_error(&format!("Cannot start the ASB machine group: {message}"));
        }
        if self.is_stopping() {
            return Ok(());
        }
        board.start_usage();
        // The first check goes on alone, and writes its own error.
        drop(relay.start());
        Ok(())
    }

    /// The end of a machine update in the first engine after it, and the programs of the other systems for the next one. It goes on alone.
    pub fn finish_update(&self) {
        let (update, board) = (self.0.update.clone(), self.0.board.clone());
        spawn_local(async move {
            let refresh =
                async { board.coverage().update_old().await.map_err(|error| HttpError::new(500, error.to_string())) };
            if let Err(error) = update.refresh_bridge(refresh).await {
                log_error(&format!("ASB cannot update ASB Bridge: {}", error.message));
            }
        });
        self.0.update.keep_systems(Rc::new(self.0.group.clone()), self.0.client.clone());
    }

    /// Stops the engine after the step of the start that runs. `before_close` ends the tray and removes the runtime record, after the saves. The error
    /// is the one of the gateway; each other part stops first.
    pub async fn stop(&self, before_close: impl Future<Output = ()>) -> io::Result<()> {
        let Parts { board, gateway, group, relay, positions, stop_step, .. } = &*self.0;
        self.0.is_stopping.set(true);
        let _starting = self.0.starting.lock().await;
        // The positions of an engine that did not start wait for no key.
        self.0.positions_key.take();
        stop_step.set("usage ledger save");
        board.stop_usage().await;
        stop_step.set("reader positions save");
        let positions = positions.clone();
        let _ = spawn_blocking(move || positions.flush()).await;
        stop_step.set("tray stop");
        before_close.await;
        let closed = board.close();
        board.server().close_all_connections();
        stop_step.set("relay stop");
        relay.stop().await;
        stop_step.set("machine links stop");
        group.stop().await;
        stop_step.set("phone access stop");
        let stopped = gateway.stop().await;
        stop_step.set("server close");
        closed.await;
        stop_step.set("none");
        stopped.map_err(io::Error::other)
    }
}
