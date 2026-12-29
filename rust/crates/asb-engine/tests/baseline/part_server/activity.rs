//! The reads of the Messages and Usage windows, and the usage files. The windows and the files themselves have their own tests.

use super::*;

const THREAD: &str = "/api/activity/thread";
const EXPORT: &str = "/api/usage/export";
const IMPORT: &str = "/api/usage/import";
const BACKUP: &str = "/api/usage/backup";
const BACKUP_SETTINGS: &str = "/api/usage/backup/settings";
const BACKUP_NOW: &str = "/api/usage/backup/now";

/// `asb-server.test.mjs` 68
#[test]
fn an_activity_report_has_a_tag_that_its_time_does_not_change() {
    run(async {
        for (kind, fake) in [("messages", "report"), ("usage", "usage")] {
            let engine = setup(kind, json!([])).start().await;
            let path = format!("/api/activity/{kind}");
            let first = engine.get(&path).await;
            let mut content = first.json();
            content.as_object_mut().unwrap().shift_remove("nowMs");
            let tag = tag_of(&js::stringify(&content));
            assert_eq!((first.header("etag"), first.header("cache-control")), (Some(&*tag), Some("no-store")));
            assert_eq!(first.header("content-encoding"), None);
            engine.clock.add(1);
            let later = engine.get(&path).await;
            assert_eq!(later.header("etag"), Some(&*tag));
            assert_ne!(later.body, first.body);
            let cached = engine.get_with(&path, &[("if-none-match", &tag), ("accept-encoding", "gzip")]).await;
            assert_eq!((cached.status, cached.header("etag"), cached.sent.len()), (304, Some(&*tag), 0));
            assert_eq!((cached.header("cache-control"), cached.header("content-encoding")), (Some("no-store"), None));
            let zipped = engine.get_with(&path, &[("accept-encoding", "gzip")]).await;
            assert_eq!((zipped.header("etag"), zipped.header("vary")), (Some(&*tag), Some("Accept-Encoding")));
            assert_eq!((zipped.header("content-encoding"), &zipped.body), (Some("gzip"), &later.body));
            let refused = engine.get_with(&path, &[("accept-encoding", "gzip;q=0")]).await;
            assert_eq!((refused.header("content-encoding"), &refused.body), (None, &later.body));
            let mut report = first.json();
            report["rows"] = json!(["changed"]);
            engine.fakes.replies.borrow_mut().insert(fake.to_owned(), report);
            let changed = engine.get_with(&path, &[("if-none-match", &tag)]).await;
            assert_eq!(changed.status, 200);
            assert_ne!(changed.header("etag"), Some(&*tag));
            let invalid = engine.get_with(&format!("{path}?period=bad"), &[("accept-encoding", "gzip")]).await;
            assert_eq!((invalid.status, invalid.header("etag"), invalid.header("content-encoding")), (400, None, None));
            engine.fakes.fail(fake, 0, "made-up failure");
            let failed = engine.get_with(&path, &[("accept-encoding", "gzip")]).await;
            assert_eq!(failed.error(), (500, "Cannot read the ASB activity.".to_owned()));
            assert_eq!((failed.header("etag"), failed.header("content-encoding")), (None, None));
        }
    });
}

impl Engine {
    /// The error of a read that no service gets.
    async fn refused(&self, path: &str) -> String {
        let answer = self.get(path).await;
        assert_eq!(self.calls(), NONE, "{path}");
        assert_eq!((answer.status, answer.header("cache-control")), (400, Some("no-store")), "{path}");
        answer.error().1
    }

    /// The call of a good read of a thread, without its period.
    async fn thread(&self, query: &str) -> Value {
        let answer = self.get(&format!("{THREAD}?{query}")).await;
        assert_eq!(
            (answer.status, answer.header("etag"), answer.header("cache-control")),
            (200, None, Some("no-store"))
        );
        let calls = self.calls();
        assert_eq!((calls.len(), &calls[0][0]), (1, &json!("thread")));
        calls[0][2].clone()
    }
}

