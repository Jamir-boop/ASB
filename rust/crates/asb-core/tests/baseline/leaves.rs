//! The modules of part 1.0 against `fixtures/leaves.json`, which `fixtures/make-leaves.mjs` made with the baseline modules.

use std::sync::LazyLock;

use asb_core::platform::{Env, Platform};
use asb_core::references::{ReferenceError, reference_type, row_reference};
use asb_core::row::{BridgeCoverage, Row, RowHidden};
use asb_core::thread::Thread;
use asb_core::{
    app_raise, bridge_rows, classification, connector_accounts, focus, js, limits, message_text, names, opencode_app,
    opener, package_files, phone_files, references, row, uri,
};
use serde_json::{Value, json};

static VALUES: LazyLock<Value> = LazyLock::new(|| {
    let default = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/leaves.json");
    let file = std::env::var("ASB_LEAVES").unwrap_or_else(|_| default.into());
    js::parse(&std::fs::read_to_string(file).unwrap()).unwrap()
});

/// Runs `result` with the arguments of each row of a table, and fails with every row whose last value differs.
fn each(table: &str, result: impl Fn(&[Value]) -> Value) {
    let rows = VALUES[table].as_array().unwrap();
    assert!(rows.len() > 4, "{table}");
    let failures: Vec<String> = rows
        .iter()
        .filter_map(|row| {
            let (wanted, arguments) = row.as_array().unwrap().split_last().unwrap();
            let got = result(arguments);
            (got != *wanted).then(|| format!("{}\n  got    {got}\n  wanted {wanted}", json!(arguments)))
        })
        .collect();
    let shown = failures[..failures.len().min(10)].join("\n");
    assert!(failures.is_empty(), "{table}: {} of {} differ\n{shown}", failures.len(), rows.len());
}

fn str(value: &Value) -> &str {
    value.as_str().unwrap()
}

fn strings(value: &Value) -> Vec<&str> {
    value.as_array().unwrap().iter().map(str).collect()
}

fn env(value: &Value) -> Env {
    value.as_object().unwrap().iter().map(|(name, value)| (name.clone(), str(value).to_owned())).collect()
}

fn platform(value: &Value) -> Platform {
    [Platform::Linux, Platform::MacOs, Platform::Windows]
        .into_iter()
        .find(|platform| platform.name() == str(value))
        .unwrap()
}

fn row_of(value: &Value) -> Row {
    Row { fields: value.as_object().unwrap().clone(), hidden: RowHidden::default() }
}

