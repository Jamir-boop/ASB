//! The relay and the update between machines on `127.0.0.1`, with the real group, gateway, and TLS (`test/machine-link.test.mjs`).

use asb_core::machine_group::AsbVersion;
use asb_engine::board::Board;
use asb_engine::gateway::{AddressKind, Gateway, GatewayOptions, PhoneAddress};
use asb_engine::group::version::MAX_PACKAGE_BYTES;
use asb_engine::group::{GroupOptions, GroupServer, GroupUpdater, MachineGroup, NetworkClient};
use asb_engine::relay::checks::Outcome;
use asb_engine::update::{MachineUpdate, UpdateOptions};

use super::update::{Updater, asb, build, install, programs};
use super::*;
use crate::http::free_port;

const LOOPBACK: &str = "127.0.0.1";

/// A server with no rows.
struct EmptyServer(MachineGroup);

impl GroupServer for EmptyServer {
    fn dashboard(&self, _force: bool) -> LocalFuture<Result<(), HttpError>> {
        self.0.merge(&mut Board::default());
        ready(Ok(()))
    }
}

struct Machine {
    group: MachineGroup,
    gateway: Gateway,
    id: String,
    logs: Rc<RefCell<Vec<String>>>,
    _folder: TempDir,
}

impl Machine {
    async fn start(name: &str, version: AsbVersion, updater: Option<Rc<dyn GroupUpdater>>) -> Self {
        let folder = short_folder();
        let home = folder.path().to_str().unwrap();
        let env = env(&[
            ("HOME", home),
            ("XDG_CONFIG_HOME", &at(&folder, "config")),
            ("XDG_STATE_HOME", &at(&folder, "state")),
            ("XDG_RUNTIME_DIR", &at(&folder, "runtime")),
        ]);
        let logs: Rc<RefCell<Vec<String>>> = Rc::default();
        let lines = logs.clone();
        let group = MachineGroup::new(GroupOptions {
            address_ok: |_, _| true,
            log: Box::new(move |line| lines.borrow_mut().push(line.to_owned())),
            updater,
            ..GroupOptions::new(&at(&folder, "config/asb/group.json"), version, name)
        });
        let gateway = Gateway::new(GatewayOptions {
            list_addresses: Box::new(|| {
                Ok(vec![PhoneAddress { address: LOOPBACK.into(), interface: "lo".into(), kind: AddressKind::Lan }])
            }),
            peer: Some(Rc::new(group.clone())),
            ..GatewayOptions::new(9, "1.26.0", name, env, home)
        })
        .unwrap();
        group.set_gateway(Rc::new(gateway.clone()));
        group.set_server(Rc::new(EmptyServer(group.clone())));
        gateway.start().await.unwrap();
        // Something else can take a free port.
        let mut is_running = false;
        for _ in 0..5 {
            let settings = json!({ "enabled": true, "bindAddresses": [LOOPBACK], "port": free_port().await });
            is_running = gateway.update_settings(settings.into()).await.unwrap().running;
            if is_running {
                break;
            }
        }
        assert!(is_running);
        group.start().await.unwrap();
        let id = gateway.identity().await;
        Self { group, gateway, id, logs, _folder: folder }
    }

    async fn plain(name: &str) -> Self {
        Self::start(name, AsbVersion::default(), None).await
    }

    /// The other machines join the group of this one, and all are online here.
    async fn joined_by(&self, others: &[(&Self, &str)]) {
        for (other, name) in others {
            let link = self.group.invite().await.unwrap().link;
            other.group.join_group(&link, name).await.unwrap();
        }
        until("the members online", || {
            let pollers = self.group.pollers();
            pollers.len() == others.len() && pollers.iter().all(|poller| poller.state().is_online)
        })
        .await;
    }

    async fn fingerprint(&self) -> String {
        self.gateway.credentials().await.unwrap().fingerprint
    }

    /// Asks a member with the certificate of this machine.
    async fn ask(&self, other: &Self, path: &str, body: Option<Value>) -> (u16, Value) {
        let settings = other.gateway.status().await.unwrap();
        let address = asb_engine::http::Address { address: LOOPBACK.into(), kind: "lan".into() };
        let tls = self.group.tls().await.unwrap();
        let call = PeerCall::new(vec![address], settings.port, &other.fingerprint().await, path, tls);
        let call = body.map(|body| call.clone().post(body.into())).unwrap_or(call);
        let call = PeerCall { max_bytes: MAX_PACKAGE_BYTES, ..call };
        let reply = NetworkClient::default().request(call).await.unwrap();
        (reply.status, reply.body.to_value())
    }
}

