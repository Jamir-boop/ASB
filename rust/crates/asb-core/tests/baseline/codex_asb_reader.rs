//! `test/codex-asb-reader.test.mjs` and `test/codex-data.test.mjs`: the parts for the SQLite helpers. "without node:sqlite the sqlite3
//! command skips the init file" has no port: SQLite is always in the program.

use std::time::Duration;

use asb_core::js;
use asb_core::sqlite::{node_error, open_read_only, query_sqlite_json, read_rows, with_sqlite_database};
use rusqlite::Connection;
use serde_json::Value;

fn database(sql: &str) -> (tempfile::TempDir, std::path::PathBuf, Connection) {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("state.sqlite");
    let connection = Connection::open(&file).unwrap();
    connection.execute_batch(sql).unwrap();
    (folder, file, connection)
}

/// The expected text is `JSON.stringify` of the rows of `node:sqlite` for the same statement.
#[test]
fn rows_have_the_columns_in_order_and_the_values_of_node_sqlite() {
    let (_folder, file, _open) = database(
        "create table t (id text, n integer, r real, b blob, big integer);
         insert into t values ('é😀', 9007199254740991, 2.0, null, 9007199254740992), (null, -5, 0.1, null, 1);",
    );
    let query = |sql: &str| {
        query_sqlite_json(&file, sql)
            .map(|rows| js::stringify(&rows.into_iter().map(|row| Value::Object(row.0)).collect()))
    };
    assert_eq!(
        query("select n, id, r as \"the r\", b, count(*) over () from t order by rowid;").unwrap(),
        r#"[{"n":9007199254740991,"id":"é😀","the r":2,"b":null,"count(*) over ()":2},{"n":-5,"id":null,"the r":0.1,"b":null,"count(*) over ()":2}]"#
    );
    assert_eq!(query("select 1 as a, 2 as b, 3 as a").unwrap(), r#"[{"a":3,"b":2}]"#);
    assert_eq!(query("select id from t where n = 0").unwrap(), "[]");
    assert_eq!(query(r#"select json_extract('{"a":[1,2.5]}', '$.a[1]') as v"#).unwrap(), r#"[{"v":2.5}]"#);
    // Errors, as in node:sqlite: a too large integer, a text in double quotes, a missing table, and a write.
    for sql in ["select big from t", "select \"no such column\" from t", "select * from missing", "delete from t"] {
        assert!(query(sql).is_err(), "{sql}");
    }
    assert!(query_sqlite_json(file.with_extension("missing"), "select 1").is_err());
    assert!(!file.with_extension("missing").exists());
}

#[test]
fn one_open_serves_all_statements_and_reads_the_wal_of_a_live_writer() {
    let (_folder, file, writer) =
        database("pragma journal_mode = wal; create table t (n integer); insert into t values (1);");
    let sums = with_sqlite_database(&file, |database| {
        let before = database.query("select sum(n) as s from t")?;
        writer.execute("insert into t values (2)", [])?;
        Ok::<_, rusqlite::Error>((before, database.query("select sum(n) as s from t")?))
    });
    let (before, after) = sums.unwrap();
    assert_eq!((&before[0]["s"], &after[0]["s"]), (&Value::from(1), &Value::from(3)));
    // A lock is an error at once without a busy time.
    let (_folder, file, locked) = database("create table t (n integer);");
    locked.execute_batch("begin exclusive").unwrap();
    assert!(query_sqlite_json(&file, "select * from t").is_err());
    assert!(open_read_only(&file, Duration::from_millis(1)).unwrap().prepare("select * from t").is_err());
}

/// No baseline test: a usage read keeps the database of OpenCode open over many pages, and a scan reads it in between.
#[test]
fn an_open_database_does_not_stop_a_read_in_another_thread() {
    let (_folder, file, _writer) = database("pragma journal_mode = wal; create table t (n integer);");
    let _open = open_read_only(&file, Duration::ZERO).unwrap();
    let (done, result) = std::sync::mpsc::channel();
    std::thread::spawn(move || done.send(query_sqlite_json(&file, "select n from t").unwrap().len()));
    assert_eq!(result.recv_timeout(Duration::from_secs(20)), Ok(0));
}

/// No baseline test: Node.js has one thread for these reads. The database is in WAL mode, and no program has it open.
#[cfg(unix)]
#[test]
fn two_threads_can_read_one_database_by_two_paths() {
    let (_folder, file, writer) = database("pragma journal_mode = wal; create table t (n integer);");
    drop(writer);
    let link = file.with_extension("link");
    std::os::unix::fs::symlink(&file, &link).unwrap();
    let start = std::sync::Barrier::new(2);
    let failures = |file: &std::path::Path| {
        let fails = |_: &usize| {
            start.wait();
            query_sqlite_json(file, "select n from t").is_err()
        };
        (0..400).filter(fails).count()
    };
    let count = std::thread::scope(|threads| {
        let other = threads.spawn(|| failures(&link));
        failures(&file) + other.join().unwrap()
    });
    assert_eq!(count, 0, "of 800 reads");
}

/// No baseline test: the rules of `node:sqlite`, where a BLOB is a `Uint8Array` and a too large REAL is `Infinity`.
#[test]
fn a_blob_is_no_text_and_a_statement_takes_values() {
    let (_folder, file, _open) = database(
        "create table state (key text, value); create table m (a integer, b text);
         insert into state values ('text', '[\"w1\"]'), ('blob', x'5b2277225d'), ('empty', x''), ('large', 9e999);
         insert into m values (1, 'x'), (2, 'y'), (3, 'z');",
    );
    let rows = query_sqlite_json(&file, "select value from state order by rowid").unwrap();
    // `typeof row.value === 'string'` refuses a BLOB, and `String(row.value)` gives its bytes.
    let texts: Vec<_> = rows.iter().map(|row| row["value"].as_str()).collect();
    assert_eq!(texts, [Some("[\"w1\"]"), None, None, None]);
    assert_eq!(js::string_of(&rows[1]["value"]), "91,34,119,34,93");
    assert_eq!((js::truthy(&rows[2]["value"]), js::string_of(&rows[2]["value"]).as_ref()), (true, ""));
    assert_eq!(js::number_of(&rows[3]["value"]), f64::INFINITY);

    let connection = open_read_only(&file, Duration::from_millis(100)).unwrap();
    let page = |after: f64, last: f64| {
        let rows =
            read_rows(&connection, "select a, b from m where a > ? and a <= ? order by a", (after, last)).unwrap();
        js::stringify(&rows.into_iter().map(|row| Value::Object(row.0)).collect())
    };
    assert_eq!(page(0.0, 2.0), r#"[{"a":1,"b":"x"},{"a":2,"b":"y"}]"#);
    assert_eq!(page(2.0, 4.0), r#"[{"a":3,"b":"z"}]"#);
    // `prepare('select ...').all(5, 'é', 'a\0b', null, new Uint8Array([1, 2]))`: each number is a double.
    let values = (5.0, "é", "a\0b", None::<f64>, vec![1u8, 2]);
    let rows = read_rows(&connection, "select ? / 2 as half, ? as t, ? as n, ? as e, ? as b", values).unwrap();
    assert_eq!(
        js::stringify(&Value::Object(rows[0].0.clone())),
        r#"{"half":2.5,"t":"é","n":"a\u0000b","e":null,"b":[1,2]}"#
    );
}

/// No baseline test: the smallest integer, a column name that is not UTF-8, and the texts are from `node:sqlite` of Node.js 24.
#[test]
fn odd_databases_give_the_rows_and_the_errors_of_node_sqlite() {
    let (folder, file, writer) = database(
        "create table t (a integer);
         insert into t values (-9223372036854775808), (-9007199254740991), (9007199254740992);
         create table q (abcdef text, plain text);
         insert into q values ('x', 'y');
         pragma writable_schema = on;
         update sqlite_schema set sql = replace(sql, 'abcdef', cast(x'616263ffe282646566' as text)) where name = 'q';",
    );
    drop(writer);
    let text = |sql: &str| match query_sqlite_json(&file, sql) {
        Ok(rows) => js::stringify(&rows.into_iter().map(|row| Value::Object(row.0)).collect()),
        Err(error) => error.to_string(),
    };
    assert_eq!(text("select a from t limit 2"), r#"[{"a":-9223372036854776000},{"a":-9007199254740991}]"#);
    assert_eq!(text(" select * from q; "), "[{\"abc\u{fffd}\u{fffd}def\":\"x\",\"plain\":\"y\"}]");
    // The name is from this statement, also with another one open.
    let connection = open_read_only(&file, Duration::ZERO).unwrap();
    let _other = connection.prepare("select 1 as other").unwrap();
    let rows = read_rows(&connection, "select a from t limit 0 + ?", [1.0]).unwrap();
    assert_eq!(rows[0].keys().collect::<Vec<_>>(), ["a"]);
    for (sql, message) in [
        ("select a from t", "Value is too large to be represented as a JavaScript number: 9007199254740992"),
        ("select 1 frm x y", "near \"x\": syntax error"),
        ("select nope from t", "no such column: nope"),
        ("select * from missing", "no such table: missing"),
        ("delete from t", "attempt to write a readonly database"),
    ] {
        assert_eq!(text(sql), message);
    }
    let missing = query_sqlite_json(folder.path().join("missing"), "select 1").unwrap_err();
    assert_eq!(missing.to_string(), "unable to open database file");
    std::fs::write(folder.path().join("junk"), "x".repeat(2000)).unwrap();
    let junk = query_sqlite_json(folder.path().join("junk"), "select * from t").unwrap_err();
    assert_eq!(junk.to_string(), "file is not a database");
    assert_eq!(node_error(connection.prepare("select nope from t").unwrap_err()).to_string(), "no such column: nope");
}