#[test]
fn limits_are_the_constants_of_the_baseline() {
    use phone_files as files;
    let ours = json!({
        "MUTE_DURATIONS_MS": limits::MUTE_DURATIONS_MS,
        "DRAWER_DURATIONS_MS": limits::DRAWER_DURATIONS_MS,
        "SESSION_MESSAGE_WINDOW_MS": limits::SESSION_MESSAGE_WINDOW_MS,
        "MAX_ACTIVITY_MESSAGES": limits::MAX_ACTIVITY_MESSAGES,
        "MAX_ACTIVITY_BYTES": limits::MAX_ACTIVITY_BYTES,
        "MAX_MEMBER_REPLY_BYTES": limits::MAX_MEMBER_REPLY_BYTES,
        "CHAT_HISTORY_LIMIT": limits::CHAT_HISTORY_LIMIT,
        "MAX_CHAT_REPLY_BYTES": limits::MAX_CHAT_REPLY_BYTES,
        "BOARD_SYNC_MAX_BYTES": limits::BOARD_SYNC_MAX_BYTES,
        "BOARD_SYNC_MAX_ENTRIES": limits::BOARD_SYNC_MAX_ENTRIES,
        "MAX_REFERENCE_BYTES": references::MAX_REFERENCE_BYTES,
        "AGY_FOCUS_ERROR": focus::AGY_FOCUS_ERROR,
        "RUNE_SCHEMES": opencode_app::RUNE_SCHEMES,
        "MAX_FILE_BYTES": files::MAX_FILE_BYTES,
        "MAX_NAME_HEADER_BYTES": files::MAX_NAME_HEADER_BYTES,
        "MAX_NAME_BYTES": files::MAX_NAME_BYTES,
        "MAX_BASE_POINTS": files::MAX_BASE_POINTS,
        "UPLOAD_TIMEOUT_MS": files::UPLOAD_TIMEOUT_MS,
        "FILES_PROXY_TIMEOUT_MS": files::FILES_PROXY_TIMEOUT_MS,
        "RATE_LIMIT": files::RATE_LIMIT,
        "RATE_WINDOW_MS": files::RATE_WINDOW_MS,
        "RATE_MAP_LIMIT": files::RATE_MAP_LIMIT,
        "FOLDER_CAP_BYTES": files::FOLDER_CAP_BYTES,
        "FOLDER_CAP_COUNT": files::FOLDER_CAP_COUNT,
        "UNSENT_TTL_MS": files::UNSENT_TTL_MS,
        "SENT_TTL_MS": files::SENT_TTL_MS,
        "SWEEP_INTERVAL_MS": files::SWEEP_INTERVAL_MS,
        "MAX_FILES_PER_MESSAGE": files::MAX_FILES_PER_MESSAGE,
        "INVALID_FILE": files::INVALID_FILE,
        "FILE_TOO_LARGE": files::FILE_TOO_LARGE,
        "UPLOAD_SLOW": files::UPLOAD_SLOW,
        "TOO_MANY_FILES": files::TOO_MANY_FILES,
        "FILE_IN_FLIGHT": files::FILE_IN_FLIGHT,
        "FOLDER_FULL": files::FOLDER_FULL,
        "FILE_MISSING": files::FILE_MISSING,
        "ALLOWED_EXTENSIONS": files::ALLOWED_EXTENSIONS,
    });
    each("limits", |arguments| ours[str(&arguments[0])].clone());
    assert_eq!(VALUES["limits"].as_array().unwrap().len(), ours.as_object().unwrap().len());
    each("connectorDevices", |arguments| limits::is_connector_device(str(&arguments[0])).into());
}

#[test]
fn references_are_the_texts_of_the_baseline() {
    let failure = |error: ReferenceError| Value::from(format!("{}: {error}", error.code()));
    each("parseReference", |arguments| {
        references::parse_reference(str(&arguments[0])).map_or_else(failure, |reference| {
            assert_eq!(reference.to_string(), str(&arguments[0]));
            json!({
                "version": 1,
                "machineId": reference.machine_id(),
                "sourceId": reference.source_id(),
                "scopeTag": reference.scope_tag(),
                "type": reference.kind().name(),
                "appId": reference.app_id(),
            })
        })
    });
    each("parseShortReference", |arguments| {
        references::parse_short_reference(str(&arguments[0]))
            .map_or_else(failure, |(host, app_id)| json!({ "host": host, "appId": app_id }))
    });
    each("parseCompactReference", |arguments| {
        references::parse_compact_reference(str(&arguments[0]))
            .map_or_else(failure, |(machine_prefix, hash)| json!({ "machinePrefix": machine_prefix, "hash": hash }))
    });
    each("compactReference", |arguments| references::parse_reference(str(&arguments[0])).unwrap().compact().into());
    each("referenceRows", |arguments| {
        let row = row_of(&arguments[0]);
        let machine = "0123456789abcdef";
        let scope = "0123456789abcdef0123456789abcdef";
        let ids = [[machine, "codex", scope], ["", "codex", scope], [machine, "", scope], [machine, "codex", ""]];
        let references = ids.map(|[machine_id, source_id, scope_tag]| {
            match row_reference(&row, machine_id, source_id, scope_tag, "old-peer") {
                Ok(reference) => json!({ "reference": reference.to_string() }),
                Err(reason) => json!({ "referenceUnavailable": reason }),
            }
        });
        let kind = reference_type(&row).map(references::ReferenceType::name);
        let mut result = vec![json!(kind), json!(references::short_reference(&row))];
        result.extend(references);
        result.into()
    });
    each("scopeInput", |arguments| {
        let [data_dir, projects_dir] = [1, 2].map(|index| str(&arguments[index]).into());
        references::scope_input(str(&arguments[0]), &data_dir, &projects_dir, "/home/u").into()
    });
    each("scopeInputUnits", |arguments| {
        let [data_dir, projects_dir] = [1, 2].map(|index| {
            let unit = |unit: &Value| format!("\\u{:04x}", unit.as_u64().unwrap());
            let text: String = arguments[index].as_array().unwrap().iter().map(unit).collect();
            match js::parse_lossless(&format!("\"{text}\"")).unwrap() {
                js::Lossless::String(units) => units,
                other => panic!("{other:?}"),
            }
        });
        references::scope_input(str(&arguments[0]), &data_dir, &projects_dir, "/home/u").into()
    });
}