/// The supervisor of this machine with a made-up relay program.
async fn relay_of(
    world: &World,
    machine: &Machine,
    port: u16,
    change: impl FnOnce(&mut RelayOptions),
) -> RelaySupervisor {
    let mut options =
        RelayOptions { group: Rc::new(machine.group.clone()), ..world.options(move |_| ChildPlan::port(port)) };
    change(&mut options);
    let relay = RelaySupervisor::new(options);
    let bridge = || -> asb_engine::group::Reply { ready(Ok(PeerReply::new(200, json!({ "bridge": "made-up" })))) };
    machine.group.set_relay(Rc::new(MemberRelay { relay: relay.clone(), bridge: Box::new(bridge) }));
    relay
}

/// A member whose relay writes each bound message.
async fn receiver(machine: &Machine) -> (World, FakeRelay) {
    let world = World::new(&[]);
    let now = world.now();
    world.binder.answers(move |request| Ok(binding(&request.message_id, now + 10_000)));
    let server = FakeRelay::new(&[("POST /deliver-bound", 200, json!({ "outcome": "submitted" }))]).await;
    relay_of(&world, machine, server.port, |_| {}).await.start().await;
    (world, server)
}

#[test]
fn an_exact_member_send_asks_a_member_with_no_relay_once_and_sends_another_one_a_resolve_and_a_deliver() {
    run(async {
        let (a, b, bare) =
            (Machine::plain("engine-a").await, Machine::plain("engine-b").await, Machine::plain("engine-c").await);
        a.joined_by(&[(&b, "engine-b"), (&bare, "engine-c")]).await;
        let (member, server) = receiver(&b).await;
        // The requests go over the network, and the client keeps them.
        let world = World::new(&[]);
        let network = Rc::new(NetworkClient::default());
        world.client.answer.replace(Rc::new(move |call| network.request(call)));
        let relay = relay_of(&world, &a, 1, |_| {}).await;
        let send = |machine: &Machine| ExactSend { identity: identity_of(&machine.id, &target()), ..exact_send(ID) };
        assert_eq!(relay.send_exact(send(&bare)).await, Outcome::NotSent("relay-unavailable"));
        let [call] = &world.client.take()[..] else { panic!("one request") };
        assert_eq!((&*call.path, machine_of(call)), ("/peer/v2/resolve-session", &*bare.id));
        assert!(!body_of(call).to_string().contains("hello"));
        assert_eq!(relay.send_exact(send(&b)).await, Outcome::Submitted);
        assert_eq!(world.client.take_paths(), ["/peer/v2/resolve-session", "/peer/v2/deliver"]);
        assert_eq!((member.binder.calls.borrow().len(), server.count()), (2, 1));
        let body = js::parse(&server.last().body).unwrap();
        // The certificate of the caller has this machine ID, else the member refuses the sender.
        assert_eq!(body["sender"], with(&exact_sender(), "machineId", &*a.id));
        assert_eq!(body["message"], exact_message(ID));
        // The other member routes of the relay.
        assert_eq!(a.ask(&b, "/peer/v1/bridge", None).await, (200, json!({ "bridge": "made-up" })));
        assert_eq!(a.ask(&b, "/peer/v1/peers", None).await, (200, json!({ "peers": [] })));
        let wrong = a.ask(&b, "/peer/v1/deliver", Some(json!({}))).await;
        assert_eq!(wrong, (400, json!({ "error": "Invalid relay request." })));
    });
}

#[test]
fn a_receipt_control_from_the_target_member_reaches_the_outbox_of_the_sending_task_once() {
    run(async {
        let (a, b, c) =
            (Machine::plain("engine-ra").await, Machine::plain("engine-rb").await, Machine::plain("engine-rc").await);
        a.joined_by(&[(&b, "engine-rb"), (&c, "engine-rc")]).await;
        let _receiver = receiver(&b).await;
        let world = World::new(&[]);
        let network = Rc::new(NetworkClient::default());
        world.client.answer.replace(Rc::new(move |call| network.request(call)));
        let writes: Rc<RefCell<Vec<Write>>> = Rc::default();
        let kept = writes.clone();
        let relay = relay_of(&world, &a, 1, move |options| {
            options.write_receipt = Some(Box::new(move |inbox, request, config_dir| {
                kept.borrow_mut().push((inbox, text_of(&request), config_dir));
                ready(Ok(()))
            }));
        })
        .await;
        let identity = identity_of(&b.id, &target());
        let reference = identity.reference.clone();
        assert_eq!(relay.send_exact(ExactSend { identity, ..exact_send(ID) }).await, Outcome::Submitted);
        // Another member and an unknown ID write nothing.
        let reply = |id: &str, outcome: Value| {
            let mut body = json!({ "api": 2, "msgId": id });
            body.as_object_mut().unwrap().extend(outcome.as_object().unwrap().clone());
            (200, body)
        };
        for (from, id) in [(&c, ID), (&b, ID2)] {
            let expired = reply(id, json!({ "outcome": "not-sent", "reason": "binding-expired" }));
            assert_eq!(from.ask(&a, "/peer/v2/deliver", Some(receipt_of(id, json!({})))).await, expired);
        }
        assert_eq!(*writes.borrow(), []);
        let submitted = reply(ID, json!({ "outcome": "submitted" }));
        assert_eq!(b.ask(&a, "/peer/v2/deliver", Some(receipt_of(ID, json!({})))).await, submitted);
        let request = json!({ "exactReceipt": { "runtimeSessionId": ID2, "pid": 4242, "procStart": "4242000", "reference": reference,
            "msgIds": [ID], "status": "delivered" } });
        let inbox = Some("/synthetic/run/4242.sock".to_owned());
        assert_eq!(*writes.borrow(), [(inbox, js::stringify(&request), "/synthetic/codex".to_owned())]);
    });
}

