//! The files of the phone access and their checks.

use super::*;

fn switches(status: &PhoneStatus) -> [bool; 3] {
    [status.send_text, status.answer, status.approve]
}

#[test]
fn a_new_install_defaults_all_switches_on_and_toggling_message_text_leaves_answer_and_approve_independent() {
    local(async {
        let base = |extra: Value| {
            let mut value = json!({ "enabled": false, "bindAddresses": [], "port": 4630 });
            value.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            Lossless::from(value)
        };
        let store = store();
        let gateway = store.gateway();
        gateway.start().await.unwrap();
        for (value, wanted) in [
            (json!({}), [true, true, true]),
            (json!({ "sendText": false }), [false, true, true]),
            (json!({ "sendText": true }), [true, true, true]),
            (json!({ "answer": false }), [true, false, true]),
            (json!({ "approve": false }), [true, false, false]),
        ] {
            assert_eq!(switches(&gateway.update_settings(base(value)).await.unwrap()), wanted);
        }
    });
}

#[test]
fn phone_defaults_keep_the_listener_off_with_switches_on_and_paths_use_home_when_xdg_config_home_is_empty() {
    local(async {
        let store = store();
        let gateway = store.gateway();
        let empty = env(&[("HOME", &store.home), ("XDG_CONFIG_HOME", "")]);
        let settings = phone_settings_path(&empty, Platform::Linux, &store.home);
        assert_eq!(settings, at(&store.folder, ".config/asb/phone.json"));
        let tls = phone_tls_dir(&env(&[("HOME", &store.home)]), Platform::Linux, &store.home);
        assert_eq!(tls, at(&store.folder, ".config/asb/phone-tls"));
        assert_eq!((PHONE_API_VERSION, DEFAULT_PHONE_PORT), (1, 4630));
        let status = gateway.start().await.unwrap();
        let wanted = r#"{"enabled":false,"bindAddresses":[],"port":4630,"sendText":true,"answer":true,"approve":true,"message":true,"addresses":[],"listening":[],"running":false,"error":"","warning":"","fingerprint":"","devices":[],"pairing":{"expiresAtMs":0}}"#;
        assert_eq!(js::stringify_lossless(&status.to_json()), wanted);
        assert_eq!(gateway.create_pairing().await, Err(HttpError::new(400, "Turn on phone access first.")));
        assert!(!exists(&store.settings));
        assert_eq!(
            Gateway::new(GatewayOptions { local_port: 0, ..store.options() }).err(),
            Some(HttpError::new(400, "Invalid ASB port."))
        );
    });
}

#[test]
fn per_phone_defaults_strict_device_file_private_writes_restart_and_revoke() {
    local(async {
        let store = store();
        let devices = store.next_to_settings("phone-devices.json");
        let id = "012345abcdef";
        let original = saved(json!({ "devices": [device(id, "Phone", "synthetic")] }));
        store.write_settings(&original);
        let on = json!({ "answer": true, "approve": true, "message": true });
        let off = json!({ "answer": false, "approve": false, "message": false });
        let shown = |status: PhoneStatus| js::stringify_lossless(&status.to_json().get("devices").unwrap().clone());
        let visible = |rights: &Value| {
            let mut value = json!({ "id": id, "name": "Phone", "createdAtMs": 1, "lastSeenAtMs": 0 });
            value.as_object_mut().unwrap().extend(rights.as_object().unwrap().clone());
            json!([value]).to_string()
        };
        assert_eq!(shown(store.gateway().status().await.unwrap()), visible(&on));
        let entry = |rights: Value| json!({ "schema": 1, "devices": { id: rights } }).to_string();
        for bad in [
            "{".to_owned(),
            json!({ "schema": 2, "devices": { id: off } }).to_string(),
            entry(json!({ "answer": 1, "approve": false, "message": false })),
            entry(json!({ "answer,approve,message": false })),
        ] {
            std::fs::write(&devices, bad).unwrap();
            assert_eq!(shown(store.gateway().status().await.unwrap()), visible(&on));
        }
        let gateway = store.gateway();
        let set = async |id: &str, rights: &Value| gateway.update_device_permissions(id, rights.clone().into()).await;
        assert_eq!(set("000000000000", &on).await.unwrap_err().status_code, 400);
        let extra = json!({ "answer": false, "approve": false, "message": false, "extra": false });
        assert_eq!(set(id, &extra).await.unwrap_err().status_code, 400);
        assert_eq!(shown(set(id, &off).await.unwrap()), visible(&off));
        assert_eq!(read_json(&devices), json!({ "schema": 1, "devices": { id: off } }));
        #[cfg(unix)]
        assert_eq!(mode(&devices), 0o600);
        assert_eq!(read(&store.settings), original.to_string());
        let restarted = store.gateway();
        assert_eq!(shown(restarted.status().await.unwrap()), visible(&off));
        assert_eq!(restarted.revoke_device(id).await.unwrap().devices, []);
        assert_eq!(read_json(&devices), json!({ "schema": 1, "devices": {} }));
    });
}