#[test]
fn classification_and_connector_accounts_have_the_results_of_the_baseline() {
    each("subagentInfo", |arguments| {
        let info = classification::subagent_info(arguments[0].as_object().unwrap()).unwrap();
        json!({
            "isSubagent": info.is_subagent,
            "parentThreadId": info.parent_thread_id,
            "depth": info.depth.map(js::number),
            "agentNickname": info.agent_nickname,
            "agentRole": info.agent_role,
        })
    });
    each("connectorTitles", |arguments| json!(connector_accounts::check_connector_title(str(&arguments[0]))));
    each("connectorAccounts", |arguments| {
        let text = |key: &str| arguments[1].get(key).and_then(Value::as_str);
        assert_eq!(text("app").is_some_and(connector_accounts::valid_connector_app), arguments[2] == true);
        let account = connector_accounts::account_of(str(&arguments[0]), text("app"), text("title"));
        json!({ "label": account.label, "app": account.app, "appName": account.app_name, "title": account.title })
    });
}

#[test]
fn phone_file_names_sizes_uploads_and_attachment_lines_have_the_results_of_the_baseline() {
    each("fileNames", |arguments| phone_files::safe_file_name(str(&arguments[0])).into());
    each("fileNameHeaders", |arguments| json!(phone_files::decode_file_name(str(&arguments[0]))));
    each("attachmentSizes", |arguments| phone_files::format_attachment_size(arguments[0].as_u64().unwrap()).into());
    each("attachments", |arguments| {
        let turn = &arguments[0];
        let is_user = turn["role"] == "user";
        let from_phone = turn.get("fromPhone") == Some(&Value::Bool(true));
        phone_files::apply_phone_attachments(str(&turn["text"]), is_user, from_phone, arguments[1] == true).map_or(
            Value::Null,
            |next| {
                let mut result = json!({ "text": next.text });
                if let Some(attachments) = next.attachments {
                    let list = attachments.iter().map(|file| json!({ "name": file.name, "size": file.size })).collect();
                    result["attachments"] = Value::Array(list);
                }
                result
            },
        )
    });
    each("uploads", |arguments| {
        let upload = || {
            let mut upload = phone_files::FileUpload::begin(arguments[0].as_str(), arguments[1].as_str(), 16)?;
            for size in arguments[2].as_array().unwrap() {
                upload.push(&vec![1; size.as_u64().unwrap() as usize])?;
            }
            upload.finish()
        };
        match upload() {
            Ok((name, data)) => json!({ "name": name, "size": data.len() }),
            Err(refusal) => json!({ "status": refusal.status, "error": refusal.message }),
        }
    });
    each("phoneFilesFolders", |arguments| {
        let options = phone_files::PhoneFilesOptions::new(str(&arguments[0]));
        phone_files::PhoneFiles::new(options)
            .map_or_else(|error| json!({ "error": error.to_string() }), |store| store.dir().into())
    });
    each("uriComponents", |arguments| {
        let text = str(&arguments[0]);
        json!([uri::encode_component(text), uri::decode_component(text)])
    });
}