/// `activity-messages.test.mjs` 352
#[test]
fn the_activity_routes_check_the_period_the_seats_and_the_text_query() {
    run(async {
        let engine = setup("messages", json!([])).start().await;
        for (query, period, with_labels) in [
            ("?period=24h", "24h", true),
            ("", "7d", true),
            ("?period=30d", "30d", true),
            ("?period=7d&text=0", "7d", false),
        ] {
            assert_eq!(engine.get(&format!("/api/activity/messages{query}")).await.status, 200);
            assert_eq!(engine.calls(), [json!(["report", period, with_labels])]);
        }
        assert_eq!(engine.thread("period=30d&seat=x").await, json!({ "limit": 60, "seat": "x" }));
        let pair = json!({ "limit": 60, "a": "x", "b": "unknown:aaaa" });
        assert_eq!(engine.thread("a=x&b=unknown%3Aaaaa").await, pair);
        assert_eq!(engine.thread("period=24h&all=1&limit=5").await, json!({ "limit": 5, "all": true }));
        for path in [
            "/api/activity/messages?period=90d",
            "/api/activity/messages?period=all",
            "/api/activity/messages?period=1y",
            "/api/activity/thread?period=&seat=x",
            "/api/activity/thread?period=90d&seat=x",
        ] {
            assert_eq!(engine.refused(path).await, "Invalid period.", "{path}");
        }
        let long = format!("seat={}", "x".repeat(513));
        for query in [
            "",
            "seat=",
            "a=x",
            "seat=x&a=y&b=z",
            "seat=x&seat=y",
            "seat=x%0Ay",
            &long,
            "seat=x&extra=1",
            "seat=x&text=0",
            "all=0",
            "all=true",
            "all=1&all=1",
            "all=1&seat=x",
            "all=1&a=x&b=y",
            "all=1&status=held",
            "status=accepted",
            "status=",
            "status=Held",
            "status=held&status=held",
            "status=held&seat=x",
            "status=held&a=x&b=y",
            "status=held&text=0",
            "limit=60",
            "from=1000&to=2000",
        ] {
            assert_eq!(engine.refused(&format!("{THREAD}?{query}")).await, "Invalid session.", "{query}");
        }
        for query in ["text=1", "text=", "text=0&text=0"] {
            assert_eq!(engine.refused(&format!("/api/activity/messages?{query}")).await, "Invalid query.");
        }
        for path in ["/api/activity/thread?seat=x", "/api/activity/messages"] {
            assert_eq!(engine.get_with(path, &[("origin", "https://example.com")]).await.status, 403);
            assert_eq!(engine.get_with(path, &[("sec-fetch-site", "cross-site")]).await.status, 403);
            assert_eq!(engine.post(path, &json!({})).await.status, 405);
        }
        for path in ["/api/activity/unknown", "/api/activity/usage?period=30d"] {
            assert_eq!(engine.get(path).await.status, 404);
        }
        let engine = setup("usage", json!([])).start().await;
        for (query, period) in [("?period=90d", "90d"), ("?period=all", "all"), ("", "30d"), ("?period=24h", "24h")] {
            let answer = engine.get(&format!("/api/activity/usage{query}")).await;
            assert_eq!((answer.status, answer.header("cache-control")), (200, Some("no-store")));
            assert_eq!(engine.calls(), [json!(["usage", period])]);
        }
        assert_eq!(engine.refused("/api/activity/usage?period=1y").await, "Invalid period.");
    });
}

