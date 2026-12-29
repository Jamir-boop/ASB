// Generates tests/fixtures/bridge-db.json by running baseline 1.26.0 Bridge against
// fresh, old-schema, partially migrated, and damaged SQLite database files.
// Usage: ASB_BASELINE=/path/to/baseline-1.26 bun tests/fixtures/make-bridge-db.mjs

import { Database } from 'bun:sqlite';
import { chmodSync, mkdtempSync, mkdirSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';

const baseline = process.env.ASB_BASELINE;
if (!baseline) {
  console.error('Set ASB_BASELINE to the baseline-1.26 worktree');
  process.exit(1);
}

const { Bridge } = await import(path.resolve(baseline, 'bridge/src/bridge.ts'));

const THREAD_ID = '11111111-2222-4333-8444-555555555555';
const PEER_A = 'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa';
const PEER_B = 'bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb';

const CASES = [
  {
    name: 'fresh_empty',
    setupSql: null,
    rawBytesHex: null,
  },
  {
    name: 'v0_minimal_messages',
    setupSql: `
      CREATE TABLE messages (
        id TEXT PRIMARY KEY, peer_id TEXT, direction TEXT, text TEXT,
        status TEXT, queue_id TEXT, created_at INTEGER
      );
      INSERT INTO messages VALUES ('m-queued','${PEER_A}','in','old queued','queued','q-1',10);
      INSERT INTO messages VALUES ('m-sub','${PEER_A}','in','old submitting','submitting',NULL,11);
      INSERT INTO messages VALUES ('m-start','${PEER_A}','in','old started','started',NULL,12);
      INSERT INTO messages VALUES ('m-steer','${PEER_A}','in','old steered','steered',NULL,13);
      INSERT INTO messages VALUES ('m-unk','${PEER_A}','in','old unknown','unknown',NULL,14);
      INSERT INTO messages VALUES ('m-held','${PEER_A}','in','old held','held',NULL,15);
      INSERT INTO messages VALUES ('m-out-sub','${PEER_B}','out','out submitting','submitting',NULL,16);
      INSERT INTO messages VALUES ('m-deliv','${PEER_A}','in','old delivered','delivered',NULL,17);
    `,
    rawBytesHex: null,
  },
  {
    name: 'mid_migration_with_desktop_input_id',
    setupSql: `
      CREATE TABLE runtime (singleton INTEGER PRIMARY KEY CHECK(singleton=1), status TEXT NOT NULL, mode TEXT NOT NULL);
      INSERT INTO runtime VALUES (1,'busy','bypass');
      CREATE TABLE lifecycle (singleton INTEGER PRIMARY KEY CHECK(singleton=1), generation TEXT NOT NULL, active INTEGER NOT NULL);
      INSERT INTO lifecycle VALUES (1,'22222222-3333-4444-8555-666666666666',1);
      CREATE TABLE messages (
        id TEXT PRIMARY KEY, peer_id TEXT NOT NULL, direction TEXT NOT NULL,
        text TEXT NOT NULL, status TEXT NOT NULL, turn_id TEXT,
        created_at INTEGER NOT NULL DEFAULT (unixepoch()),
        desktop_input_id TEXT
      );
      INSERT INTO messages (id,peer_id,direction,text,status,turn_id,created_at,desktop_input_id)
        VALUES ('m-keep-null','${PEER_A}','in','keep null','started','t-1',20,NULL);
      INSERT INTO messages (id,peer_id,direction,text,status,turn_id,created_at,desktop_input_id)
        VALUES ('m-keep-id','${PEER_A}','in','keep custom','steered',NULL,21,'custom-input-id');
    `,
    rawBytesHex: null,
  },
  {
    name: 'pre_waits_runtime_and_guard',
    setupSql: `
      CREATE TABLE receiver (singleton INTEGER PRIMARY KEY CHECK(singleton=1), pid INTEGER NOT NULL, proc_start TEXT NOT NULL);
      INSERT INTO receiver VALUES (1,424242,'12345');
      CREATE TABLE transport (singleton INTEGER PRIMARY KEY CHECK(singleton=1), kind TEXT NOT NULL, path TEXT NOT NULL);
      INSERT INTO transport VALUES (1,'app-server','/tmp/fake-app.sock');
      CREATE TABLE runtime (
        singleton INTEGER PRIMARY KEY CHECK(singleton=1),
        status TEXT NOT NULL, mode TEXT NOT NULL, updated_at INTEGER, hop_token TEXT
      );
      INSERT INTO runtime VALUES (1,'idle','prompting',1700000000000,'0123456789abcdef01234567');
      CREATE TABLE lifecycle (
        singleton INTEGER PRIMARY KEY CHECK(singleton=1),
        generation TEXT NOT NULL, active INTEGER NOT NULL, ended_at INTEGER
      );
      INSERT INTO lifecycle VALUES (1,'33333333-4444-4555-8666-777777777777',0,1700000001000);
      CREATE TABLE inbound_policy (singleton INTEGER PRIMARY KEY CHECK(singleton=1), policy TEXT NOT NULL);
      INSERT INTO inbound_policy VALUES (1,'hold');
      CREATE TABLE idle_requests (
        id TEXT PRIMARY KEY, peer_id TEXT NOT NULL, peer_address TEXT NOT NULL, peer_start TEXT,
        direction TEXT NOT NULL, status TEXT NOT NULL, expires_at INTEGER NOT NULL,
        UNIQUE(direction,peer_address)
      );
      INSERT INTO idle_requests VALUES ('sub-1','${PEER_A}','uds:/tmp/p.sock','99','in','waiting',1700000900000);
      CREATE TABLE peer_guard (
        sender TEXT PRIMARY KEY, recent_text TEXT NOT NULL, recent_at INTEGER NOT NULL,
        window_start INTEGER NOT NULL, window_count INTEGER NOT NULL,
        consecutive_hops INTEGER NOT NULL, updated_at INTEGER NOT NULL
      );
      INSERT INTO peer_guard VALUES ('${PEER_A}','hello',1700000000000,1700000000000,1,0,1700000000000);
    `,
    rawBytesHex: null,
  },
  {
    name: 'damaged_file',
    setupSql: null,
    rawBytesHex: Buffer.from('not a valid sqlite database file at all!\n').toString('hex'),
  },
];

function snapshotDb(dbPath) {
  const db = new Database(dbPath, { readonly: true });
  try {
    const userVersion = db.query('PRAGMA user_version').get().user_version;
    const journalMode = db.query('PRAGMA journal_mode').get().journal_mode;
    const tables = db
      .query("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name")
      .all()
      .map((r) => r.name);
    const schema = {};
    const rows = {};
    for (const table of tables) {
      schema[table] = db.query(`PRAGMA table_info(${table})`).all().map((col) => ({
        cid: col.cid,
        name: col.name,
        type: col.type,
        notnull: col.notnull,
        dflt_value: col.dflt_value,
        pk: col.pk,
      }));
      const pkCols = schema[table].filter((c) => c.pk > 0).map((c) => c.name);
      const orderBy = pkCols.length ? pkCols.join(',') : 'rowid';
      rows[table] = db.query(`SELECT * FROM ${table} ORDER BY ${orderBy}`).all();
    }
    return { userVersion, journalMode, tables, schema, rows };
  } finally {
    db.close();
  }
}

const results = [];
const root = mkdtempSync(path.join(tmpdir(), 'asb-db-oracle-'));
try {
  for (const item of CASES) {
    const dir = path.join(root, item.name);
    const stateDir = path.join(dir, 'state');
    const configDir = path.join(dir, 'config');
    mkdirSync(stateDir, { recursive: true, mode: 0o700 });
    mkdirSync(configDir, { recursive: true, mode: 0o700 });
    const dbPath = path.join(stateDir, `${THREAD_ID}.sqlite`);

    if (item.setupSql !== null) {
      const seed = new Database(dbPath, { create: true });
      seed.exec(item.setupSql);
      seed.close();
      chmodSync(dbPath, 0o644);
    } else if (item.rawBytesHex !== null) {
      writeFileSync(dbPath, Buffer.from(item.rawBytesHex, 'hex'), { mode: 0o644 });
    }

    let ok = false;
    let error = null;
    let snapshot = null;
    let mode = null;
    let bridge = null;
    try {
      bridge = new Bridge(THREAD_ID, configDir, stateDir, path.join(dir, 'unavailable.sock'));
      mode = statSync(dbPath).mode & 0o777;
      await bridge.close();
      bridge = null;
      snapshot = snapshotDb(dbPath);
      ok = true;
    } catch (err) {
      error = err instanceof Error ? err.message : String(err);
    } finally {
      if (bridge) await bridge.close().catch(() => {});
    }

    results.push({
      name: item.name,
      threadId: THREAD_ID,
      setupSql: item.setupSql,
      rawBytesHex: item.rawBytesHex,
      ok,
      error,
      mode,
      snapshot,
    });
  }
} finally {
  rmSync(root, { recursive: true, force: true });
}

const outPath = path.resolve(import.meta.dir, 'bridge-db.json');
writeFileSync(outPath, `${JSON.stringify({ threadId: THREAD_ID, cases: results }, null, 2)}\n`);
console.error(`Wrote ${results.length} cases to ${outPath}`);