#[test]
fn links_openers_and_desktop_entries_have_the_results_of_the_baseline() {
    each("runeLinks", |arguments| {
        opencode_app::open_code_rune_link(str(&arguments[0]), str(&arguments[1])).unwrap_or_default().into()
    });
    each("runeLinkUnits", |arguments| {
        let units: Vec<u16> =
            arguments[1].as_array().unwrap().iter().map(|unit| unit.as_u64().unwrap().try_into().unwrap()).collect();
        let id = String::from_utf16(&units).ok();
        id.and_then(|id| opencode_app::open_code_rune_link(str(&arguments[0]), &id)).unwrap_or_default().into()
    });
    each("isRuneLink", |arguments| opencode_app::is_open_code_rune_link(str(&arguments[0]), str(&arguments[1])).into());
    // The table has the results of Linux; Windows comes later.
    #[cfg(unix)]
    each("applicationFolders", |arguments| {
        let env = env(&arguments[0]);
        json!([opencode_app::application_folders(&env, "/home/u"), app_raise::mime_apps_folders(&env, "/home/u")])
    });
    let call = |call: opener::ProgramCall| json!({ "command": call.command, "args": call.args });
    each("openCommands", |arguments| {
        opener::open_command_for_url(str(&arguments[0]), platform(&arguments[1]))
            .map_or_else(|error| json!({ "error": error.to_string() }), call)
    });
    each("scopedCommands", |arguments| {
        call(opener::scoped_command("xdg-open", &["a", "b"], &env(&arguments[0]), platform(&arguments[1])))
    });
    each("openerEnvs", |arguments| {
        let env = env(&arguments[1]);
        json!(opener::opener_env(str(&arguments[0]), &env, platform(&arguments[2])).iter().collect::<Vec<_>>())
    });
    each("execPrograms", |arguments| app_raise::exec_program(str(&arguments[0])).into());
    each("defaultApplications", |arguments| {
        json!(app_raise::default_application(str(&arguments[0]), str(&arguments[1])))
    });
}

/// The Windows body of `path::resolve_here`.
#[test]
fn a_windows_path_with_no_drive_has_the_one_of_the_process_folder() {
    each("windowsPaths", |arguments| asb_core::path::win32::resolve(str(&arguments[0]), &[str(&arguments[1])]).into());
    #[cfg(windows)]
    {
        use asb_core::path::{resolve_dir, resolve_here};
        let folder = resolve_dir().unwrap();
        for name in ["\\pi", "/pi/../q", "\\", "C:\\pi", "pi"] {
            assert_eq!(resolve_here(name).unwrap(), asb_core::path::resolve(&folder, &[name]));
        }
        assert_eq!(resolve_here("\\pi").unwrap(), format!("{}\\pi", &folder[..2]));
    }
}

/// The seconds and nanoseconds on the disk: a file system of Linux also takes the times before 1970.
#[cfg(target_os = "linux")]
#[test]
fn a_file_time_has_the_digits_of_the_baseline_on_the_disk() {
    use std::os::unix::fs::MetadataExt;
    let file = tempfile::NamedTempFile::new().unwrap();
    each("fileTimes", |arguments| {
        asb_core::safe_file::set_file_time(file.path(), arguments[0].as_i64().unwrap()).unwrap();
        let info = file.path().metadata().unwrap();
        assert_eq!((info.mtime(), info.mtime_nsec()), (info.atime(), info.atime_nsec()));
        json!([info.mtime(), info.mtime_nsec()])
    });
}

/// Files of up to 4 EiB. Only a file system in memory has them.
#[cfg(target_os = "linux")]
#[test]
fn a_sum_of_file_sizes_is_a_number_of_java_script() {
    use asb_core::phone_files::{PhoneFileError, PhoneFiles, PhoneFilesOptions};
    let mut skipped = 0;
    for row in VALUES["phoneFolders"].as_array().unwrap() {
        let folder = tempfile::TempDir::new().unwrap();
        let is_made = row[0].as_array().unwrap().iter().enumerate().all(|(index, size)| {
            let id = folder.path().join(format!("{index:032}"));
            std::fs::create_dir(&id).unwrap();
            std::fs::File::create(id.join("a.txt")).unwrap().set_len(str(size).parse().unwrap()).is_ok()
        });
        if !is_made {
            skipped += 1;
            continue;
        }
        let store = PhoneFiles::new(PhoneFilesOptions::new(folder.path().to_str().unwrap())).unwrap();
        let status = store.status().unwrap();
        let status = js::stringify(&json!({ "count": status.count, "bytes": js::number(status.bytes) }));
        let upload = match store.receive("d", "b.txt", b"x") {
            Ok(_) => 200,
            Err(PhoneFileError::Refused(refusal)) => refusal.status,
            Err(error) => panic!("{error}"),
        };
        assert_eq!(json!([status, upload]), json!([row[1], row[2]]), "{row}");
    }
    println!("skipped: {skipped}");
}

