//! The addresses, the listeners, and their restarts.

use std::net::IpAddr;

use tokio::task::spawn_local;

use super::*;

fn interface(name: &str, address: &str) -> InterfaceAddress {
    InterfaceAddress { interface: name.into(), address: address.parse::<IpAddr>().unwrap() }
}

const LAN: AddressKind = AddressKind::Lan;
const ZEROTIER: AddressKind = AddressKind::ZeroTier;
const TAILSCALE: AddressKind = AddressKind::Tailscale;

#[test]
fn remote_addresses_and_interface_discovery_allow_only_loopback_or_rfc1918_ipv4_as_specified() {
    for kind in [LAN, ZEROTIER] {
        for address in "127.0.0.1 ::1 10.0.0.1 10.255.255.255 172.16.0.1 172.31.255.255 192.168.0.1 ::ffff:192.168.50.7 ::ffff:127.0.0.1 ::FFFF:10.1.2.3"
            .split(' ')
        {
            assert!(is_allowed_remote(address, kind), "{address}");
        }
        for address in "8.8.8.8 0.0.0.0 127.0.0.2 172.15.255.255 172.32.0.0 169.254.1.1 100.101.102.103 ::ffff:100.64.0.1 192.169.0.1 192.168.1.256 192.168.001.1 :: fd00::1 ::ffff:8.8.8.8 "
            .split(' ')
        {
            assert!(!is_allowed_remote(address, kind), "{address}");
        }
    }
    for address in
        "100.64.0.0 100.101.102.103 100.127.255.255 ::ffff:100.101.102.103 10.147.17.4 192.168.50.7".split(' ')
    {
        assert!(is_allowed_remote(address, TAILSCALE), "{address}");
    }
    for address in "100.63.255.255 100.128.0.0 127.0.0.1 ::1 ::ffff:127.0.0.1 8.8.8.8 0.0.0.0 ".split(' ') {
        assert!(!is_allowed_remote(address, TAILSCALE), "{address}");
    }
    let found = phone_addresses(&[
        interface("tailscale0", "100.101.102.103"),
        interface("tailscale0", "fd7a:115c:a1e0::1"),
        interface("ztabcdef12", "10.147.17.4"),
        interface("ztabcdef12", "100.80.0.1"),
        interface("wlan0", "172.16.1.2"),
        interface("wlan0", "100.64.0.7"),
        interface("enp0s1", "192.168.50.4"),
        interface("enp0s1", "8.8.8.8"),
        interface("tailscale1", "8.8.4.4"),
        interface("tailscale1", "127.0.0.1"),
        interface("lo", LOOPBACK),
    ]);
    assert_eq!(
        found,
        [
            address("192.168.50.4", "enp0s1", LAN),
            address("172.16.1.2", "wlan0", LAN),
            address("10.147.17.4", "ztabcdef12", ZEROTIER),
            address("100.101.102.103", "tailscale0", TAILSCALE),
        ]
    );
}

#[test]
fn the_network_kinds_know_the_linux_and_windows_adapter_names() {
    for (name, address, kind) in [
        ("tailscale0", "100.101.102.103", Some(TAILSCALE)),
        ("Tailscale", "100.101.102.103", Some(TAILSCALE)),
        ("Tailscale", "192.168.1.24", Some(LAN)),
        ("ztabc123", "10.147.20.1", Some(ZEROTIER)),
        ("ZeroTier One [8056c2e21c000001]", "10.147.20.1", Some(ZEROTIER)),
        ("Ethernet", "192.168.1.24", Some(LAN)),
        ("enp3s0", "192.168.1.24", Some(LAN)),
        ("Wi-Fi", "172.16.0.4", Some(LAN)),
        ("Ethernet", "100.101.102.103", None),
        ("Tailscale", "8.8.8.8", None),
        ("ZeroTier One [x]", "8.8.8.8", None),
    ] {
        assert_eq!(address_kind(name, address), kind, "{name} {address}");
    }
}

/// The real list and name of this computer: only their form, and nothing of them is printed.
#[test]
fn the_system_gives_its_interfaces_and_its_name() {
    let found = list_phone_addresses().unwrap();
    assert!(found.iter().all(|item| address_kind(&item.interface, &item.address) == Some(item.kind)));
    assert!(found.is_sorted_by_key(|item| item.kind));
    let name = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
    assert!(name.is_empty() || host_name().unwrap() == name.trim_end_matches('\n'));
}