#[test]
fn a_member_installs_the_asb_of_another_member_over_the_member_connection() {
    const FILES: [&str; 5] = ["install.sh", "package.json", "scripts/asb-package.mjs", "src/build.txt", "uninstall.sh"];
    run(async {
        // A has a stamped copy of some runtime files; B has an older build and starts no updater.
        let system = asb_core::machine_update::program_system(&asb_engine::group::version::system_name()).unwrap();
        let (newer, older) = (asb("a", 2000), asb("b", 1000));
        let updaters = [Updater::user(newer.clone()), Updater::user(older.clone())];
        let root = install(updaters[0].folder.path(), &newer, &FILES, &programs(system, b"program"));
        let update = |updater: &Updater| -> Rc<dyn GroupUpdater> {
            let options = updater.options(updater.asb.clone());
            Rc::new(MachineUpdate::new(UpdateOptions {
                root: root.clone(),
                system: system.into(),
                files: &FILES,
                ..options
            }))
        };
        let a = Machine::start("engine-a", newer, Some(update(&updaters[0]))).await;
        let b = Machine::start("engine-b", older, Some(update(&updaters[1]))).await;
        let outsider = Machine::plain("outsider").await;
        a.joined_by(&[(&b, "engine-b")]).await;
        until("the hello of B", || a.group.pollers()[0].state().member.known_version().build == build("b")).await;

        // The two routes need the certificate of an active member, the right method, and an empty body.
        let (package, start) = ("/peer/v1/package", "/peer/v1/update");
        assert_eq!(outsider.ask(&a, package, None).await.0, 401);
        assert_eq!(outsider.ask(&a, start, Some(json!({}))).await.0, 401);
        assert_eq!(b.ask(&a, package, Some(json!({}))).await.0, 405);
        assert_eq!(b.ask(&a, start, None).await.0, 405);
        assert_eq!(b.ask(&a, start, Some(json!({ "extra": 1 }))).await.0, 400);
        for route in ["/phone/v1/package", "/phone/v1/update", "/api/group/update"] {
            assert_eq!(b.ask(&a, route, Some(json!({}))).await.0, 404, "{route}");
        }
        let (status, body) = b.ask(&a, &format!("{package}?system={system}"), None).await;
        let archive = format!("programs/{system}.tar.gz");
        let files = body["files"].as_array().unwrap().iter().map(|file| file["path"].as_str().unwrap());
        let wanted: Vec<&str> = FILES.into_iter().chain(["programs/sha256.json", &*archive]).collect();
        assert_eq!((status, files.collect::<Vec<_>>()), (200, wanted.clone()));
        // D-28: a 1.x member that sends no system.
        assert_eq!(b.ask(&a, package, None).await.0, 409);
        // A is newer than B, so A does not take the ASB of B.
        assert_eq!(b.ask(&a, start, Some(json!({}))).await.0, 409);
        assert!(updaters.iter().all(|updater| updater.started.borrow().is_empty()));

        let newest = a.group.update(&a.id).await.map(drop).unwrap_err();
        assert_eq!((newest.status_code, newest.message), (409, units("This machine has the newest version.")));
        let status = a.group.update(&b.id).await.map(|status| status.json.to_value()).unwrap();
        let shown = status["members"].as_array().unwrap().iter();
        let shown: Value = shown.map(|member| json!([member["canUpdate"], member["update"]["state"]])).collect();
        assert_eq!(shown, json!([[true, "idle"], [true, "running"]]));
        until("the start of the updater", || !updaters[1].started.borrow().is_empty()).await;
        let folder = format!("{}/{}", updaters[1].directory, build("a"));
        let commands = updaters[1].started.take();
        assert_eq!((commands.len(), &commands[0].program), (1, &format!("{folder}/program/1000000/asb")));
        assert!(updaters[0].started.borrow().is_empty());
        for file in wanted {
            let (written, sent) = (format!("{folder}/package/{file}"), format!("{root}/{file}"));
            assert!(fs::read(written).unwrap() == fs::read(sent).unwrap(), "{file}");
        }
        let status = b.group.status().await.map(|status| status.json.to_value()).unwrap();
        assert_eq!(status["self"]["update"]["state"], "running");
        assert_eq!(a.ask(&b, "/peer/v1/hello", None).await.1["update"]["state"], "running");
        assert_eq!((a.logs.take(), b.logs.take()), (vec![], vec![]));
    });
}