/// The signal numbers of the table are the ones of Linux.
#[cfg(target_os = "linux")]
#[test]
fn an_opener_that_a_signal_ends_has_the_error_of_the_baseline() {
    each("openerSignals", |arguments| {
        let script = format!("ulimit -c 0; kill -{} $$", arguments[0]);
        let result =
            opener::run_opener("/bin/sh", &["-c", &script], &opener::OpenerOptions::default(), &Env::default());
        json!(result.err().map(|error| error.to_string()))
    });
}

/// The results of `runOpener` for the same calls: it opens the null device of the outputs for reading too, and a time limit of 0 is none.
#[cfg(target_os = "linux")]
#[test]
fn an_opener_can_read_its_outputs_and_has_no_limit_of_0() {
    let env = asb_core::platform::current_env();
    let options = opener::OpenerOptions { timeout: Some(std::time::Duration::ZERO), ..Default::default() };
    for script in ["cat <&0", "cat <&1", "cat <&2", "echo a >&1; echo b >&2", "sleep 0.3"] {
        assert_eq!(opener::run_opener("sh", &["-c", script], &options, &env), Ok(()), "{script}");
    }
}

/// The three inputs of repair 7: the parent of ASB ignores SIGCHLD, or blocks signals. The results are the ones of Node.js.
#[cfg(target_os = "linux")]
#[test]
fn an_opener_has_the_result_of_the_baseline_for_each_signal_state_of_the_parent() {
    use crate::support::{block_signal, ignore_signal, in_own_process};
    let name = "leaves::an_opener_has_the_result_of_the_baseline_for_each_signal_state_of_the_parent";
    if in_own_process(name, &[("ASB_TEST_STATE", "ignored")]).is_none() {
        in_own_process(name, &[("ASB_TEST_STATE", "blocked")]);
        in_own_process(name, &[("ASB_TEST_STATE", "started")]);
        return;
    }
    let state = std::env::var("ASB_TEST_STATE").unwrap();
    let open = |program: &str, args: &[&str]| {
        // Only `sleep` runs into its limit. On a busy PC the start of a program can take more than 500 ms.
        let limit = std::time::Duration::from_millis(if program == "sleep" { 500 } else { 20_000 });
        let options = opener::OpenerOptions { timeout: Some(limit), ..Default::default() };
        opener::run_opener(program, args, &options, &asb_core::platform::current_env()).map_err(|error| error.0)
    };
    if state == "blocked" {
        (1..32).for_each(block_signal);
    }
    for _ in 0..2 {
        if state != "blocked" {
            ignore_signal(17);
        }
        if state == "started" {
            asb_core::program::start(asb_core::platform::Runtime::Node);
        }
        assert_eq!(open("true", &[]), Ok(()));
        assert_eq!(open("false", &[]), Err("false failed (exit code 1).".into()));
        assert_eq!(open("sh", &["-c", "exit 3"]), Err("sh failed (exit code 3).".into()));
        assert_eq!(open("sleep", &["20"]), Err("sleep failed (SIGTERM).".into()));
    }
}

#[cfg(target_os = "linux")]
fn check_start_errors(table: &str) {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let folder = tempfile::TempDir::new().unwrap();
    let at = |name: &str| folder.path().join(name);
    std::fs::write(at("file"), "text").unwrap();
    for (name, body) in [("script", "exit ${#1}"), ("empty", "")] {
        std::fs::write(at(name), body).unwrap();
        std::fs::set_permissions(at(name), PermissionsExt::from_mode(0o755)).unwrap();
    }
    std::fs::create_dir(at("folder")).unwrap();
    symlink("loop", at("loop")).unwrap();
    let folder = folder.path().to_str().unwrap();
    each(table, |arguments| {
        let [program, search_path] = [0, 1].map(|index| str(&arguments[index]).replace('@', folder));
        let argument = "a".repeat(arguments[2].as_u64().unwrap() as usize);
        let env = Env::from_iter([("PATH".to_owned(), search_path)]);
        let result = opener::run_opener(&program, &[&argument], &opener::OpenerOptions::default(), &env);
        json!(result.err().map(|error| error.to_string().replace(folder, "@")))
    });
}