/// The addresses of a status that listen.
fn listening(status: &PhoneStatus) -> Vec<&str> {
    status.listening.iter().map(|item| item.address.as_str()).collect()
}

const ABSENT: &str = "The phone address 127.0.0.3 is not on this PC now. ASB listens on it when it appears.";

#[test]
fn a_send_text_change_keeps_the_listener_and_its_open_connections_a_port_or_address_change_restarts_it() {
    local(async {
        let listed = vec![address(LOOPBACK, "lo", LAN), address("127.0.0.3", "ztabcdef12", ZEROTIER)];
        let change =
            Box::new(|options: &mut GatewayOptions| options.list_addresses = Box::new(move || Ok(listed.clone())));
        let f = fixture(Setup { change, ..Setup::default() }).await;
        let token = f.token().await;
        // One keep-alive socket, as the phone pool keeps it, for requests before and after each change.
        let mut socket = f.socket().await;
        let hello = format!("GET /phone/v1/hello HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {token}\r\n\r\n");
        for send_text in [false, true, false] {
            let status = f.save(json!({ "sendText": send_text })).await.unwrap();
            assert_eq!((status.running, status.send_text), (true, send_text));
            socket.write(&hello).await;
            assert!(socket.reply().await.unwrap().contains(&format!("\"sendText\":{send_text},")));
        }
        // A pairing code stays too, because the listener did not restart.
        let code = f.code().await;
        f.save(json!({ "sendText": true })).await.unwrap();
        assert_eq!(f.pair_with(&code, "Second phone").await.status, 200);
        // Another address restarts the listener: the open socket drops, and a new request works.
        let both = json!({ "bindAddresses": [LOOPBACK, "127.0.0.3"], "sendText": false });
        let status = f.save(both).await.unwrap();
        assert_eq!((status.running, listening(&status)), (true, vec![LOOPBACK, "127.0.0.3"]));
        assert_eq!(socket.rest().await, "");
        f.hello(&token).await;
        // Another port restarts it too: the old port does not answer, the new one does.
        let mut second = f.socket().await;
        let old = f.port.replace(free_port().await);
        assert!(f.save(json!({ "sendText": false })).await.unwrap().running);
        assert_eq!(second.rest().await, "");
        f.hello(&token).await;
        assert_eq!(f.gateway.status().await.unwrap().port, f.port.get());
        assert!(TcpStream::connect((LOOPBACK, old)).await.is_err());
        assert_eq!(f.gateway.devices().await.unwrap().len(), 2);
    });
}

/// A damaged `phone.json`: 1.26.0 compares the joined texts of the two lists, so an address with a comma is the same as two addresses.
#[test]
fn an_address_with_a_comma_in_the_file_does_not_restart_the_listener_at_a_switch_change() {
    local(async {
        for (saved_list, list, stays) in [
            (json!([LOOPBACK, "10.7.0.1,x"]), json!([LOOPBACK, "10.7.0.1", "x"]), true),
            (json!([LOOPBACK, "10.7.0.1,x"]), json!([LOOPBACK, "x", "10.7.0.1"]), false),
        ] {
            let store = store();
            let port = free_port().await;
            store.write_settings(&saved(json!({ "enabled": true, "bindAddresses": saved_list, "port": port })));
            let addresses =
                || vec![address(LOOPBACK, "lo", LAN), address("10.7.0.1", "eth0", LAN), address("x", "x", LAN)];
            // Only the first address is on this PC until the listener runs.
            let count = Rc::new(Cell::new(1));
            let own = count.clone();
            let options = GatewayOptions {
                list_addresses: Box::new(move || Ok(addresses().into_iter().take(own.get()).collect())),
                ..store.options()
            };
            store.give_certificate();
            let gateway = Gateway::new(options).unwrap();
            assert!(gateway.start().await.unwrap().running);
            count.set(3);
            let mut socket = Socket::open(port).await;
            gateway.create_pairing().await.unwrap();
            let value = json!({ "enabled": true, "bindAddresses": list, "port": port, "sendText": false });
            let status = gateway.update_settings(value.into()).await.unwrap();
            assert_eq!(read_json(&store.settings)["bindAddresses"], list);
            assert_eq!(status.pairing_expires_at_ms > 0, stays, "the pairing code");
            if stays {
                socket.write("GET /phone/v1/hello HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n").await;
            }
            assert_eq!(socket.rest().await.starts_with("HTTP/1.1 401 "), stays);
            gateway.stop().await.unwrap();
        }
    });
}