/// `activity-messages.test.mjs` 736, 753, and 769
#[test]
fn a_thread_takes_one_status_a_limit_and_a_span_of_all_messages() {
    run(async {
        let engine = setup("messages", json!([])).start().await;
        for status in ["written", "held", "not-sent", "unknown"] {
            let wanted = json!({ "limit": 60, "status": status });
            assert_eq!(engine.thread(&format!("period=24h&status={status}")).await, wanted);
        }
        for (query, limit) in [("seat=x&limit=120", 120), ("limit=1&seat=x", 1), ("seat=x&limit=600", 600)] {
            assert_eq!(engine.thread(query).await, json!({ "limit": limit, "seat": "x" }));
        }
        assert_eq!(engine.thread("limit=1&a=x&b=y").await, json!({ "limit": 1, "a": "x", "b": "y" }));
        assert_eq!(engine.thread("status=held&limit=600").await, json!({ "limit": 600, "status": "held" }));
        let span = |limit| json!({ "limit": limit, "all": true, "from": 1000, "to": 2000 });
        assert_eq!(engine.thread("all=1&from=1000&to=2000").await, span(60));
        assert_eq!(engine.thread("from=1000&all=1&to=2000&limit=600").await, span(600));
        // A span outside the period: the service gives no reply.
        let outside = engine.get(&format!("{THREAD}?all=1&from=5&to=6")).await;
        assert_eq!((outside.error(), engine.calls().len()), ((400, "Invalid query.".to_owned()), 1));
        for limit in ["0", "601", "many", "", "12.5", "060", "-1", "120&limit=120"] {
            assert_eq!(engine.refused(&format!("{THREAD}?seat=x&limit={limit}")).await, "Invalid query.", "{limit}");
        }
        for query in [
            "all=1&from=1000",
            "all=1&to=2000",
            "all=1&from=2000&to=1000",
            "all=1&from=1000&to=1000",
            "all=1&from=-1&to=2000",
            "all=1&from=1.5&to=2000",
            "all=1&from=01000&to=2000",
            "all=1&from=&to=2000",
            "all=1&from=1e3&to=2000",
            "all=1&from=1000&from=1000&to=2000",
            "all=1&from=1000&to=2000&to=3000",
            "all=1&from=10000000000000000&to=20000000000000000",
            "seat=x&from=1000&to=2000",
            "a=x&b=y&from=1000&to=2000",
            "status=held&from=1000&to=2000",
        ] {
            assert_eq!(engine.refused(&format!("{THREAD}?{query}")).await, "Invalid query.", "{query}");
        }
        engine.fakes.fail("thread", 0, "/private/path");
        let failed = engine.get(&format!("{THREAD}?seat=x")).await;
        assert_eq!(failed.error(), (500, "Cannot read the ASB activity.".to_owned()));
    });
}

/// The rules that all routes of the usage files share: the method, the token, and no store.
async fn needs_the_token(engine: &Engine, routes: &[(&str, &str, &str, &str)]) {
    for (path, method, body, action) in routes {
        let body = (*method == "POST").then_some(*body);
        for token in ["", "wrong"] {
            let refused = engine.request(method, path, &[("x-asb-source-token", token)], body).await;
            let error = format!("Use the current ASB source token to {action}.");
            assert_eq!(refused.error(), (403, error), "{path}");
            assert_eq!(refused.header("cache-control"), Some("no-store"), "{path}");
        }
        let other = if *method == "GET" { "POST" } else { "GET" };
        let answer = engine.request(other, path, &[], None).await;
        assert_eq!((answer.status, answer.header("allow")), (405, Some(*method)), "{path}");
    }
    assert_eq!(engine.calls(), NONE);
    // Without its service a route does not exist.
    let plain = setup("", json!([])).start().await;
    for (path, method, body, _) in routes {
        let answer = plain.request(method, path, &[], (*method == "POST").then_some(*body)).await;
        assert_eq!(answer.error(), (404, NO_ROUTE.to_owned()), "{path}");
    }
}