#[cfg(target_os = "linux")]
#[test]
fn an_opener_that_cannot_start_has_the_error_of_the_baseline() {
    check_start_errors("openerStartErrors");
}

/// `ELOOP` and `ENAMETOOLONG`.
#[cfg(target_os = "linux")]
#[test]
fn a_rare_start_error_of_an_opener_has_the_name_of_the_baseline() {
    check_start_errors("openerStartErrorNames");
}

#[test]
fn messages_names_and_row_values_have_the_results_of_the_baseline() {
    each("bodyHashes", |arguments| message_text::body_hash(str(&arguments[0])).into());
    each("messageBodies", |arguments| {
        let text = str(&arguments[0]);
        json!([message_text::message_body(text), message_text::message_text(text)])
    });
    each("names", |arguments| {
        let name = str(&arguments[0]);
        json!([names::valid_name(name), row::local_machine_name(name)])
    });
    each("suggestedNames", |arguments| names::suggest_name(str(&arguments[0]), strings(&arguments[1])).into());
    each("rowModels", |arguments| row::row_model_value(str(&arguments[0])).into());
    each("rowEfforts", |arguments| row::row_effort_value(str(&arguments[0])).into());
    each("rowTitles", |arguments| match str(&arguments[0]) {
        "" => "Untitled session".into(),
        title => row::cap_title(title).into(),
    });
    each("phoneMessageSources", |arguments| {
        let sources = arguments[0].as_array().unwrap().iter();
        let enabled = sources.filter(|source| source["enabled"] == true).map(|source| str(&source["provider"]));
        let [opencode, codex, agy, pi] = [1, 2, 3, 4].map(|index| arguments[index] == true);
        row::phone_message_source(enabled, BridgeCoverage { opencode, codex, agy, pi }).into()
    });
    each("rowTimes", |arguments| {
        let mut rows: Vec<Row> = arguments[0].as_array().unwrap().iter().map(row_of).collect();
        row::sort_by_row_time(&mut rows);
        json!(rows)
    });
    each("mergedRowTimes", |arguments| {
        let row = |(place, values): (usize, &Value)| {
            let mut row = Row::default();
            row.set(row::key::ID, format!("r{}", values[1]));
            row.set("place", place);
            if values[0] != -1 {
                row.set(row::key::UPDATED_AT_MS, values[0].clone());
            }
            row
        };
        let mut rows: Vec<Row> = arguments[0].as_array().unwrap().iter().enumerate().map(row).collect();
        row::sort_by_row_time(&mut rows);
        rows.iter().map(|row| row.fields["place"].clone()).collect()
    });
}