#[test]
fn several_listeners_share_one_certificate_skip_a_missing_address_and_check_callers_per_kind() {
    local(async {
        // Loopback stands in for real interfaces; the kind decides the caller rule.
        let listed = vec![
            address(LOOPBACK, "enp0s1", LAN),
            address("127.0.0.3", "ztabcdef12", ZEROTIER),
            address("127.0.0.2", "tailscale0", TAILSCALE),
        ];
        let own = listed.clone();
        let change =
            Box::new(|options: &mut GatewayOptions| options.list_addresses = Box::new(move || Ok(own.clone())));
        let f = fixture(Setup { change, enabled: false, ..Setup::default() }).await;
        assert_eq!(f.gateway.create_pairing().await.unwrap_err().status_code, 400);
        f.store.write_settings(&saved(json!({
            "enabled": true, "port": f.port.get(), "bindAddresses": ["127.0.0.2", "192.168.50.4", LOOPBACK, "127.0.0.3"],
        })));
        let options = GatewayOptions { list_addresses: Box::new(move || Ok(listed.clone())), ..f.store.options() };
        let multi = Gateway::new(options).unwrap();
        let status = multi.start().await.unwrap();
        assert!(status.running);
        assert_eq!(
            status.error,
            "The phone address 192.168.50.4 is not on this PC now. ASB listens on it when it appears."
        );
        assert_eq!(listening(&status), [LOOPBACK, "127.0.0.3", "127.0.0.2"]);
        let info = multi.create_pairing().await.unwrap();
        let addresses = "&a=lan%3A127.0.0.1%2Czerotier%3A127.0.0.3%2Ctailscale%3A127.0.0.2&";
        let end = "&n=Test%20PC%20%26%20lab";
        assert!(info.uri.starts_with(&format!(
            "asb://pair?v=2{addresses}p={}&f={}&c=",
            f.port.get(),
            status.fingerprint
        )));
        assert!(info.uri.ends_with(end), "{}", info.uri);
        let f = Fixture { gateway: multi, ..f };
        let body = body_of(json!({ "code": link_value(&info.uri, "c"), "deviceName": "Phone" }));
        let ask = Ask { method: Some("POST"), body, host: Some("127.0.0.3"), ..Ask::default() };
        let paired = f.ask("/phone/v1/pair", ask).await.json();
        let token = str(&paired["token"]);
        for host in [LOOPBACK, "127.0.0.3"] {
            // The client accepts only the pinned certificate.
            let hello = f.ask("/phone/v1/hello", Ask { token: Some(token), host: Some(host), ..Ask::default() }).await;
            assert_eq!(hello.json()["addresses"].as_array().unwrap().len(), 3);
            assert_eq!(hello.json()["port"], json!(f.port.get()));
        }
        // A Tailscale listener does not accept loopback callers.
        let ask = Ask { token: Some(token), host: Some("127.0.0.2"), ..Ask::default() };
        assert!(f.try_ask("/phone/v1/hello", ask).await.is_err());
        f.gateway.stop().await.unwrap();
        assert!(!f.gateway.status().await.unwrap().running);
        assert!(TcpStream::connect(("127.0.0.3", f.port.get())).await.is_err());
    });
}