#[test]
fn a_connector_device_always_may_send_messages_a_phone_with_the_message_right_off_may_not() {
    local(async {
        let store = store();
        let (connector, phone) = ("aaaaaaaaaaaa", "bbbbbbbbbbbb");
        let devices = [device(connector, "Claude connector (x)", "connector"), device(phone, "Phone", "phone")];
        store.write_settings(&saved(json!({ "devices": devices })));
        let gateway = store.gateway();
        let off = || json!({ "answer": false, "approve": false, "message": false }).into();
        gateway.update_device_permissions(connector, off()).await.unwrap();
        let status = gateway.update_device_permissions(phone, off()).await.unwrap();
        let rights = |device: &PhoneDevice| (device.rights.answer, device.rights.approve, device.rights.message);
        assert_eq!(
            status.devices.iter().map(rights).collect::<Vec<_>>(),
            [(false, false, true), (false, false, false)]
        );
        assert_eq!(gateway.device_denial(connector, Right::Message), None);
        assert_eq!(gateway.device_denial(connector, Right::Answer), Some("This phone may not answer questions."));
        assert_eq!(gateway.device_denial(phone, Right::Message), Some("This phone may not send messages."));
    });
}

#[test]
fn invalid_phone_settings_replace_phone_json_bad_and_set_a_warning() {
    local(async {
        let store = store();
        let own = device(&"a".repeat(12), "Phone", "x");
        let with_device = |key: &str, value: Value| {
            let mut changed = own.clone();
            changed[key] = value;
            json!({ "devices": [changed] })
        };
        let nine: Vec<String> = (0..9).map(|number| format!("10.0.0.{number}")).collect();
        let mut cases = vec!["{".to_owned(), "null".to_owned()];
        let extras = [
            json!({ "schema": 1 }),
            json!({ "schema": 3 }),
            json!({ "bindAddress": "" }),
            json!({ "enabled": 1 }),
            json!({ "bindAddresses": "" }),
            json!({ "bindAddresses": [1] }),
            json!({ "bindAddresses": ["10.0.0.1", "10.0.0.1"] }),
            json!({ "bindAddresses": nine }),
            json!({ "port": 1023 }),
            json!({ "port": 65536 }),
            json!({ "port": 4630.5 }),
            json!({ "extra": true }),
            json!({ "sendText": 1 }),
            json!({ "sendText": "true" }),
            json!({ "sendText": null }),
            json!({ "devices": {} }),
            json!({ "devices": vec![own.clone(); 9] }),
            json!({ "devices": [null] }),
            with_device("id", "ABC".into()),
            with_device("name", "".into()),
            with_device("name", "x".repeat(65).into()),
            with_device("name", "line\nbreak".into()),
            with_device("name", "\u{85}".into()),
            with_device("tokenSha256", "A".repeat(64).into()),
            with_device("createdAtMs", (-1).into()),
            with_device("lastSeenAtMs", 1.5.into()),
            with_device("token", "secret".into()),
            json!({ "devices": [own, own] }),
        ];
        cases.extend(extras.into_iter().map(|extra| saved(extra).to_string()));
        let bad = format!("{}.bad", store.settings);
        for text in cases {
            store.write_settings_text(&text);
            std::fs::write(&bad, "old").unwrap();
            let gateway = store.gateway();
            let status = gateway.start().await.unwrap();
            assert_eq!(status.warning, "ASB moved an invalid phone.json to phone.json.bad.", "{text}");
            assert_eq!((status.enabled, status.devices.len()), (false, 0));
            assert_eq!(read(&bad), text);
            assert!(!exists(&store.settings));
            gateway.stop().await.unwrap();
        }
    });
}

