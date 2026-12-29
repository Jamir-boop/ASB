//! `test/connector-tunnel.test.mjs`. Each program is made up: `Run` has the commands that must run, in order, and their replies.

use asb_engine::connector::funnel_command;

use super::*;

const VERSION: &str = "tailscale version";
const STATE: &str = "tailscale status --json";
const MAPPINGS: &str = "tailscale funnel status --json";
const PROBES: [&str; 3] = [VERSION, STATE, MAPPINGS];
const APT: &str = "apt-cache policy tailscale";
const DNF: &str = "dnf info tailscale";
const PACMAN: &str = "pacman -Si tailscale";
const CURL: &str = "curl --version";
const NEEDS_LOGIN: &str = r#"{"BackendState":"NeedsLogin"}"#;
const RUNNING: &str = r#"{"BackendState":"Running"}"#;
const START: &str = "pkexec systemctl enable --now tailscaled";
const SIGN_IN: &str = "pkexec tailscale up --operator=owner --accept-dns=false --accept-routes=false";
const OPERATOR: &str = "pkexec tailscale set --operator=owner";
const PUBLISH: &str = "tailscale funnel --bg --https=8443 --yes http://127.0.0.1:4631";
const INSTALL: &str = "pkexec apt-get install -y tailscale";
const DEBIAN: &str = "ID=debian\nVERSION_CODENAME=\"trixie\"";
const V: &str = "1.106.5";
const LOGIN: &str = "https://login.tailscale.com/a/SECRET";