#[test]
fn settings_reject_unsupported_addresses_and_ports_and_a_vanished_address_keeps_the_listener_off() {
    local(async {
        let f = fixture(Setup::default()).await;
        let shape = "Invalid phone settings.";
        let address = "Choose a phone address on this PC.";
        let port = "The phone port must be from 1024 to 65535 and different from the ASB port.";
        for (extra, text) in [
            (json!({ "enabled": "true" }), shape),
            (json!({ "bindAddresses": ["0.0.0.0"] }), address),
            (json!({ "bindAddresses": [] }), address),
            (json!({ "bindAddresses": ["8.8.8.8"] }), address),
            (json!({ "bindAddresses": LOOPBACK }), shape),
            (json!({ "bindAddresses": [LOOPBACK, LOOPBACK] }), shape),
            (json!({ "bindAddresses": [LOOPBACK, "192.168.50.4"] }), address),
            (json!({ "bindAddress": LOOPBACK }), shape),
            (json!({ "port": 1023 }), port),
            (json!({ "port": 65536 }), port),
            (json!({ "port": f.loopback.address().port() }), port),
            (json!({ "port": 1234.5 }), port),
            (json!({ "other": true }), shape),
            (json!({ "enabled": false, "bindAddresses": ["192.168.50.4"] }), address),
        ] {
            assert_eq!(f.refused(extra.clone()).await, (400, text.to_owned()), "{extra}");
        }
        assert!(f.gateway.status().await.unwrap().running);
        assert!(!f.save(json!({ "enabled": false, "bindAddresses": [] })).await.unwrap().running);
        let store = store();
        store.write_settings(&saved(json!({ "enabled": true, "bindAddresses": ["192.168.1.2"] })));
        let status = store.gateway().start().await.unwrap();
        assert!(!status.running);
        assert_eq!(
            status.error,
            "The phone address 192.168.1.2 is not on this PC now. ASB listens on it when it appears."
        );
        // With no address there is no certificate.
        assert!(!exists(&store.tls));
        store.write_settings(&saved(json!({ "enabled": true, "bindAddresses": ["192.168.1.2", "10.147.17.4"] })));
        assert_eq!(
            store.gateway().start().await.unwrap().error,
            "The phone addresses 192.168.1.2, 10.147.17.4 are not on this PC now. ASB listens on them when they appear."
        );
    });
}

#[test]
fn a_busy_port_and_missing_openssl_leave_the_listener_off_with_a_useful_error() {
    local(async {
        let f = fixture(Setup { enabled: false, ..Setup::default() }).await;
        let occupied = TcpListener::bind((LOOPBACK, 0)).await.unwrap();
        let busy = occupied.local_addr().unwrap().port();
        let status = f.save(json!({ "port": busy })).await.unwrap();
        assert_eq!((status.running, status.error), (false, format!("Port {busy} is in use.")));
        assert!(f.enable(json!({})).await.running);
        f.gateway.stop().await.unwrap();
        let store = store();
        let options = || GatewayOptions {
            openssl: at(&store.folder, "missing-openssl"),
            list_addresses: Box::new(|| Ok(on_loopback())),
            ..store.options()
        };
        let missing = Gateway::new(options()).unwrap();
        let value = json!({ "enabled": true, "bindAddresses": [LOOPBACK], "port": f.port.get() });
        let failed = missing.update_settings(value.into()).await.unwrap();
        let text = "ASB cannot create the phone certificate. Install openssl.";
        assert_eq!((failed.running, &*failed.error, &*failed.fingerprint), (false, text, ""));
        let restarted = Gateway::new(options()).unwrap().start().await.unwrap();
        assert_eq!((restarted.running, &*restarted.error), (false, text));
    });
}

/// PHN-118 to PHN-120: one listener that fails leaves the others, and each text comes one time.
#[test]
fn a_failed_listener_leaves_the_others_and_its_text_comes_one_time() {
    local(async {
        let listed = vec![
            address(LOOPBACK, "a", LAN),
            // Two interfaces with one address: a baseline bug that stays.
            address(LOOPBACK, "b", LAN),
            address("127.0.0.3", "c", LAN),
            // Addresses for documents, which no computer has.
            address("192.0.2.1", "d", LAN),
            address("192.0.2.2", "e", LAN),
        ];
        let change =
            Box::new(|options: &mut GatewayOptions| options.list_addresses = Box::new(move || Ok(listed.clone())));
        let f = fixture(Setup { change, enabled: false, ..Setup::default() }).await;
        // Another program that has the port for all addresses.
        let occupied = TcpListener::bind(("0.0.0.0", 0)).await.unwrap();
        let busy = occupied.local_addr().unwrap().port();
        let status = f.save(json!({ "port": busy, "bindAddresses": [LOOPBACK, "127.0.0.3"] })).await.unwrap();
        // Windows gives the port of a listener for all addresses to one listener for each address, also in Node.js. The second one of LOOPBACK fails.
        assert_eq!((status.running, status.error), (cfg!(windows), format!("Port {busy} is in use.")));
        end_listener(occupied);
        let other = TcpListener::bind(("127.0.0.3", f.port.get())).await.unwrap();
        let all = json!({ "bindAddresses": ["192.0.2.1", LOOPBACK, "127.0.0.3", "192.0.2.2"] });
        let status = f.save(all).await.unwrap();
        assert_eq!(listening(&status), [LOOPBACK]);
        let port = f.port.get();
        assert_eq!(status.error, format!("Port {port} is in use. ASB cannot start phone access."));
        drop(other);
    });
}

