//! The member routes with a made-up group. The checks of the group itself are tests of the machine group.

use asb_core::phone_files::MAX_FILE_BYTES;
use asb_core::usage::buckets::Period;
use asb_engine::http::{Address, KeptConnections, MemberCall, request_member};
use asb_engine::usage::LocalFuture;

use super::*;

const MEMBER: &str = "member";
const STRANGER: &str = "good";

fn pin(name: &str) -> String {
    tls::fingerprint(&identity(&[name]).chain[0])
}

/// A group whose functions write down their arguments and give `reply` or `text`.
struct Group {
    routes: Vec<OptionalRoute>,
    members: RefCell<Vec<String>>,
    removed: RefCell<Vec<String>>,
    phones: RefCell<Vec<GroupPhone>>,
    engines: RefCell<Vec<GroupEngine>>,
    calls: RefCell<Vec<Value>>,
    reply: RefCell<Result<PeerReply, HttpError>>,
    text: RefCell<TextReply>,
}

impl Group {
    fn new(routes: &[OptionalRoute]) -> Rc<Self> {
        Rc::new(Self {
            routes: routes.to_vec(),
            members: RefCell::new(vec![pin(MEMBER)]),
            removed: RefCell::default(),
            phones: RefCell::default(),
            engines: RefCell::default(),
            calls: RefCell::default(),
            reply: RefCell::new(Ok(PeerReply::new(200, json!({ "ok": true })))),
            text: RefCell::new(TextReply { status: 200, etag: String::new(), body: "{}".into() }),
        })
    }

    fn answers<T: 'static>(&self, call: Value, reply: T) -> LocalFuture<T> {
        self.calls.borrow_mut().push(call);
        Box::pin(async { reply })
    }

    fn plain(&self, call: Value) -> LocalFuture<Result<PeerReply, HttpError>> {
        self.answers(call, self.reply.borrow().clone())
    }

    fn body(&self, call: Value) -> LocalFuture<Result<Lossless, HttpError>> {
        self.answers(call, self.reply.borrow().clone().map(|reply| reply.body))
    }

    fn long(&self, call: Value) -> LocalFuture<Result<TextReply, HttpError>> {
        self.answers(call, Ok(self.text.borrow().clone()))
    }

    fn calls(&self) -> Vec<Value> {
        std::mem::take(&mut self.calls.borrow_mut())
    }

    fn remove(&self, name: &str) {
        self.members.borrow_mut().retain(|own| *own != pin(name));
        self.removed.borrow_mut().push(pin(name));
    }
}

fn plain(value: Option<Lossless>) -> Value {
    value.map_or(json!("no JSON"), |value| value.to_value())
}

type Json = LocalFuture<Result<PeerReply, HttpError>>;
type Text = LocalFuture<Result<TextReply, HttpError>>;

impl PeerRoutes for Group {
    fn has(&self, route: OptionalRoute) -> bool {
        self.routes.contains(&route)
    }
    fn is_member(&self, caller: &str) -> bool {
        self.members.borrow().iter().any(|own| own == caller)
    }
    fn is_removed(&self, caller: &str) -> bool {
        self.removed.borrow().iter().any(|own| own == caller)
    }
    fn phones(&self) -> Vec<GroupPhone> {
        self.phones.borrow().clone()
    }
    fn engines(&self) -> Vec<GroupEngine> {
        self.engines.borrow().clone()
    }
    fn seen(&self, caller: String, query: Vec<(String, String)>) -> LocalFuture<()> {
        self.answers(json!(["seen", caller, query]), ())
    }
    fn hello(&self) -> LocalFuture<Result<Lossless, HttpError>> {
        self.body(json!(["hello"]))
    }
    fn group(&self) -> LocalFuture<Result<Lossless, HttpError>> {
        self.body(json!(["group"]))
    }
    fn sessions(&self, if_none_match: Option<String>) -> Text {
        self.long(json!(["sessions", if_none_match]))
    }
    fn peers(&self) -> Json {
        self.plain(json!(["peers"]))
    }
    fn join(&self, value: Lossless, caller: String) -> Json {
        self.plain(json!(["join", value.to_value(), caller]))
    }
    fn leave(&self, caller: String) -> Json {
        self.plain(json!(["leave", caller]))
    }
    fn deliver(&self, value: Option<Lossless>, caller: String) -> Json {
        self.plain(json!(["deliver", plain(value), caller]))
    }
    fn bridge(&self) -> Json {
        self.plain(json!(["bridge"]))
    }
    fn activity(&self, period: Period) -> Text {
        self.long(json!(["activity", period.name()]))
    }
    fn chat(&self, request: ChatRequest) -> Json {
        self.plain(json!(["chat", request.thread_id, request.tools, request.before, request.limit, request.board]))
    }
    fn message(&self, value: Option<Lossless>, caller: String) -> Json {
        self.plain(json!(["message", plain(value), caller]))
    }
    fn answer(&self, value: Lossless) -> Json {
        self.plain(json!(["answer", value.to_value()]))
    }
    fn package(&self, query: Vec<(String, String)>) -> Text {
        self.long(json!(["package", query]))
    }
    fn update(&self, caller: String) -> Json {
        self.plain(json!(["update", caller]))
    }
    fn resolve_exact(&self, value: Option<Lossless>, caller: String) -> Json {
        self.plain(json!(["resolve", plain(value), caller]))
    }
    fn deliver_exact(&self, value: Option<Lossless>, caller: String) -> Json {
        self.plain(json!(["deliver exact", plain(value), caller]))
    }
    fn board(&self, value: Option<Lossless>, caller: String) -> Json {
        self.plain(json!(["board", plain(value), caller]))
    }
    fn board_pull(&self, since_ms: i64, caller: String) -> Json {
        self.plain(json!(["pull", since_ms, caller]))
    }
}