#[test]
fn bridge_waits_and_the_agy_walk_have_the_results_of_the_baseline() {
    each("bridgeWaits", |arguments| {
        let ms = |value: &Value, key: &str| value.get(key).and_then(Value::as_f64).unwrap_or_default();
        let flag = |key: &str| arguments[0].get(key) == Some(&Value::Bool(true));
        let mut thread = Thread {
            awaiting_permission: flag("awaitingPermission"),
            pending_tool_at_ms: ms(&arguments[0], "pendingToolAtMs"),
            latest_blocking_question_at_ms: ms(&arguments[0], "latestBlockingQuestionAtMs"),
            latest_user_question_at_ms: ms(&arguments[0], "latestUserQuestionAtMs"),
            question_non_blocking: flag("questionNonBlocking"),
            ..Thread::default()
        };
        let waits = bridge_rows::BridgeWaits {
            approvals: ms(&arguments[1], "approvals") as u64,
            questions: ms(&arguments[1], "questions") as u64,
            approval_at_ms: ms(&arguments[1], "approvalAtMs"),
            question_at_ms: ms(&arguments[1], "questionAtMs"),
        };
        bridge_rows::apply_bridge_waits(&mut thread, &waits);
        json!([
            thread.awaiting_permission,
            js::number(thread.pending_tool_at_ms),
            thread.awaiting_user_input,
            thread.user_question_blocking,
            js::number(thread.latest_blocking_question_at_ms),
            js::number(thread.latest_user_question_at_ms),
            thread.question_non_blocking,
        ])
    });
    each("listenOn", |arguments| focus::is_kitty_listen_on(str(&arguments[0])).into());
    each("agyProcess", |arguments| {
        let read = |pid: u32, name: &str| {
            let process = arguments[1].as_array().unwrap().iter().find(|process| process["pid"] == pid);
            process
                .and_then(|process| process[name].as_str())
                .map(str::to_owned)
                .ok_or_else(|| std::io::ErrorKind::NotFound.into())
        };
        focus::agy_process(600, read)
            .map_or(Value::Null, |agy| json!({ "agyPid": agy.pid, "agyStartTicks": agy.start_ticks }))
    });
}

/// On Windows the paths of this table resolve to a drive.
#[cfg(unix)]
#[test]
fn the_reuse_check_has_the_answers_of_the_baseline() {
    use asb_core::reader::{FileChange, FileScan, WatchState};
    each("reuseChecks", |arguments| {
        let texts = |key: &str| strings(&arguments[0][key]).into_iter().map(str::to_owned).collect::<Vec<_>>();
        let change = |file_path| FileChange { file_path, index: false };
        let state = WatchState {
            changes: texts("changed").into_iter().map(change).collect(),
            directories: texts("directories"),
            recursive: texts("recursive"),
            ..WatchState::default()
        };
        let scan = FileScan::trusted(state, platform(&arguments[0]["platform"]));
        let answers = VALUES["reuseChecks"][0][1].as_array().unwrap().iter();
        answers.map(|answer| json!([answer[0], scan.can_reuse(str(&answer[0]))])).collect()
    });
}

#[test]
fn the_package_files_are_the_files_of_the_baseline() {
    // 2.0.0 has no source files of the programs any more. All other files are the ones of 1.26.0, in the same order.
    let is_gone = |file: &str| match file.split_once('/') {
        Some(("src", name)) => name != "build.txt",
        Some(("scripts", name)) => !matches!(
            name,
            "asb"
                | "asb.mjs"
                | "asb-console-input.ps1"
                | "asb-desktop.mjs"
                | "asb-package.mjs"
                | "asb-tray.ps1"
                | "asb-update.mjs"
        ),
        _ => matches!(file, "bridge/dist/hook.js" | "bridge/dist/relay.js" | "bridge/dist/server.js"),
    };
    let files = VALUES["runtimeFiles"].as_array().unwrap().iter().map(|row| str(&row[0]));
    let (gone, kept): (Vec<_>, Vec<_>) = files.partition(|file| is_gone(file));
    assert_eq!(kept, package_files::RUNTIME_FILES);
    assert_eq!((gone.len(), kept.len()), (96, 79));
    each("executableFiles", |arguments| package_files::executable(str(&arguments[0])).into());
    each("safeRelativeFiles", |arguments| package_files::safe_relative_file(str(&arguments[0])).into());
}

/// 1.26.0 has no programs. The static one starts on a system with another loader, so its engine must not update with the other one.
#[test]
fn an_engine_updates_with_a_program_that_starts_on_its_system() {
    let systems = ["linux-x64", "linux-arm64", "linux-x64-musl", "win32-x64"];
    let names = |is_static| systems.map(|system| package_files::own_program_name(system, is_static));
    assert_eq!(names(false), ["asb", "asb", "asb", "asb.exe"]);
    assert_eq!(names(true)[..3], ["asb-musl", "asb-musl", "asb"]);
    for (system, name) in systems[..3].iter().zip(names(true)) {
        assert!(package_files::program_names(system).contains(&name), "{system}");
    }
}