/// Moves the timers of the gateway. The sockets and the files use the real time.
async fn tick(ms: u64) {
    tokio::time::pause();
    // A timer ends at the next millisecond.
    tokio::time::advance(Duration::from_millis(ms + 1)).await;
    tokio::time::resume();
    // The timer task runs now, and its step comes before the next one of the test.
    for _ in 0..3 {
        tokio::task::yield_now().await;
    }
}

#[test]
fn the_address_check_binds_a_selected_address_that_appears_later_and_restarts_only_when_the_set_changes() {
    local(async {
        let (lan, zerotier) = (address(LOOPBACK, "enp0s1", LAN), address("127.0.0.3", "ztabcdef12", ZEROTIER));
        let listed: Listed = Rc::new(RefCell::new(vec![lan.clone()]));
        let store = store();
        let port = free_port().await;
        let addresses = json!([LOOPBACK, "127.0.0.3"]);
        store.write_settings(&saved(json!({ "enabled": true, "port": port, "bindAddresses": addresses })));
        store.give_certificate();
        let gateway = Gateway::new(GatewayOptions { list_addresses: list(&listed), ..store.options() }).unwrap();
        let status = gateway.start().await.unwrap();
        assert_eq!((listening(&status), &*status.error), (vec![LOOPBACK], ABSENT));
        // A restart ends the pairing code, so a code that stays shows that there was none.
        gateway.create_pairing().await.unwrap();
        tick(90_000).await;
        let status = gateway.status().await.unwrap();
        assert_eq!(listening(&status), [LOOPBACK]);
        assert!(status.pairing_expires_at_ms > 0);
        // A saved address that is absent now stays selected when the user applies the settings again.
        let value = json!({ "enabled": true, "bindAddresses": addresses, "port": port });
        let status = gateway.update_settings(value.into()).await.unwrap();
        assert_eq!(status.to_json().get("bindAddresses").unwrap().to_value(), addresses);
        *listed.borrow_mut() = vec![lan.clone(), zerotier.clone()];
        let refresh = async || {
            tick(ADDRESS_CHECK_PERIOD.as_millis() as u64).await;
            gateway.status().await.unwrap()
        };
        let status = refresh().await;
        assert_eq!((listening(&status), &*status.error), (vec![LOOPBACK, "127.0.0.3"], ""));
        *listed.borrow_mut() = vec![lan.clone()];
        let status = refresh().await;
        assert_eq!((listening(&status), &*status.error), (vec![LOOPBACK], ABSENT));
        gateway.stop().await.unwrap();
        *listed.borrow_mut() = vec![lan, zerotier];
        assert!(!refresh().await.running && !refresh().await.running);
    });
}

