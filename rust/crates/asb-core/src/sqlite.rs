//! Read-only SQLite, as `node:sqlite` gives it (the helpers of `src/codex-data.mjs`).

use std::ffi::CStr;
use std::ops::{Deref, Index};
use std::path::Path;
use std::ptr;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use rusqlite::config::DbConfig;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, Error, OpenFlags, Params, Result, ffi};
use serde_json::{Map, Value};

use crate::js;
use crate::runtime_text::sqlite_message;

/// One row: the column names and values in the order of the statement. A column has the name of the schema, which can have other letter cases than the
/// statement (one damaged bit), so `row["id"]` gives Null for a missing name, and not the panic of `Map`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Row(pub Map<String, Value>);

impl Deref for Row {
    type Target = Map<String, Value>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Index<&str> for Row {
    type Output = Value;

    fn index(&self, name: &str) -> &Value {
        self.get(name).unwrap_or(&Value::Null)
    }
}

/// The text of `error` is the one of `node:sqlite` (`sqlite3_errmsg`): rusqlite adds the path of the database, or the SQL and a place in it.
/// Only for a statement that a caller prepares itself; the functions of this module already do it.
pub fn node_error(error: Error) -> Error {
    let message = sqlite_message(&error);
    match error {
        Error::SqliteFailure(failure, _) | Error::SqlInputError { error: failure, .. } => {
            Error::SqliteFailure(failure, Some(message))
        }
        Error::IntegralValueOutOfRange(..) => Error::ToSqlConversionFailure(message.into()),
        error => error,
    }
}

/// Only one thread at a time opens or closes a database, as in Node.js, which has one thread. In WAL mode, both take the whole file for a moment, and
/// another thread would get `database is locked`. One lock for all databases, because two paths can be one file.
static OPEN_OR_CLOSE: Mutex<()> = Mutex::new(());

fn open_or_close() -> MutexGuard<'static, ()> {
    OPEN_OR_CLOSE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// An open read-only database (see `open_read_only`).
pub struct SqliteDatabase(Option<Connection>);

impl Deref for SqliteDatabase {
    type Target = Connection;

    fn deref(&self) -> &Connection {
        self.0.as_ref().expect("only `drop` takes it")
    }
}

impl Drop for SqliteDatabase {
    fn drop(&mut self) {
        let _one = open_or_close();
        drop(self.0.take());
    }
}

impl SqliteDatabase {
    /// The rows of one statement: see `read_rows`.
    pub fn query(&self, sql: &str) -> Result<Vec<Row>> {
        read_rows(self, sql, [])
    }
}

#[cfg(test)]
thread_local! {
    /// The databases that this thread opened.
    pub(crate) static OPENS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// A read-only connection with the settings of `new DatabaseSync(path, { readOnly: true, timeout })`: no wait for a lock without a
/// `busy_timeout`, and no string in double quotes.
///
/// Several threads can read one database at the same time. A lock of another program is an error at once, as in the baseline.
pub fn open_read_only(database_path: impl AsRef<Path>, busy_timeout: Duration) -> Result<SqliteDatabase> {
    #[cfg(test)]
    OPENS.set(OPENS.get() + 1);
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let one = open_or_close();
    let connection = Connection::open_with_flags(database_path, flags).map_err(node_error)?;
    connection.busy_timeout(Duration::ZERO)?;
    // SQLite opens the file at the first read. An error comes again at the first statement of the caller.
    let _ = connection.pragma_query(None, "schema_version", |_| Ok(()));
    drop(one);
    connection.busy_timeout(busy_timeout)?;
    connection.set_db_config(DbConfig::SQLITE_DBCONFIG_DQS_DML, false)?;
    connection.set_db_config(DbConfig::SQLITE_DBCONFIG_DQS_DDL, false)?;
    Ok(SqliteDatabase(Some(connection)))
}

/// All rows of a statement with its bound values: `database.prepare(sql).all(...params)`. An integer that JavaScript cannot hold is an error,
/// as in `node:sqlite`. Bind each JavaScript number as `f64`, never as an integer: `select ? / 2` with 5 is 2.5. A BLOB is a `Uint8Array` there and
/// a list of its bytes here, so a check for a text or a number refuses it.
pub fn read_rows(connection: &Connection, sql: &str, params: impl Params) -> Result<Vec<Row>> {
    all_rows(connection, sql, params).map_err(node_error)
}

fn all_rows(connection: &Connection, sql: &str, params: impl Params) -> Result<Vec<Row>> {
    let mut statement = connection.prepare(sql)?;
    let names = column_names(connection, sql);
    let mut rows = statement.query(params)?;
    let mut result = Vec::new();
    while let Some(row) = rows.next()? {
        let mut values = Map::with_capacity(names.len());
        for (index, name) in names.iter().enumerate() {
            let value = match row.get_ref(index)? {
                ValueRef::Null => Value::Null,
                // `std::abs` of the smallest integer is negative in C++, so `node:sqlite` lets this one through.
                ValueRef::Integer(value) if value.wrapping_abs() < 1 << 53 => js::number(value as f64),
                ValueRef::Integer(value) => return Err(Error::IntegralValueOutOfRange(index, value)),
                ValueRef::Real(value) => js::number(value),
                ValueRef::Text(bytes) => Value::String(String::from_utf8_lossy(bytes).into_owned()),
                ValueRef::Blob(bytes) => Value::from(bytes),
            };
            values.insert(name.clone(), value);
        }
        result.push(Row(values));
    }
    Ok(result)
}

/// The column names of the statement that `connection` has just prepared for `sql`. rusqlite panics for a name that is not UTF-8.
#[allow(unsafe_code)]
fn column_names(connection: &Connection, sql: &str) -> Vec<String> {
    // SQLite gives its statements, the newest one first: a statement of an extension can be newer than the one for `sql`. The pointers and
    // texts stay good here, because only this thread uses the connection, and no call changes or ends a statement. The calls take a null
    // statement, and each index is below the count.
    unsafe {
        let database = connection.handle();
        let mut statement = ffi::sqlite3_next_stmt(database, ptr::null_mut());
        while !statement.is_null()
            && !sql.as_bytes().starts_with(CStr::from_ptr(ffi::sqlite3_sql(statement)).to_bytes())
        {
            statement = ffi::sqlite3_next_stmt(database, statement);
        }
        let name = |index| CStr::from_ptr(ffi::sqlite3_column_name(statement, index)).to_string_lossy().into_owned();
        (0..ffi::sqlite3_column_count(statement)).map(name).collect()
    }
}

/// One database open serves every statement of `work`.
pub fn with_sqlite_database<T, E: From<Error>>(
    database_path: impl AsRef<Path>,
    work: impl FnOnce(&SqliteDatabase) -> std::result::Result<T, E>,
) -> std::result::Result<T, E> {
    work(&open_read_only(database_path, Duration::ZERO)?)
}

/// The rows of one statement.
pub fn query_sqlite_json(database_path: impl AsRef<Path>, sql: &str) -> Result<Vec<Row>> {
    with_sqlite_database(database_path, |database| database.query(sql))
}