/// `usage-ledger-routes.test.mjs`, without the ledger
#[test]
fn the_usage_export_and_import_need_the_token_and_show_only_known_errors() {
    run(async {
        let engine = setup("usage", json!([])).start_with(|_, options| options.max_usage_import_bytes = 1024).await;
        let routes = [(EXPORT, "GET", "", "export usage"), (IMPORT, "POST", "{}", "import usage")];
        needs_the_token(&engine, &routes).await;
        let exported = engine.get(EXPORT).await;
        let wanted = json!({ "format": "asb-usage-export", "version": 1, "exportedAtMs": 5, "machines": [] });
        assert_eq!((exported.json(), exported.header("cache-control")), (wanted.clone(), Some("no-store")));
        let imported = engine.post(IMPORT, &wanted).await;
        assert_eq!((imported.status, imported.json()), (200, json!({ "machines": [] })));
        assert_eq!(engine.calls(), [json!(["exportAll"]), json!(["importAll", wanted])]);
        let not_an_export = (400, "This file is not an ASB usage export.".to_owned());
        assert_eq!(engine.post_with(IMPORT, "{", &[]).await.error(), not_an_export);
        let large = engine.post(IMPORT, &json!({ "x": "x".repeat(1024) })).await;
        assert_eq!(large.error(), (413, "The file is too large for an ASB usage export.".to_owned()));
        assert_eq!(engine.calls(), NONE);
        engine.fakes.fail("importAll", 400, "A text of the ledger.");
        assert_eq!(engine.post(IMPORT, &wanted).await.error(), not_an_export);
        engine.fakes.fail("importAll", 0, "/private/path");
        let hidden = engine.post(IMPORT, &wanted).await;
        assert_eq!(hidden.error(), (500, "ASB cannot import the usage.".to_owned()));
        // The ledger says itself that it could not save.
        engine.fakes.faults.borrow_mut()["importAll"]["expose"] = true.into();
        engine.fakes.faults.borrow_mut()["importAll"]["message"] = "Try again.".into();
        assert_eq!(engine.post(IMPORT, &wanted).await.error(), (500, "Try again.".to_owned()));
        for (status, message, shown) in [
            (409, "ASB has no machine ID yet.", "ASB has no machine ID yet."),
            (500, "/path", "ASB cannot export the usage."),
        ] {
            engine.fakes.fail("exportAll", status, message);
            assert_eq!(engine.get(EXPORT).await.error(), (status, shown.to_owned()));
        }
    });
}

/// `usage-backup-routes.test.mjs`, without the files
#[test]
fn the_backup_routes_need_the_token_and_show_only_known_errors() {
    run(async {
        let engine = setup("usage backup", json!([])).start().await;
        let settings = json!({ "enabled": true, "time": "02:30", "keep": 3, "folder": "" });
        let body = js::stringify(&settings);
        let routes = [
            (BACKUP, "GET", "", "read usage backups"),
            (BACKUP_SETTINGS, "POST", &*body, "change usage backups"),
            (BACKUP_NOW, "POST", "{}", "back up usage"),
        ];
        needs_the_token(&engine, &routes).await;
        for (path, method, body, _) in routes {
            let answer = engine.request(method, path, &[], (method == "POST").then_some(body)).await;
            assert_eq!((answer.status, answer.header("cache-control")), (200, Some("no-store")), "{path}");
        }
        assert_eq!(
            engine.calls(),
            [json!(["backupStatus"]), json!(["backupSettings", settings]), json!(["backupNow"])]
        );
        for body in ["{", &json!({ "folder": "x".repeat(9000) }).to_string()] {
            let invalid = engine.post_with(BACKUP_SETTINGS, body, &[]).await;
            assert_eq!(invalid.error(), (400, "Invalid backup settings.".to_owned()));
        }
        let large = json!({ "x": "x".repeat(1024) }).to_string();
        for body in ["{", "[]", "{\"x\":1}", &large] {
            let invalid = engine.post_with(BACKUP_NOW, body, &[]).await;
            assert_eq!(invalid.error(), (400, "Invalid backup request.".to_owned()));
        }
        assert_eq!(engine.calls(), NONE);
        for (name, path, method, status, shown) in [
            ("backupStatus", BACKUP, "GET", 400, "ASB cannot read the usage backups."),
            ("backupSettings", BACKUP_SETTINGS, "POST", 400, "Made up."),
            ("backupSettings", BACKUP_SETTINGS, "POST", 0, "ASB cannot save the backup settings."),
            ("backupNow", BACKUP_NOW, "POST", 409, "Made up."),
            ("backupNow", BACKUP_NOW, "POST", 500, "Made up."),
            ("backupNow", BACKUP_NOW, "POST", 400, "ASB cannot make the usage backup."),
        ] {
            engine.fakes.fail(name, status, "Made up.");
            let answer = engine.request(method, path, &[], (method == "POST").then_some("{}")).await;
            assert_eq!(answer.error().1, shown, "{path} {status}");
        }
    });
}