#[test]
fn the_address_check_retries_a_busy_port_or_a_missing_openssl_only_when_the_addresses_change() {
    local(async {
        let listed: Listed = Rc::new(RefCell::new(on_loopback()));
        let occupied = TcpListener::bind((LOOPBACK, 0)).await.unwrap();
        let port = occupied.local_addr().unwrap().port();
        let own = listed.clone();
        let change = Box::new(move |options: &mut GatewayOptions| options.list_addresses = list(&own));
        let f = fixture(Setup { change, enabled: false, ..Setup::default() }).await;
        let busy = format!("Port {port} is in use.");
        assert_eq!(f.save(json!({ "port": port })).await.unwrap().error, busy);
        // The port is free now, but no check tries it while the addresses stay the same.
        end_listener(occupied);
        let check = async |ms: u64| {
            tick(ms).await;
            f.gateway.status().await.unwrap()
        };
        assert_eq!(check(120_000).await.error, busy);
        listed.borrow_mut().clear();
        let gone = check(ADDRESS_CHECK_PERIOD.as_millis() as u64).await;
        assert_eq!((gone.running, gone.error), (false, ABSENT.replace("127.0.0.3", LOOPBACK)));
        *listed.borrow_mut() = on_loopback();
        let status = check(ADDRESS_CHECK_PERIOD.as_millis() as u64).await;
        assert_eq!((status.running, &*status.error), (true, ""));

        // Unix only: uses a shell-script `openssl` stub with executable mode.
        #[cfg(unix)]
        {
            let store = store();
            let (log, openssl) = (at(&store.folder, "openssl.log"), at(&store.folder, "openssl"));
            std::fs::write(&openssl, format!("#!/bin/sh\necho run >> '{log}'\nexit 1\n")).unwrap();
            std::fs::set_permissions(&openssl, std::fs::Permissions::from_mode(0o755)).unwrap();
            let missing =
                Gateway::new(GatewayOptions { openssl, list_addresses: list(&listed), ..store.options() }).unwrap();
            missing.start().await.unwrap();
            let save = async |addresses: Value| {
                let value = json!({ "enabled": true, "bindAddresses": addresses, "port": free_port().await });
                missing.update_settings(value.into()).await.unwrap().error
            };
            assert_eq!(save(json!([LOOPBACK])).await, "ASB cannot create the phone certificate. Install openssl.");
            let runs = || read(&log).lines().count();
            tick(120_000).await;
            missing.status().await.unwrap();
            assert_eq!(runs(), 1);
            listed.borrow_mut().push(address("127.0.0.3", "ztabcdef12", ZEROTIER));
            save(json!([LOOPBACK, "127.0.0.3"])).await;
            assert_eq!(runs(), 2);
            listed.borrow_mut().pop();
            tick(ADDRESS_CHECK_PERIOD.as_millis() as u64).await;
            missing.status().await.unwrap();
            assert_eq!(runs(), 3);
        }
    });
}

/// 1.26.0 writes a reply in the step that makes it, so a change that is next in the queue does not take it back.
#[test]
fn a_reply_that_is_ready_gets_to_the_phone_when_the_listener_closes_directly_behind_it() {
    local_with_one_file_thread(async {
        for change in ["stop", "port", "off"] {
            for (path, has_token, code, status) in [
                ("pair", false, "", 200),
                ("pair", false, "wrong", 403),
                ("hello", true, "", 200),
                ("hello", false, "", 401),
                ("activity/usage?period=x", true, "", 400),
            ] {
                let f = fixture(Setup::default()).await;
                let (id, token) = f.pair("Test phone").await;
                let code = if code.is_empty() { f.code().await } else { code.to_owned() };
                let mut socket = f.socket().await;
                let free = hold_files();
                // A step that waits for its file, so that the one of the request and the change come behind it.
                let (gateway, rights) =
                    (f.gateway.clone(), json!({ "answer": true, "approve": true, "message": true }));
                let first =
                    spawn_local(async move { gateway.update_device_permissions(&id, rights.into()).await.unwrap() });
                settle().await;
                let request = if path == "pair" {
                    let body = json!({ "code": code, "deviceName": "Second" }).to_string();
                    format!("POST /phone/v1/pair HTTP/1.1\r\nHost: a\r\nContent-Length: {}\r\n\r\n{body}", body.len())
                } else {
                    let own = if has_token { &token } else { "none" };
                    format!("GET /phone/v1/{path} HTTP/1.1\r\nHost: a\r\nAuthorization: Bearer {own}\r\n\r\n")
                };
                socket.write(request).await;
                settle().await;
                let gateway = f.gateway.clone();
                let port = if change == "port" { free_port().await } else { f.port.get() };
                let value = json!({ "enabled": change != "off", "bindAddresses": [LOOPBACK], "port": port });
                let next = spawn_local(async move {
                    match change {
                        "stop" => gateway.stop().await.unwrap(),
                        _ => drop(gateway.update_settings(value.into()).await.unwrap()),
                    }
                });
                settle().await;
                drop(free);
                let reply = socket.rest().await;
                assert!(reply.starts_with(&format!("HTTP/1.1 {status} ")), "{change} {path} {status}: {reply:?}");
                assert!(reply.ends_with("\r\n0\r\n\r\n"), "{change} {path} {status}: {reply:?}");
                first.await.unwrap();
                next.await.unwrap();
                let devices = f.gateway.devices().await.unwrap();
                assert_eq!(devices.len(), 1 + usize::from((path, status) == ("pair", 200)));
                if let Some(paired) = devices.get(1) {
                    let token = reply.split_once("\"token\":\"").unwrap().1.split_once('"').unwrap().0;
                    assert_eq!(paired.token_sha256, sha256(token));
                    assert_eq!(read_json(&f.store.settings)["devices"][1]["tokenSha256"], sha256(token));
                }
            }
        }
    });
}