#[test]
fn a_phone_json_without_switch_keys_defaults_them_on_and_saving_writes_all_switches_explicitly() {
    local(async {
        for (value, wanted) in
            [(json!({}), true), (json!({ "sendText": true }), true), (json!({ "sendText": false }), false)]
        {
            let store = store();
            store.write_settings(&saved(value.clone()));
            let gateway = store.gateway();
            let status = gateway.start().await.unwrap();
            assert_eq!(
                (&*status.warning, status.send_text, status.answer, status.approve, status.message),
                ("", wanted, true, true, true),
                "{value}"
            );
            let next = json!({ "enabled": false, "bindAddresses": [], "port": 4631 });
            gateway.update_settings(next.into()).await.unwrap();
            let extra = json!({ "port": 4631, "sendText": wanted, "answer": true, "approve": true });
            assert_eq!(read_json(&store.settings), saved(extra));
        }
    });
}

#[test]
fn a_schema_1_phone_json_loads_as_schema_2_and_saves_as_schema_2_at_the_next_save() {
    local(async {
        let store = store();
        let own = device(&"a".repeat(12), "Phone", "x");
        for (old_address, addresses) in [("", json!([])), ("192.168.50.4", json!(["192.168.50.4"]))] {
            let old =
                json!({ "schema": 1, "enabled": false, "bindAddress": old_address, "port": 4631, "devices": [own] });
            store.write_settings(&old);
            let gateway = store.gateway();
            let status = gateway.start().await.unwrap();
            assert_eq!((&*status.warning, status.port, &*status.devices[0].id), ("", 4631, "aaaaaaaaaaaa"));
            assert_eq!(status.to_json().get("bindAddresses").unwrap().to_value(), addresses);
            assert_eq!(read_json(&store.settings), old);
            gateway.revoke_device(&"c".repeat(12)).await.unwrap();
            let new = saved(json!({
                "bindAddresses": addresses, "port": 4631, "devices": [own],
                "sendText": true, "answer": true, "approve": true
            }));
            assert_eq!(read_json(&store.settings), new);
        }
    });
}