/// What a made-up program does.
#[derive(Clone, Copy)]
enum Does {
    Prints(&'static str),
    PrintsError(&'static str),
    /// The message of its error.
    Fails(&'static str),
    IsMissing,
}
use Does::{Fails, IsMissing, Prints, PrintsError};

struct Run {
    platform: Platform,
    /// `None` takes the one of this PC.
    user: Option<&'static str>,
    os_release: Option<&'static str>,
    config: Option<Value>,
}

impl Default for Run {
    fn default() -> Self {
        Self { platform: Platform::Linux, user: Some("owner"), os_release: Some(DEBIAN), config: None }
    }
}

impl Run {
    /// Runs a command, checks which programs it started, and gives its code and its lines.
    fn lines(&self, args: &[&str], expected: &[&str], does: &[Does]) -> (i32, Vec<String>, Vec<String>) {
        let folder = short_folder();
        let cli = Cli::new(folder.path().to_str().unwrap());
        if let Some(config) = &self.config {
            cli.write_config(config);
        }
        let calls = RefCell::new(Vec::new());
        let exec = |file: &str, args: &[&str], timeout: u64| {
            assert!(timeout > 0);
            let step = does.get(calls.borrow().len()).copied();
            calls.borrow_mut().push(format!("{file} {}", args.join(" ")));
            let error = |message: &str, code: Option<&str>| {
                let (stdout, stderr) = (String::new(), String::new());
                Err(ExecError { message: message.into(), code: code.map(str::to_owned), stdout, stderr })
            };
            match step.unwrap_or_else(|| panic!("{file} {args:?} must not run")) {
                Prints(text) => Ok(ExecOutput { stdout: text.into(), stderr: String::new() }),
                PrintsError(text) => Ok(ExecOutput { stdout: String::new(), stderr: text.into() }),
                Fails(message) => error(message, None),
                IsMissing => error("not found", Some("ENOENT")),
            }
        };
        let err = cli.err.clone();
        let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
        let mut io = MainIo {
            env: &cli.env,
            platform: self.platform,
            home: &cli.home,
            print: &mut |line| cli.out.push(line),
            print_error: Rc::new(move |line| err.push(line)),
            exec: Some(&exec),
            os_release: self.os_release,
            user: self.user,
            stdin: &|| Ok(Vec::new()),
            local_check_ms: 300,
            stop: None,
        };
        let code = limited(main(&args, &mut io));
        assert_eq!(calls.into_inner(), expected, "{args:?}: {:?}", cli.err.all());
        (code, cli.out.all(), cli.err.all())
    }

    /// `--json`: one line, and nothing on stderr.
    fn json(&self, action: &str, expected: &[&str], does: &[Does]) -> Value {
        let args = if action == "public-url" { vec![action, "--json"] } else { vec!["tunnel", action, "--json"] };
        let (code, out, err) = self.lines(&args, expected, does);
        assert_eq!((code, out.len(), err), (0, 1, Vec::new()));
        js::parse(&out[0]).unwrap()
    }

    /// The one line of an error, which has no text of a program.
    fn error(&self, action: &str, expected: &[&str], does: &[Does]) -> String {
        let (code, out, err) = self.lines(&["tunnel", action, "--json"], expected, does);
        assert_eq!((code, out, err.len()), (1, Vec::new(), 1), "{err:?}");
        assert!(
            err[0].starts_with("asb connector: ") && !err[0].contains("SECRET") && !err[0].contains('\n'),
            "{err:?}"
        );
        err[0].clone()
    }
}

/// A Funnel status with these mappings of an address to a port of this PC. It stays for the whole test.
fn web(sites: &[(&str, u16)]) -> &'static str {
    let sites: serde_json::Map<_, _> = sites
        .iter()
        .map(|(name, port)| {
            let handler = json!({ "Handlers": { "/": { "Proxy": format!("http://127.0.0.1:{port}") } } });
            ((*name).to_owned(), handler)
        })
        .collect();
    js::stringify(&json!({ "Web": sites })).leak()
}

const BUSY: (&str, u16) = ("pc.test:443", 3000);

/// The commands of a plan, each one as a line.
fn commands(plan: &Value) -> Vec<String> {
    let words = |command: &Value| command.as_array().unwrap().iter().map(str).collect::<Vec<_>>().join(" ");
    plan["commands"].as_array().unwrap().iter().map(words).collect()
}

/// `empty` with other values.
fn status(extra: Value) -> Value {
    let mut status = json!({ "platform": "linux", "installed": false, "version": null, "running": false, "signedIn": false,
        "operator": false, "funnel": "off", "httpsPort": null, "publicUrl": null, "taken": [], "next": "install" });
    status.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    status
}

#[test]
fn status_and_plan_follow_the_first_incomplete_step_without_changes() {
    for platform in [Platform::Windows, Platform::MacOs] {
        let run = Run { platform, ..Run::default() };
        let unsupported = status(json!({ "platform": "unsupported", "next": "unsupported" }));
        assert_eq!(run.json("status", &[], &[]), unsupported);
        assert_eq!(run.json("plan", &[], &[])["commands"], json!([]));
        run.error("setup", &[], &[]);
    }
    let run = Run::default();
    assert_eq!(run.json("status", &[VERSION], &[IsMissing]), status(json!({})));
    let publish_443 = "tailscale funnel --bg --https=443 --yes http://127.0.0.1:4631";
    let on = web(&[("pc.test:443", 4631)]);
    let rows: [(&[Does], &str, &[&str], Value); 6] = [
        (&[Fails("not running")], "start", &[START], json!({})),
        (&[Prints(NEEDS_LOGIN)], "sign-in", &[SIGN_IN], json!({ "running": true })),
        (
            &[Prints(RUNNING), Fails("Access denied: use sudo")],
            "operator",
            &[OPERATOR],
            json!({ "running": true, "signedIn": true }),
        ),
        (
            &[Prints(RUNNING), Prints("{}")],
            "funnel",
            &[publish_443],
            json!({ "running": true, "signedIn": true, "operator": true }),
        ),
        (
            &[Prints(RUNNING), Prints(web(&[BUSY]))],
            "funnel",
            &[PUBLISH],
            json!({ "running": true, "signedIn": true, "operator": true, "taken": [443] }),
        ),
        (
            &[Prints(RUNNING), Prints(on)],
            "done",
            &[],
            json!({ "running": true, "signedIn": true, "operator": true, "publicUrl": "https://pc.test", "httpsPort": 443, "funnel": "on" }),
        ),
    ];
    for (answers, next, planned, extra) in rows {
        let does = [&[Prints("1.106.5\n  build")], answers].concat();
        let calls = &PROBES[..does.len()];
        let mut expected = status(json!({ "installed": true, "version": V, "next": next }));
        expected.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        assert_eq!(run.json("status", calls, &does), expected);
        let plan = run.json("plan", calls, &does);
        assert_eq!((&plan["next"], commands(&plan)), (&json!(next), planned.iter().map(|&line| line.into()).collect()));
        if next == "sign-in" {
            assert!(str(&plan["text"]).contains("joins your Tailscale network"));
        }
    }
}

#[test]
fn debian_setup_asks_for_curl_before_it_adds_the_tailscale_repository() {
    let error = Run::default().error("setup", &[VERSION, APT, DNF, PACMAN, CURL], &[IsMissing; 5]);
    assert_eq!(error, "asb connector: Install curl first, then run asb connector tunnel setup again.");
}

#[test]
fn install_plan_prefers_system_packages_and_uses_only_the_official_repository_as_a_fallback() {
    let plan = |os_release, answers: &[Does]| {
        let run = Run { os_release: Some(os_release), ..Run::default() };
        let does = [&[IsMissing], answers].concat();
        commands(&run.json("plan", &[VERSION, APT, DNF, PACMAN, CURL][..does.len()], &does))
    };
    assert_eq!(plan(DEBIAN, &[Prints("  Candidate: 1.106.5")]), [INSTALL]);
    let script = "pkexec sh -c set -e
curl -fsS https://pkgs.tailscale.com/stable/debian/trixie.noarmor.gpg -o /usr/share/keyrings/tailscale-archive-keyring.gpg
curl -fsS https://pkgs.tailscale.com/stable/debian/trixie.tailscale-keyring.list -o /etc/apt/sources.list.d/tailscale.list
chmod 644 /usr/share/keyrings/tailscale-archive-keyring.gpg /etc/apt/sources.list.d/tailscale.list
apt-get update
apt-get install -y tailscale";
    assert_eq!(plan(DEBIAN, &[Prints("Candidate: (none)"), IsMissing, IsMissing, Prints("curl")]), [script]);
    let fedora = "pkexec dnf install -y tailscale";
    assert_eq!(plan("ID=fedora", &[IsMissing, Prints("tailscale")]), [fedora]);
    let repository =
        "pkexec dnf config-manager addrepo --from-repofile=https://pkgs.tailscale.com/stable/fedora/tailscale.repo";
    assert_eq!(plan("ID=fedora", &[IsMissing; 3]), [repository, fedora]);
    let arch = "pkexec pacman -S --noconfirm tailscale";
    assert_eq!(plan("ID=arch", &[IsMissing, IsMissing, Prints("tailscale")]), [arch]);
    assert!(plan("ID=other", &[IsMissing; 3]).is_empty());
    let other = Run { os_release: Some("ID=other"), ..Run::default() };
    other.error("setup", &[VERSION, APT, DNF, PACMAN], &[IsMissing; 4]);
}

#[test]
fn setup_runs_only_the_planned_step_and_returns_browser_links_without_printing_command_errors() {
    let run = Run::default();
    let done = |done: &str, next: &str, url: Option<&str>, public_url: Option<&str>| json!({ "done": done, "next": next, "url": url, "publicUrl": public_url });
    let stopped = Fails("daemon stopped");
    assert_eq!(
        run.json(
            "setup",
            &[VERSION, APT, INSTALL, VERSION, STATE],
            &[IsMissing, Prints("  Candidate: 1.106.5"), Prints(""), Prints(V), stopped]
        ),
        done("install", "start", None, None)
    );
    assert_eq!(
        run.json(
            "setup",
            &[VERSION, STATE, START, VERSION, STATE],
            &[Prints(V), stopped, Prints(""), Prints(V), Prints(NEEDS_LOGIN)]
        ),
        done("start", "sign-in", None, None)
    );
    assert_eq!(
        run.json(
            "setup",
            &[VERSION, STATE, SIGN_IN],
            &[Prints(V), Prints(NEEDS_LOGIN), PrintsError("Open https://login.tailscale.com/a/SECRET\n")]
        ),
        done("sign-in", "sign-in", Some(LOGIN), None)
    );
    let ready = [Prints(V), Prints(RUNNING)];
    let denied = [Fails("Access denied: use sudo"), Prints(""), Prints(V), Prints(RUNNING), Prints("{}")];
    let calls = [&PROBES[..], &[OPERATOR], &PROBES].concat();
    assert_eq!(run.json("setup", &calls, &[&ready[..], &denied].concat()), done("operator", "funnel", None, None));
    let calls = [&PROBES[..], &[PUBLISH]].concat();
    let busy = [Prints(V), Prints(RUNNING), Prints(web(&[BUSY]))];
    let link = Prints("Allow https://login.tailscale.com/a/SECRET\n");
    assert_eq!(run.json("setup", &calls, &[&busy[..], &[link]].concat()), done("funnel", "funnel", Some(LOGIN), None));
    let on = [Prints(""), Prints(V), Prints(RUNNING), Prints(web(&[BUSY, ("pc.test:8443", 4631)]))];
    assert_eq!(
        run.json("setup", &[&calls[..], &PROBES].concat(), &[&busy[..], &on].concat()),
        done("funnel", "done", None, Some("https://pc.test:8443"))
    );
    run.error("setup", &calls, &[&busy[..], &[Fails("SECRET")]].concat());
    let does = [Prints(V), Prints(NEEDS_LOGIN), Prints(LOGIN)];
    let (code, out, _) = run.lines(&["tunnel", "setup"], &[VERSION, STATE, SIGN_IN], &does);
    let words: Vec<_> = SIGN_IN.split(' ').collect();
    assert_eq!((code, &out[1]), (0, &js::stringify(&json!(words))));
}

#[test]
fn funnel_flags_match_the_tailscale_1_106_5_help_and_only_the_configured_connector_port_can_be_published() {
    let help = "  --bg, --bg=false\n  --https value\n  --yes, --yes=false";
    assert_eq!(funnel_command(4631, 4631, Some(8443)).unwrap().join(" "), PUBLISH);
    for flag in ["--bg", "--https", "--yes"] {
        assert!(PUBLISH.contains(flag) && help.contains(&format!("  {flag}")));
    }
    for port in [4629, 4630, 4700] {
        assert!(funnel_command(4631, port, Some(443)).is_err());
    }
    for port in [4629, 4630] {
        assert!(funnel_command(port, port, Some(443)).is_err());
        let mut value = config(json!({}));
        value["port"] = port.into();
        Run { config: Some(value), ..Run::default() }.error("plan", &[], &[]);
    }
    let mut value = config(json!({}));
    value["port"] = 4700.into();
    let run = Run { config: Some(value), ..Run::default() };
    let taken = Prints(r#"{"TCP":{"443":{},"8443":{}}}"#);
    let plan = run.json("plan", &PROBES, &[Prints(V), Prints(RUNNING), taken]);
    assert_eq!(commands(&plan), ["tailscale funnel --bg --https=10000 --yes http://127.0.0.1:4700"]);
}

#[test]
fn stop_and_automatic_address_detection_select_only_the_connector_mapping() {
    let run = Run::default();
    for port in [8443, 10000] {
        let own = format!("pc.test:{port}");
        let data = Prints(web(&[BUSY, (&own, 4631)]));
        let found = json!({ "publicUrl": format!("https://{own}"), "source": "detected" });
        assert_eq!(run.json("public-url", &[MAPPINGS], &[data]), found);
        let off = format!("tailscale funnel --https={port} off");
        let calls = [&PROBES[..], &[&*off]].concat();
        let stopped = run.json("stop", &calls, &[Prints(V), Prints(RUNNING), data, Prints("")]);
        assert_eq!(stopped, json!({ "stopped": true, "httpsPort": port }));
    }
    let nothing = run.json("stop", &PROBES, &[Prints(V), Prints(RUNNING), Prints(web(&[BUSY]))]);
    assert_eq!(nothing, json!({ "stopped": false, "httpsPort": null }));
    let shared =
        r#"{"Web":{"pc.test:443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:4631"},"/other":{"Text":"keep"}}}}}"#;
    run.error("stop", &PROBES, &[Prints(V), Prints(RUNNING), Prints(shared)]);
}

#[test]
fn invalid_system_values_fail_before_any_command() {
    for run in [
        Run { user: Some("a;id"), ..Run::default() },
        Run { user: Some("-root"), ..Run::default() },
        Run { os_release: Some("ID=a/b"), ..Run::default() },
        Run { os_release: Some("ID=ubuntu\nVERSION_CODENAME=$(id)"), ..Run::default() },
    ] {
        run.error("setup", &[], &[]);
    }
}

#[test]
fn setup_refuses_ambiguous_status_or_occupied_ports_and_does_nothing_for_an_existing_mapping() {
    let run = Run::default();
    run.error("setup", &[VERSION, STATE], &[Prints(V), Prints(r#"{"BackendState":"Starting"}"#)]);
    let full = json!({ "Web": { "pc.test:443": { "Handlers": { "/": { "Proxy": "http://127.0.0.1:3000" } } } },
        "TCP": { "8443": { "TCPForward": "localhost:3000" } }, "Foreground": { "session": { "TCP": { "10000": {} } } } });
    let full = js::stringify(&full).leak();
    for data in [Prints("null"), Prints("not JSON"), Prints(r#"{"Web":[]}"#), Fails("SECRET"), Prints(full)] {
        run.error("setup", &PROBES, &[Prints(V), Prints(RUNNING), data]);
    }
    let on = Prints(web(&[("pc.test:443", 4631)]));
    assert_eq!(
        run.json("setup", &PROBES, &[Prints(V), Prints(RUNNING), on]),
        json!({ "done": "done", "next": "done", "url": null, "publicUrl": "https://pc.test" })
    );
}

/// Finding 31: with nothing given, the plan is for the user of this process, and it reads the release of this PC.
#[cfg(target_os = "linux")]
#[test]
fn a_plan_is_for_the_user_and_the_release_of_this_pc() {
    let output = crate::support::output_of(std::process::Command::new("id").arg("-un")).unwrap();
    let user = String::from_utf8(output.stdout).unwrap();
    let run = Run { user: None, os_release: None, ..Run::default() };
    let plan = run.json("plan", &[VERSION, STATE], &[Prints(V), Prints(NEEDS_LOGIN)]);
    let sign_in = SIGN_IN.replace("owner", user.trim());
    assert_eq!(commands(&plan), [sign_in]);
}

/// With no injected `exec`, the sign-in link ends the wait and not the program. `tailscale` is a script in the only folder of `PATH`, and it starts no
/// program.
#[cfg(unix)]
#[test]
fn the_sign_in_link_ends_the_wait_and_not_the_program() {
    use std::os::unix::fs::PermissionsExt as _;
    let folder = short_folder();
    let mut cli = Cli::new(folder.path().to_str().unwrap());
    cli.env.insert("OUT".into(), cli.home.clone());
    let script = format!(
        r#"#!/bin/sh
case "$*" in
version) echo 9.9.9-made-up ;;
"status --json") echo '{RUNNING}' ;;
"funnel status --json") echo '{{}}' ;;
"funnel --bg"*) echo "Open {LOGIN}" >&2; read -r line < "$OUT/go"; echo "$line" > "$OUT/done" ;;
esac
"#
    );
    let file = at(&cli.home, "tailscale");
    std::fs::write(&file, script).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o700)).unwrap();
    let go = at(&cli.home, "go");
    rustix::fs::mknodat(rustix::fs::CWD, &go, rustix::fs::FileType::Fifo, 0o600.into(), 0).unwrap();
    let run = |action: &str| {
        let args = ["tunnel", action, "--json"].map(str::to_owned);
        let mut io = MainIo {
            env: &cli.env,
            platform: Platform::Linux,
            home: &cli.home,
            print: &mut |line| cli.out.push(line),
            print_error: Rc::new(|line| panic!("{line}")),
            exec: None,
            os_release: Some(DEBIAN),
            user: Some("owner"),
            stdin: &|| Ok(Vec::new()),
            local_check_ms: 300,
            stop: None,
        };
        assert_eq!(limited(main(&args, &mut io)), 0);
        js::parse(&cli.out.all().pop().unwrap()).unwrap()
    };
    // Only the script has this version: no real program answers here.
    assert_eq!(run("status")["version"], "9.9.9");
    assert_eq!(run("setup"), json!({ "done": "funnel", "next": "funnel", "url": LOGIN, "publicUrl": null }));
    assert!(!std::path::Path::new(&at(&cli.home, "done")).exists());
    std::fs::write(&go, "goes on\n").unwrap();
    limited(until(|| std::fs::read_to_string(at(&cli.home, "done")).is_ok_and(|text| text == "goes on\n")));
}