/// 1.26.0 gets a body one turn after the token check, also a complete one, so the refusal that needs it comes behind a stop that is next in the queue.
/// A new setting is saved first, and the refusal is out before the listener closes.
#[test]
fn a_refusal_that_needs_the_body_comes_behind_a_stop_that_is_next_in_the_queue() {
    const EMPTY_FILE: &str = "X-ASB-File-Name: a.txt\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n";
    let sized = |body: &str| format!("Content-Length: {}\r\n\r\n{body}", body.len());
    let decision = json!({ "requestId": "a".repeat(32), "decision": "allow" }).to_string();
    let cases = [
        ("threads/a/message", sized(r#"{"text":"x"}"#), false, 403),
        ("threads/a/answer", sized(&decision), false, 403),
        ("threads/a/answer", sized("{}"), true, 400),
        ("threads/a/mute", sized(r#"{"durationMs":1}"#), true, 400),
        ("files", EMPTY_FILE.to_owned(), true, 400),
    ];
    local_with_one_file_thread(async {
        for (path, rest, has_right, status) in cases {
            for is_stop in [true, false] {
                let f = fixture(Setup::default()).await;
                f.enable(json!({ "sendText": true, "answer": true, "approve": true, "message": true })).await;
                let (id, token) = f.pair("Test phone").await;
                let mut socket = f.socket().await;
                let free = hold_files();
                let rights = json!({ "answer": true, "approve": has_right, "message": has_right });
                let gateway = f.gateway.clone();
                let first =
                    spawn_local(async move { gateway.update_device_permissions(&id, rights.into()).await.unwrap() });
                settle().await;
                let head = format!("POST /phone/v1/{path} HTTP/1.1\r\nHost: a\r\nAuthorization: Bearer {token}\r\n");
                socket.write(head + &rest).await;
                settle().await;
                let gateway = f.gateway.clone();
                let off = json!({ "enabled": false, "bindAddresses": [LOOPBACK], "port": f.port.get() });
                let next = spawn_local(async move {
                    if is_stop {
                        gateway.stop().await.unwrap();
                    } else {
                        gateway.update_settings(off.into()).await.unwrap();
                    }
                });
                settle().await;
                drop(free);
                // On a busy PC, all file steps end before this thread goes on.
                std::thread::sleep(Duration::from_millis(20));
                let reply = socket.rest().await;
                if is_stop {
                    assert_eq!(reply, "", "{path} {status}");
                } else {
                    let is_whole =
                        reply.starts_with(&format!("HTTP/1.1 {status} ")) && reply.ends_with("\r\n0\r\n\r\n");
                    assert!(is_whole, "{path} {status}: {reply:?}");
                }
                first.await.unwrap();
                next.await.unwrap();
            }
        }
    });
}

/// Node.js gives libuv the positive number, which has no name there.
#[test]
fn a_failed_interface_list_has_the_text_of_node() {
    for number in [97, 24] {
        let wanted = format!(
            "A system error occurred: uv_interface_addresses returned Unknown system error {number} (Unknown system error {number})"
        );
        assert_eq!(interface_error_text(number), wanted);
    }
}