#[test]
fn a_phone_json_with_answer_loads_it_and_on_answer_fires_only_for_a_saved_on() {
    #[derive(Default)]
    struct Heard(RefCell<Vec<(&'static str, bool)>>);
    impl PhoneEvents for Heard {
        fn answer(&self, is_on: bool) {
            self.0.borrow_mut().push(("answer", is_on));
        }
        fn approve(&self, is_on: bool) {
            self.0.borrow_mut().push(("approve", is_on));
        }
    }
    local(async {
        let store = store();
        for (value, answer, approve, wanted) in [
            (json!({ "sendText": true, "answer": true }), true, true, &[][..]),
            (
                json!({ "enabled": true, "sendText": true, "answer": true, "approve": false }),
                true,
                false,
                &[("answer", true)],
            ),
            (json!({ "answer": false, "approve": false }), false, false, &[]),
            (
                json!({ "enabled": true, "sendText": true, "answer": true, "approve": true }),
                true,
                true,
                &[("answer", true), ("approve", true)],
            ),
            (json!({ "approve": false }), true, false, &[]),
        ] {
            store.write_settings(&saved(value.clone()));
            let heard = Rc::new(Heard::default());
            let gateway = Gateway::new(GatewayOptions { events: heard.clone(), ..store.options() }).unwrap();
            let status = gateway.status().await.unwrap();
            assert_eq!((&*status.warning, status.answer, status.approve), ("", answer, approve), "{value}");
            assert_eq!(*heard.0.borrow(), wanted, "{value}");
            // Saved on but no listener runs.
            assert!(!gateway.answer_ready() && !gateway.approve_ready());
        }
        for bad in [json!({ "answer": "yes" }), json!({ "approve": "yes" })] {
            store.write_settings(&saved(bad));
            assert!(store.gateway().status().await.unwrap().warning.contains("phone.json.bad"));
        }
    });
}

#[test]
fn a_missing_bad_or_unreadable_phone_message_json_defaults_on_moves_nothing_to_bad_and_only_explicit_false_turns_it_off()
 {
    local(async {
        let store = store();
        store.write_settings(&saved(json!({ "sendText": true })));
        let file = store.next_to_settings("phone-message.json");
        let (bad, settings_bad) = (format!("{file}.bad"), format!("{}.bad", store.settings));
        for text in [
            "{",
            "null",
            "[]",
            r#"{"schema":2,"message":false}"#,
            r#"{"schema":1,"message":"yes"}"#,
            r#"{"schema":1,"message":false,"extra":1}"#,
        ] {
            std::fs::write(&file, text).unwrap();
            let status = store.gateway().status().await.unwrap();
            assert_eq!((status.message, &*status.warning), (true, ""), "{text}");
            assert!(!exists(&bad) && !exists(&settings_bad));
        }
        // Only the exact schema 1 false file turns the switch off.
        std::fs::write(&file, r#"{"schema":1,"message":false}"#).unwrap();
        let status = store.gateway().status().await.unwrap();
        assert_eq!((status.message, &*status.warning), (false, ""));
        // An unreadable file (a folder) defaults on too, with no .bad.
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir(&file).unwrap();
        assert!(store.gateway().status().await.unwrap().message);
        assert!(!exists(&settings_bad));
        std::fs::remove_dir(&file).unwrap();
        // The saved valid true file loads as on.
        std::fs::write(&file, r#"{"schema":1,"message":true}"#).unwrap();
        assert!(store.gateway().status().await.unwrap().message);
        // An older ASB's phone.json (no switch keys) still loads with no .bad, and switches default on.
        store.write_settings(&saved(json!({ "enabled": true, "bindAddresses": [LOOPBACK] })));
        std::fs::remove_file(&file).unwrap();
        let status = store.gateway().status().await.unwrap();
        assert_eq!(
            (&*status.warning, status.message, status.send_text, status.answer, status.approve),
            ("", true, true, true, true)
        );
    });
}

/// `load`: an error of the read that is not a missing file goes up, and the next call tries again.
#[test]
fn a_phone_json_that_cannot_be_read_is_read_again_at_the_next_call() {
    local(async {
        let store = store();
        std::fs::create_dir_all(&store.settings).unwrap();
        let gateway = store.gateway();
        let error = gateway.status().await.unwrap_err();
        assert_eq!((error.status_code, &*error.message), (500, "EISDIR: illegal operation on a directory, read"));
        std::fs::remove_dir(&store.settings).unwrap();
        store.write_settings(&saved(json!({ "port": 4700 })));
        assert_eq!(gateway.status().await.unwrap().port, 4700);
        // Only the first good load reads the file.
        store.write_settings(&saved(json!({ "port": 4701 })));
        assert_eq!(gateway.status().await.unwrap().port, 4700);
    });
}

/// PHN-089: when the rights of a revoked phone cannot be saved, they go in memory and the status has a warning.
#[test]
fn a_revoke_whose_rights_cannot_be_saved_gives_a_warning() {
    local(async {
        let store = store();
        let id = "012345abcdef";
        store.write_settings(&saved(json!({ "devices": [device(id, "Phone", "synthetic")] })));
        let gateway = store.gateway();
        let off = json!({ "answer": false, "approve": false, "message": false });
        gateway.update_device_permissions(id, off.into()).await.unwrap();
        std::fs::create_dir(store.next_to_settings("phone-devices.json.tmp")).unwrap();
        let status = gateway.revoke_device(id).await.unwrap();
        assert_eq!((status.devices.len(), &*status.warning), (0, "ASB cannot remove saved phone permissions."));
        assert_eq!(gateway.device_denial(id, Right::Message), None);
    });
}

/// `server` takes the port: the files of an engine with the normal paths stay in its state folder, and other settings have them next to the file.
#[test]
fn the_phone_files_are_in_the_state_folder_or_next_to_other_settings() {
    let store = store();
    assert_eq!(store.gateway().files().dir(), at(&store.folder, "state/asb/phone-files"));
    let options = GatewayOptions { settings_path: at(&store.folder, "x/phone.json"), ..store.options() };
    assert_eq!(Gateway::new(options).unwrap().files().dir(), at(&store.folder, "x/phone-files"));
    let options = GatewayOptions { files_dir: Some(at(&store.folder, "own")), ..store.options() };
    assert_eq!(Gateway::new(options).unwrap().files().dir(), at(&store.folder, "own"));
}

/// PHN-402: the files can be links, for example into a folder of dotfiles.
/// Unix only: creates POSIX symlinks and checks file modes.
#[cfg(unix)]
#[test]
fn a_linked_file_is_read_and_the_next_save_replaces_the_link() {
    local(async {
        let store = store();
        let phone = saved(json!({ "devices": [device("012345abcdef", "Phone", "a")] }));
        store.write_settings(&phone);
        let rights = json!({ "answer": false, "approve": true, "message": true });
        let devices = json!({ "schema": 1, "devices": { "012345abcdef": rights } });
        let message = json!({ "schema": 1, "message": true });
        let link = |name: &str, value: &Value| {
            let (target, file) = (at(&store.folder, name), store.next_to_settings(name));
            std::fs::write(&target, value.to_string()).unwrap();
            std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o644)).unwrap();
            let _ = std::fs::remove_file(&file);
            std::os::unix::fs::symlink(&target, &file).unwrap();
        };
        link("phone.json", &phone);
        link("phone-devices.json", &devices);
        link("phone-message.json", &message);
        let gateway = store.gateway();
        let status = gateway.status().await.unwrap();
        assert!(status.message && status.devices.len() == 1);
        assert!(gateway.device_denial("012345abcdef", Right::Answer).is_some());
        let modes =
            ["phone.json", "phone-devices.json", "phone-message.json"].map(|name| mode(&at(&store.folder, name)));
        assert_eq!(modes, [0o600, 0o644, 0o644]);
        gateway.revoke_device("012345abcdef").await.unwrap();
        assert!(!std::fs::symlink_metadata(&store.settings).unwrap().is_symlink());
        assert_eq!(read_json(&at(&store.folder, "phone.json")), phone, "the target stays");
        // An invalid file: the link moves away, and its target stays.
        std::fs::remove_file(&store.settings).unwrap();
        link("phone.json", &json!({}));
        assert!(!store.gateway().status().await.unwrap().warning.is_empty());
        assert!(std::fs::symlink_metadata(format!("{}.bad", store.settings)).unwrap().is_symlink());
        assert!(!exists(&store.settings) && exists(&at(&store.folder, "phone.json")));
    });
}