async fn with_group(routes: &[OptionalRoute]) -> (Fixture, Rc<Group>) {
    let group = Group::new(routes);
    let peer = group.clone();
    let f = fixture(Setup { change: Box::new(|options| options.peer = Some(peer)), ..Setup::default() }).await;
    (f, group)
}

impl Fixture {
    /// A request of a machine with this certificate; an empty name is no certificate.
    async fn peer(&self, method: &'static str, path: &str, name: &str, body: Option<Value>) -> Got {
        let member = (!name.is_empty()).then_some(name);
        let body = body.map(|body| body.to_string().into_bytes());
        self.ask(&format!("/peer/{path}"), Ask { method: Some(method), member, body, ..Ask::default() }).await
    }
}

const NOT_IN_GROUP: &str = "This machine is not in the group.";
const REMOVED: &str = "This machine was removed from the group.";

#[test]
fn hello_lists_the_group_engines_with_the_live_values_of_this_engine_also_for_a_phone_paired_on_another_member() {
    local(async {
        let (f, group) = with_group(&[]).await;
        let fingerprint = f.gateway.status().await.unwrap().fingerprint;
        let engine = |name: &str, fingerprint: &str, port, address: &str| GroupEngine {
            machine_id: fingerprint[..16].into(),
            name: name.into(),
            port,
            fingerprint: fingerprint.into(),
            // The order of the keys is the one of the group.
            addresses: json!([{ "address": address, "kind": "zerotier" }]).into(),
        };
        // The saved member entry of this engine is old; hello gives the listening addresses and the port of now.
        let other = "b".repeat(64);
        group.engines.replace(vec![
            engine("debian", &fingerprint, 4999, "192.168.1.10"),
            engine("homeLP", &other, 4630, "10.147.0.2"),
        ]);
        let shared = "s".repeat(43);
        let phone = GroupPhone { device_id: "shared-phone".into(), name: "Pixel".into(), token_hash: sha256(&shared) };
        group.phones.replace(vec![phone]);
        let own = f.hello(&f.token().await).await;
        let keys: Vec<&String> = own.as_object().unwrap().keys().collect();
        let wanted = "api asbVersion deviceId serverName addresses port machineId engines sendText answer approve message chatTools files";
        assert_eq!(keys, wanted.split(' ').collect::<Vec<_>>());
        assert_eq!(own["machineId"], json!(fingerprint[..16]));
        let live = json!([{ "kind": "lan", "address": LOOPBACK }]);
        let far = json!([{ "kind": "zerotier", "address": "10.147.0.2" }]);
        assert_eq!(
            own["engines"],
            json!([
                { "machineId": fingerprint[..16], "name": "debian", "port": f.port.get(), "fingerprint": fingerprint, "addresses": live },
                { "machineId": other[..16], "name": "homeLP", "port": 4630, "fingerprint": other, "addresses": far },
            ])
        );
        assert_eq!(own["engines"][1]["addresses"].to_string(), r#"[{"address":"10.147.0.2","kind":"zerotier"}]"#);
        let mut wanted = own;
        wanted["deviceId"] = json!("shared-phone");
        assert_eq!(f.hello(&shared).await, wanted);
    });
}

#[test]
fn a_group_phone_token_works_on_the_phone_routes_and_pairing_and_revoking_follow_the_group() {
    struct Events(RefCell<Vec<String>>);
    impl PhoneEvents for Events {
        fn phone_paired(&self, device: Rc<Device>) -> LocalFuture<()> {
            self.0.borrow_mut().push(format!("paired {}", device.id));
            Box::pin(async {})
        }
        fn phone_revoked(&self, id: String) -> LocalFuture<()> {
            self.0.borrow_mut().push(format!("revoked {id}"));
            Box::pin(async {})
        }
    }
    local(async {
        let plain = fixture(Setup::default()).await;
        assert_eq!(plain.ask("/peer/v1/hello", Ask::default()).await.both(), no_route());
        let (group, events) = (Group::new(&[]), Rc::new(Events(RefCell::default())));
        let own = (group.clone(), events.clone());
        let change = Box::new(|options: &mut GatewayOptions| {
            options.peer = Some(own.0);
            options.events = own.1;
        });
        let f = fixture(Setup { change, ..Setup::default() }).await;
        let (id, before) = f.pair("Before").await;
        let token = "t".repeat(43);
        let phone = GroupPhone { device_id: "abcdefabcdef".into(), name: "Shared".into(), token_hash: sha256(&token) };
        group.phones.replace(vec![phone]);
        assert_eq!(f.hello(&token).await["deviceId"], json!("abcdefabcdef"));
        assert_eq!(f.get("/phone/v1/dashboard", &token).await.status, 200);
        let seen = f.seen().remove(0);
        assert_eq!((&*seen.url, seen.header("x-asb-phone-device-name")), ("/api/dashboard?text=1", Some("Shared")));
        // The phone of the group is not a phone of this machine.
        assert_eq!(f.gateway.devices().await.unwrap().len(), 1);
        let after = f.pair("After").await;
        f.hello(&after.1).await;
        f.gateway.revoke_device(&id).await.unwrap();
        assert_eq!(
            *events.0.borrow(),
            [format!("paired {id}"), format!("paired {}", after.0), format!("revoked {id}")]
        );
        assert_eq!(f.get("/phone/v1/hello", &before).await.status, 401);
        // A phone token is not a member certificate.
        f.save(json!({ "sendText": true, "message": true })).await.unwrap();
        for path in ["/peer/v1/group", "/peer/v1/hello"] {
            assert_eq!(f.get(path, &after.1).await.both(), error(401, NOT_IN_GROUP));
        }
    });
}

#[test]
fn peer_routes_need_a_member_certificate_and_join_takes_any_certificate() {
    local(async {
        let (f, group) = with_group(&[]).await;
        for name in ["", STRANGER] {
            assert_eq!(f.peer("GET", "v1/hello", name, None).await.both(), error(401, NOT_IN_GROUP));
        }
        let refused = f.peer("POST", "v1/hello", STRANGER, None).await;
        assert_eq!((refused.both(), refused.header("allow")), (error(405, "Method not allowed."), Some("GET".into())));
        let join = json!({ "code": "x", "name": "laptop", "addresses": [{ "kind": "lan", "address": "127.0.0.9" }], "port": 4999 });
        assert_eq!(f.peer("POST", "v1/join", "", Some(join.clone())).await.both(), error(401, NOT_IN_GROUP));
        let with = |name: &str, value: Value| {
            let mut join = join.clone();
            join[name] = value;
            join
        };
        for body in [with("extra", json!(1)), with("code", json!(1)), with("name", Value::Null), json!({}), json!([])] {
            assert_eq!(
                f.peer("POST", "v1/join", STRANGER, Some(body)).await.both(),
                error(400, "Invalid join request.")
            );
        }
        assert!(group.calls().is_empty());
        // The group checks the code. Only the text of its 401 goes on, and it counts for the throttle; other replies go on as they are.
        let reply = |status, body| *group.reply.borrow_mut() = Ok(PeerReply::new(status, body));
        reply(401, json!({ "error": "This join code is not valid. Make a new invite.", "more": 1 }));
        let wrong = f.peer("POST", "v1/join", STRANGER, Some(join.clone())).await;
        assert_eq!(wrong.both(), error(401, "This join code is not valid. Make a new invite."));
        reply(409, json!({ "error": "Taken.", "suggestion": "DEBIAN-2" }));
        let taken = f.peer("POST", "v1/join", STRANGER, Some(join.clone())).await;
        assert_eq!(taken.both(), (409, json!({ "error": "Taken.", "suggestion": "DEBIAN-2" })));
        assert_eq!(group.calls(), vec![json!(["join", join, pin(STRANGER)]); 2]);
        // An error of the group shows nothing of itself.
        *group.reply.borrow_mut() = Err(HttpError::new(400, "private"));
        assert_eq!(f.peer("GET", "v1/group", MEMBER, None).await.both(), error(500, "ASB cannot answer."));
        // A member gets the member routes.
        reply(200, json!({ "left": true }));
        assert_eq!(f.peer("GET", "v1/group", MEMBER, None).await.both(), (200, json!({ "left": true })));
        assert_eq!(f.peer("GET", "v1/group", STRANGER, None).await.status, 401);
        let leave = |body| f.peer("POST", "v1/leave", MEMBER, Some(body));
        assert_eq!(leave(json!({ "x": 1 })).await.both(), error(400, "Invalid leave request."));
        assert_eq!(leave(json!({})).await.json(), json!({ "left": true }));
        assert_eq!(group.calls(), [json!(["group"]), json!(["group"]), json!(["leave", pin(MEMBER)])]);
        assert_eq!(f.gateway.credentials().await.unwrap().fingerprint, f.gateway.status().await.unwrap().fingerprint);
    });
}

#[test]
fn the_hello_query_goes_to_seen_with_the_caller_fingerprint_and_hello_answers_as_without_it() {
    local(async {
        let (f, group) = with_group(&[]).await;
        for (query, params) in [
            ("", json!([])),
            ("?a=lan%3A127.0.0.9&p=4998", json!([["a", "lan:127.0.0.9"], ["p", "4998"]])),
            ("?a=%E0%A4%A&p=1", json!([["a", "\u{fffd}%A"], ["p", "1"]])),
            ("?a=x&a=y", json!([["a", "x"], ["a", "y"]])),
        ] {
            let reply = f.peer("GET", &format!("v1/hello{query}"), MEMBER, None).await;
            assert_eq!(reply.both(), (200, json!({ "ok": true })));
            assert_eq!(group.calls(), [json!(["seen", pin(MEMBER), params]), json!(["hello"])]);
        }
    });
}

#[test]
fn the_member_chat_route_takes_thread_id_and_checked_chat_query_keys() {
    local(async {
        let (f, group) = with_group(&[OptionalRoute::Chat]).await;
        for (query, call) in [
            (
                "threadId=claude-desktop-code%3Alocal_x",
                json!(["chat", "claude-desktop-code:local_x", false, null, null, false]),
            ),
            ("threadId=x&tools=1", json!(["chat", "x", true, null, null, false])),
            ("threadId=x&tools=1&limit=5&before=abc%2B", json!(["chat", "x", true, "abc+", 5, false])),
            ("board=1&threadId=x", json!(["chat", "x", false, null, null, true])),
            ("threadId=", json!(["chat", "", false, null, null, false])),
        ] {
            assert_eq!(f.peer("GET", &format!("v1/chat?{query}"), MEMBER, None).await.status, 200, "{query}");
            assert_eq!(group.calls(), [call]);
        }
        for query in "board=1&threadId=x&board=1 threadId=x&board=0 tools=1 threadId=x&tools=0 threadId=x&tools= threadId=x&tools=1&tools=1 threadId=x&tools=true threadId=x&extra=1 threadId=x&before=%0A threadId=x&threadId=y"
            .split(' ')
        {
            let reply = f.peer("GET", &format!("v1/chat?{query}"), MEMBER, None).await;
            assert_eq!(reply.both(), error(400, "Invalid query."), "{query}");
        }
        assert!(group.calls().is_empty(), "no bad query reaches the chat");
    });
}

#[test]
fn a_removed_certificate_gets_410_on_the_member_routes_and_410_does_not_count_toward_the_throttle() {
    local(async {
        let (f, group) = with_group(&[]).await;
        group.remove(MEMBER);
        for (method, path) in [("GET", "v1/hello"), ("GET", "v1/group"), ("GET", "v1/sessions"), ("POST", "v1/leave")] {
            let reply = f.peer(method, path, MEMBER, (method == "POST").then(|| json!({}))).await;
            assert_eq!(reply.both(), error(410, REMOVED), "{path}");
        }
        for _ in 0..25 {
            assert_eq!(f.peer("GET", "v1/sessions", MEMBER, None).await.status, 410);
        }
        assert_eq!(f.peer("GET", "v1/hello", STRANGER, None).await.status, 401);
        assert!(group.calls().is_empty());
        // Join is the one route that a removed machine can ask: the group refuses it.
        *group.reply.borrow_mut() = Ok(PeerReply::new(409, json!({ "error": "This machine was removed." })));
        let join = json!({ "code": "x", "name": "laptop", "addresses": [], "port": 4999 });
        let again = f.peer("POST", "v1/join", MEMBER, Some(join)).await;
        assert_eq!(again.both(), error(409, "This machine was removed."));
    });
}

#[test]
fn a_non_member_certificate_counts_toward_the_throttle_on_peer_routes() {
    local(async {
        let (f, _) = with_group(&[]).await;
        let status = async || f.peer("GET", "v1/sessions", STRANGER, None).await.status;
        for _ in 0..20 {
            assert_eq!(status().await, 401);
        }
        assert_eq!(status().await, 429);
        f.advance(60_000);
        assert_eq!(status().await, 401);
    });
}

/// Also `the exact member routes exist only with their function, ...` for the version 2 of the relay.
#[test]
fn the_relay_member_routes_need_a_member_certificate_check_methods_and_take_up_to_2_mib_for_deliver() {
    local(async {
        let (f, group) = with_group(&[OptionalRoute::ResolveExact, OptionalRoute::DeliverExact]).await;
        for path in ["v1/deliver", "v2/resolve-session", "v2/deliver"] {
            assert_eq!(f.peer("POST", path, STRANGER, Some(json!({}))).await.status, 401);
            assert_eq!(f.peer("GET", path, MEMBER, None).await.status, 405);
        }
        assert_eq!(f.peer("GET", "v1/peers", STRANGER, None).await.status, 401);
        let listed = f.peer("GET", "v1/peers", MEMBER, None).await;
        assert_eq!((listed.status, listed.header("cache-control").as_deref()), (200, Some("no-store")));
        assert_eq!(f.peer("POST", "v1/peers", MEMBER, Some(json!({}))).await.status, 405);
        assert_eq!(group.calls(), [json!(["peers"])]);
        // A body above 64 KiB passes on deliver; the relay gets the caller's certificate fingerprint.
        *group.reply.borrow_mut() = Ok(PeerReply::new(403, json!({ "error": "The sender machine does not match." })));
        let large = json!({ "text": "x".repeat(1_500_000) });
        for (path, name) in [("v1/deliver", "deliver"), ("v2/deliver", "deliver exact")] {
            let reply = f.peer("POST", path, MEMBER, Some(large.clone())).await;
            assert_eq!(reply.both(), error(403, "The sender machine does not match."));
            assert!(group.calls() == [json!([name, large, pin(MEMBER)])], "{path}");
            let too_large = json!({ "text": "x".repeat(2 * 1024 * 1024) });
            assert_eq!(
                f.peer("POST", path, MEMBER, Some(too_large)).await.both(),
                error(413, "Request body too large.")
            );
        }
        let resolve = json!({ "api": 2 });
        f.peer("POST", "v2/resolve-session", MEMBER, Some(resolve.clone())).await;
        assert_eq!(group.calls(), [json!(["resolve", resolve, pin(MEMBER)])]);
        let too_large = json!({ "text": "x".repeat(70 * 1024) });
        assert_eq!(f.peer("POST", "v2/resolve-session", MEMBER, Some(too_large)).await.status, 413);
        // A body that is no JSON goes to the relay as such.
        let ask = Ask { method: Some("POST"), member: Some(MEMBER), body: Some(b"{".to_vec()), ..Ask::default() };
        f.ask("/peer/v1/deliver", ask).await;
        assert_eq!(group.calls(), [json!(["deliver", "no JSON", pin(MEMBER)])]);
        // Every other /peer/v2 path is not a route.
        for path in ["v2/capabilities", "v2/peers", "v2/hello", "v2/deliver/x", "v2/", "v1/deliver/", "v3/deliver"] {
            assert_eq!(f.peer("POST", path, MEMBER, Some(json!({}))).await.both(), no_route(), "{path}");
        }
        group.remove(MEMBER);
        for path in ["v2/resolve-session", "v2/deliver"] {
            assert_eq!(f.peer("POST", path, MEMBER, Some(json!({}))).await.status, 410);
        }
        assert!(group.calls().is_empty());
    });
}

/// An engine without the exact functions, the activity, the bridge, or the other new routes answers 404.
#[test]
fn a_route_exists_only_with_its_function_in_the_engine() {
    use OptionalRoute::*;
    let routes = [
        (Bridge, "GET", "v1/bridge"),
        (Activity, "GET", "v1/activity?period=7d"),
        (Chat, "GET", "v1/chat?threadId=x"),
        (Message, "POST", "v1/message"),
        (Message, "POST", "v1/files"),
        (Answer, "POST", "v1/answer"),
        (Package, "GET", "v1/package"),
        (Update, "POST", "v1/update"),
        (ResolveExact, "POST", "v2/resolve-session"),
        (DeliverExact, "POST", "v2/deliver"),
        (Board, "GET", "v2/board?since=0"),
        (Board, "POST", "v2/board"),
    ];
    local(async move {
        let (f, group) = with_group(&[]).await;
        let (g, _) = with_group(&[ResolveExact]).await;
        for (route, method, path) in routes {
            let body = || (method == "POST").then(|| json!({}));
            assert_eq!(f.peer(method, path, MEMBER, body()).await.both(), no_route(), "{path}");
            let is_there = g.peer(method, path, MEMBER, body()).await.status != 404;
            assert_eq!(is_there, route == ResolveExact, "{path}");
        }
        assert!(group.calls().is_empty());
    });
}

#[test]
fn the_answer_member_route_requires_a_current_member_certificate_not_a_phone_token() {
    local(async {
        let (f, group) = with_group(&[OptionalRoute::Answer]).await;
        let token = f.token().await;
        let id = "a".repeat(32);
        let body = |id: &str| json!({ "threadId": "codex:1", "answer": { "requestId": id, "answers": [{ "selected": ["A"] }] } });
        let post = async |name: &str, body: Value| {
            let member = (!name.is_empty()).then_some(name);
            let ask = Ask { method: Some("POST"), member, token: Some(&token), body: body_of(body), ..Ask::default() };
            f.ask("/peer/v1/answer", ask).await
        };
        assert_eq!(post("", body(&id)).await.status, 401);
        assert_eq!(post(STRANGER, body(&id)).await.status, 401);
        assert_eq!(f.peer("GET", "v1/answer", MEMBER, None).await.status, 405);
        for body in [body("bad"), json!({ "threadId": "codex:1" }), json!({ "answer": null }), json!([]), json!(1)] {
            assert_eq!(post(MEMBER, body).await.both(), error(400, "Invalid answer."));
        }
        assert!(group.calls().is_empty());
        assert_eq!(post(MEMBER, body(&id)).await.both(), (200, json!({ "ok": true })));
        assert_eq!(group.calls(), [json!(["answer", body(&id)])]);
        group.remove(MEMBER);
        assert_eq!(post(MEMBER, body(&id)).await.status, 410);
    });
}

#[test]
fn the_activity_member_route_needs_a_member_certificate_and_a_valid_period() {
    local(async {
        let (f, group) = with_group(&[OptionalRoute::Activity]).await;
        let body = json!({ "messages": [{ "id": "m-1" }], "usage": [] }).to_string();
        *group.text.borrow_mut() = TextReply { status: 200, etag: String::new(), body: body.clone() };
        for name in ["", STRANGER] {
            assert_eq!(f.peer("GET", "v1/activity?period=7d", name, None).await.status, 401);
        }
        let plain = f.peer("GET", "v1/activity?period=90d", MEMBER, None).await;
        assert_eq!((plain.status, plain.text(), plain.header("etag")), (200, body.clone(), None));
        assert_eq!(plain.header("vary").as_deref(), Some("Accept-Encoding"));
        let headers = vec![("accept-encoding", "gzip".into())];
        let zipped =
            f.ask("/peer/v1/activity?period=24h", Ask { member: Some(MEMBER), headers, ..Ask::default() }).await;
        assert_eq!((zipped.header("content-encoding").as_deref(), zipped.unzipped()), (Some("gzip"), body));
        for query in ["?period=all", ""] {
            assert_eq!(f.peer("GET", &format!("v1/activity{query}"), MEMBER, None).await.status, 200);
        }
        for period in ["91d", "1y", ""] {
            let reply = f.peer("GET", &format!("v1/activity?period={period}"), MEMBER, None).await;
            assert_eq!(reply.both(), error(400, "Invalid period."));
        }
        assert_eq!(f.peer("POST", "v1/activity?period=7d", MEMBER, Some(json!({}))).await.status, 405);
        assert_eq!(f.peer("GET", "v1/activity/thread?a=x&b=y", MEMBER, None).await.status, 404);
        assert_eq!(group.calls(), ["90d", "24h", "all", "7d"].map(|period| json!(["activity", period])));
    });
}

#[test]
fn the_sessions_route_gives_304_for_the_same_tag_and_gzip_when_the_member_accepts_it() {
    local(async {
        let (f, group) = with_group(&[]).await;
        let (tag, body) =
            (format!("\"{}\"", "a".repeat(64)), json!({ "api": 1, "rows": vec!["Shared row"; 50] }).to_string());
        *group.text.borrow_mut() = TextReply { status: 200, etag: tag.clone(), body: body.clone() };
        let get = async |name, value: &str| {
            let headers = vec![(name, value.to_owned())];
            f.ask("/peer/v1/sessions", Ask { member: Some(MEMBER), headers, ..Ask::default() }).await
        };
        let plain = f.peer("GET", "v1/sessions", MEMBER, None).await;
        assert_eq!((plain.status, plain.text(), plain.header("etag")), (200, body.clone(), Some(tag.clone())));
        let head = ["vary", "content-encoding", "cache-control"].map(|name| plain.header(name));
        assert_eq!(head, [Some("Accept-Encoding".into()), None, Some("no-store".into())]);
        let zipped = get("accept-encoding", "gzip").await;
        assert_eq!(zipped.header("content-encoding").as_deref(), Some("gzip"));
        assert_eq!((zipped.unzipped(), zipped.header("etag")), (body, Some(tag.clone())));
        *group.text.borrow_mut() = TextReply { status: 304, etag: tag.clone(), body: "not sent".into() };
        let cached = get("if-none-match", &tag).await;
        assert_eq!((cached.status, cached.text(), cached.header("etag")), (304, String::new(), Some(tag.clone())));
        assert_eq!(group.calls(), [json!(["sessions", null]), json!(["sessions", null]), json!(["sessions", tag])]);
    });
}

#[test]
fn the_bridge_member_route_gives_its_reply_to_members_only() {
    local(async {
        let (f, group) = with_group(&[OptionalRoute::Bridge]).await;
        assert_eq!(f.peer("GET", "v1/bridge", STRANGER, None).await.status, 401);
        assert_eq!(f.peer("GET", "v1/bridge", MEMBER, None).await.both(), (200, json!({ "ok": true })));
        let post = f.peer("POST", "v1/bridge", MEMBER, Some(json!({}))).await;
        assert_eq!((post.status, post.header("allow").as_deref()), (405, Some("GET")));
        group.remove(MEMBER);
        assert_eq!(f.peer("GET", "v1/bridge", MEMBER, None).await.status, 410);
        assert_eq!(group.calls(), [json!(["bridge"])]);
    });
}

/// `test/machine-link.test.mjs` 412 to 437 and 524 to 532, the half of the gateway.
#[test]
fn the_board_the_package_and_the_update_check_their_method_query_and_body() {
    local(async {
        let (f, group) = with_group(&[OptionalRoute::Board, OptionalRoute::Package, OptionalRoute::Update]).await;
        assert_eq!(f.peer("GET", "v2/board?since=0", STRANGER, None).await.status, 401);
        for (query, since) in
            [("0", 0i64), ("1700000000000", 1_700_000_000_000), ("9007199254740991", 9_007_199_254_740_991)]
        {
            assert_eq!(f.peer("GET", &format!("v2/board?since={query}"), MEMBER, None).await.status, 200);
            assert_eq!(group.calls(), [json!(["pull", since, pin(MEMBER)])]);
        }
        for query in [
            "",
            "?since=x",
            "?since=",
            "?since=-1",
            "?since=1.5",
            "?since=1&since=2",
            "?since=1&x=1",
            "?since=9007199254740992",
        ] {
            let reply = f.peer("GET", &format!("v2/board{query}"), MEMBER, None).await;
            assert_eq!(reply.both(), error(400, "Invalid query."), "{query}");
        }
        let entries = json!({ "api": 1, "entries": {} });
        assert_eq!(f.peer("POST", "v2/board", MEMBER, Some(entries.clone())).await.status, 200);
        assert_eq!(group.calls(), [json!(["board", entries, pin(MEMBER)])]);
        let put = f.peer("PUT", "v2/board", MEMBER, None).await;
        assert_eq!((put.status, put.header("allow").as_deref()), (405, Some("GET, POST")));

        assert_eq!(f.peer("GET", "v1/package", STRANGER, None).await.status, 401);
        assert_eq!(f.peer("POST", "v1/update", STRANGER, Some(json!({}))).await.status, 401);
        assert_eq!(f.peer("POST", "v1/package", MEMBER, Some(json!({}))).await.status, 405);
        assert_eq!(f.peer("GET", "v1/update", MEMBER, None).await.status, 405);
        let extra = f.peer("POST", "v1/update", MEMBER, Some(json!({ "extra": 1 }))).await;
        assert_eq!(extra.both(), error(400, "Invalid update request."));
        assert!(group.calls().is_empty());
        f.peer("POST", "v1/update", MEMBER, Some(json!({}))).await;
        // The query goes to the update service: a new machine names its system there.
        f.peer("GET", "v1/package?os=linux", MEMBER, None).await;
        assert_eq!(group.calls(), [json!(["update", pin(MEMBER)]), json!(["package", [["os", "linux"]]])]);
        // A 304 and an error status of a long reply have no gzip.
        *group.text.borrow_mut() = TextReply { status: 500, etag: String::new(), body: r#"{"error":"x"}"#.into() };
        let headers = vec![("accept-encoding", "gzip".into())];
        let failed = f.ask("/peer/v1/package", Ask { member: Some(MEMBER), headers, ..Ask::default() }).await;
        assert_eq!((failed.both(), failed.header("content-encoding")), (error(500, "x"), None));
    });
}

/// `test/phone-members.test.mjs` 1334, the half of the gateway: the PC of the session keeps the file.
#[test]
fn a_member_sends_a_file_for_a_message_and_this_machine_keeps_it() {
    local(async {
        let (f, _) = with_group(&[OptionalRoute::Message]).await;
        let send = async |name: &str, id: &str, data: Vec<u8>| {
            let headers = vec![("x-asb-file-name", "..%2Fproof.TXT".into()), ("x-asb-phone-device-id", id.into())];
            let member = (!name.is_empty()).then_some(name);
            f.ask("/peer/v1/files", Ask { method: Some("POST"), member, body: Some(data), headers, ..Ask::default() })
                .await
        };
        let id = "a".repeat(12);
        f.save(json!({ "message": false })).await.unwrap();
        assert_eq!(send(MEMBER, &id, vec![1]).await.both(), no_route());
        f.save(json!({ "message": true })).await.unwrap();
        for name in ["", STRANGER] {
            assert_eq!(send(name, &id, vec![1]).await.both(), error(401, NOT_IN_GROUP));
        }
        for id in ["", "a b", "a_b", &"a".repeat(65)] {
            assert_eq!(send(MEMBER, id, vec![1]).await.both(), error(400, "Invalid file."));
        }
        let too_large = send(MEMBER, &id, vec![0; MAX_FILE_BYTES + 1]).await;
        assert_eq!(too_large.both(), error(413, "The file is too large."));
        assert_eq!(f.gateway.files().status().unwrap().count, 0);
        let kept = send(MEMBER, &id, vec![0x5a; 1000]).await;
        let value = kept.json();
        assert_eq!((kept.status, &value["name"], &value["size"]), (200, &json!("proof.txt"), &json!(1000)));
        let file = at(&f.store.folder, &format!("state/asb/phone-files/{}/proof.txt", str(&value["fileId"])));
        assert_eq!(std::fs::read(&file).unwrap(), [0x5a; 1000]);
        #[cfg(unix)]
        assert_eq!(mode(&file), 0o600);
        assert!(f.seen().is_empty(), "nothing goes to the loopback server");
    });
}

#[test]
fn the_gateway_keeps_the_connection_of_the_peer_client_between_get_requests_and_keeps_idle_ones_longer_than_the_client_does()
 {
    local(async {
        let (f, group) = with_group(&[]).await;
        *group.text.borrow_mut() = TextReply { status: 200, etag: "\"a\"".into(), body: r#"{"rows":[]}"#.into() };
        // Counts the connections on their way to the gateway.
        let (listener, port) = (TcpListener::bind((LOOPBACK, 0)).await.unwrap(), f.port.get());
        let own_port = listener.local_addr().unwrap().port();
        let connections = Rc::new(Cell::new(0));
        let count = connections.clone();
        tokio::task::spawn_local(async move {
            loop {
                let (mut near, _) = listener.accept().await.unwrap();
                count.set(count.get() + 1);
                let mut far = TcpStream::connect((LOOPBACK, port)).await.unwrap();
                tokio::task::spawn_local(async move { tokio::io::copy_bidirectional(&mut near, &mut far).await });
            }
        });
        let kept = KeptConnections::default();
        let fingerprint = f.gateway.credentials().await.unwrap().fingerprint;
        for path in ["hello", "group", "sessions", "sessions", "hello"] {
            let path = format!("/peer/v1/{path}");
            let call = MemberCall {
                addresses: &[Address { kind: "lan".into(), address: LOOPBACK.into() }],
                port: own_port.into(),
                fingerprint: &fingerprint,
                config: tls::pinned_client(Some(&identity(&[MEMBER]))).unwrap(),
                method: "GET",
                path: &path,
                body: None,
                headers: Vec::new(),
                etag: "",
                timeout: LIMIT,
                last_address: "",
                max_bytes: 1 << 20,
            };
            assert_eq!(request_member(&kept, &call).await.unwrap().status, 200);
        }
        assert_eq!(connections.get(), 1);
        // The client keeps an idle connection for 30 s.
        assert!(f.store.options().server.idle_limit > Duration::from_secs(30));
    });
}

/// The group loads after the start: with phone access off only the member routes answer.
#[test]
fn a_group_that_loads_later_gets_its_listener_and_phone_access_stays_off() {
    local(async {
        let (f, group) = with_group(&[]).await;
        let token = f.token().await;
        assert!(!f.save(json!({ "enabled": false })).await.unwrap().running);
        f.gateway.refresh_peer_listener().await.unwrap();
        assert!(f.gateway.status().await.unwrap().listening.is_empty());
        let fingerprint = pin(MEMBER);
        let machine_id = fingerprint[..16].to_owned();
        group.engines.replace(vec![GroupEngine {
            machine_id,
            name: "laptop".into(),
            port: 4999,
            fingerprint,
            addresses: json!([]).into(),
        }]);
        f.gateway.refresh_peer_listener().await.unwrap();
        let status = f.gateway.status().await.unwrap();
        assert_eq!((status.running, status.listening.len()), (false, 1));
        assert_eq!(f.peer("GET", "v1/hello", MEMBER, None).await.status, 200);
        assert_eq!(f.get("/phone/v1/hello", &token).await.both(), no_route());
        // With phone access on, the listener has a reason of its own and stays as it is.
        f.enable(json!({})).await;
        let code = f.code().await;
        f.gateway.refresh_peer_listener().await.unwrap();
        assert_eq!(f.pair_with(&code, "Phone").await.status, 200);
    });
}
