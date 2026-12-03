// Voice input of the phone (contract, voice V1): the settings file next to phone.json, the loopback URL rule, the recording body
// rules of both transcribe routes, the per-device limits, and the one STT call. The key leaves this module only as the Bearer header
// of that call. No audio and no transcript is kept: the reply is the only copy.
import { randomBytes } from 'node:crypto';
import { promises as fs } from 'node:fs';
import http from 'node:http';
import path from 'node:path';

export const MAX_AUDIO_BYTES = 5 * 1024 * 1024;
export const UPLOAD_TIMEOUT_MS = 60_000;
export const UPSTREAM_TIMEOUT_MS = 60_000;
export const VOICE_PROXY_TIMEOUT_MS = 90_000;
export const REPLY_LIMIT_BYTES = 64 * 1024;
export const RATE_LIMIT = 6;
export const RATE_WINDOW_MS = 60_000;
export const RATE_MAP_LIMIT = 256;
export const REPLY_POINTS = 4000;

export const URL_ERROR = 'Use a loopback address: http://127.0.0.1:<port>/<path> or http://[::1]:<port>/<path>.';
export const KEY_ERROR = 'Use 1 to 512 printable ASCII characters for the key.';
export const TOO_LONG = 'The recording is too long.';
export const INVALID = 'Invalid recording.';
export const UPLOAD_SLOW = 'The upload took too long.';
export const BUSY = 'Voice input is busy. Try again in a minute.';
export const CANNOT = 'Cannot turn the recording into text.';
export const TOO_MANY = 'Too many recordings. Try again in a minute.';
export const IN_FLIGHT = 'A recording is being transcribed.';

// The accepted recording types and the STT file name of each one.
export const VOICE_TYPES = { 'audio/mp4': 'voice.m4a', 'audio/ogg': 'voice.ogg' };
// The settings file, a sibling of phone.json; it is never a key of phone.json (an older ASB moves an unknown key to .bad).
export const voicePathNextTo = (phoneSettingsPath) => path.join(path.dirname(phoneSettingsPath), 'phone-voice.json');

// Exactly http://127.0.0.1:<port>/<path> or http://[::1]:<port>/<path>: literal addresses (a hosts file can point localhost away
// from loopback), port 1 to 65535, a non-empty printable ASCII path, no user info, no query, no fragment, and no backslash (URL
// parsing would turn it into a slash).
const VOICE_URL = /^http:\/\/(127\.0\.0\.1|\[::1\]):([1-9][0-9]{0,4})(\/[^?#\\]*)$/;
const VOICE_PATH = /^\/[\x21-\x7e]+$/;
export function parseVoiceUrl(value) {
  if (typeof value !== 'string' || value.length > 2048) return '';
  const match = VOICE_URL.exec(value);
  return match && Number(match[2]) <= 65535 && VOICE_PATH.test(match[3]) ? value : '';
}

export const validVoiceKey = (value) => typeof value === 'string' && /^[\x20-\x7e]{1,512}$/.test(value);

// The reply text: control characters removed except newline and tab, trimmed, cut to 4000 code points.
export function cleanTranscript(value) {
  const text = String(value).replace(/[\x00-\x08\x0b\x0c\x0e-\x1f\x7f-\x9f]/g, '').trim();
  const points = [...text];
  return points.length > REPLY_POINTS ? points.slice(0, REPLY_POINTS).join('') : text;
}

const reject = (statusCode, message) => Object.assign(new Error(message), { statusCode });

// The recording body of one route. The type and the declared length are checked before any read; the read counts too, so a missing
// or false length cannot pass. A slow upload ends at uploadMs.
export async function readTranscribeBody(request, { uploadMs = UPLOAD_TIMEOUT_MS } = {}) {
  const type = request.headers['content-type'];
  if (typeof type !== 'string' || !Object.hasOwn(VOICE_TYPES, type)) throw reject(400, INVALID);
  const length = request.headers['content-length'];
  if (length !== undefined && !(Number(length) <= MAX_AUDIO_BYTES)) throw reject(413, TOO_LONG);
  const chunks = [];
  let size = 0;
  await new Promise((resolve, fail) => {
    let done = false;
    const stop = (error) => { if (done) return; done = true; clearTimeout(timer); fail(error); };
    const timer = setTimeout(() => stop(reject(408, UPLOAD_SLOW)), uploadMs);
    timer.unref?.();
    request.on('data', (chunk) => {
      if (done) return;
      size += chunk.length;
      if (size > MAX_AUDIO_BYTES) stop(reject(413, TOO_LONG));
      else chunks.push(chunk);
    });
    request.on('end', () => {
      if (done) return;
      done = true;
      clearTimeout(timer);
      resolve();
    });
    request.on('error', () => stop(reject(400, INVALID)));
    request.on('aborted', () => stop(reject(400, INVALID)));
    request.on('close', () => { if (!done) stop(reject(400, INVALID)); });
  });
  if (!size) throw reject(400, INVALID);
  return { type, audio: Buffer.concat(chunks) };
}

// One multipart POST to the STT URL: file (the name by type), model auto, response_format json, and the optional Bearer key. The
// deadline covers the router's account fallbacks. No redirect is followed, and no upstream body, status text, or header is passed
// on or logged: every failure becomes one of the two fixed replies.
function callStt({ url, key, contentType, audio, timeoutMs }) {
  const target = new URL(url);
  const boundary = `asbvoice${randomBytes(16).toString('hex')}`;
  const head = Buffer.from(`--${boundary}\r\nContent-Disposition: form-data; name="file"; filename="${VOICE_TYPES[contentType]}"\r\n`
    + `Content-Type: ${contentType}\r\n\r\n`);
  const tail = Buffer.from(`\r\n--${boundary}\r\nContent-Disposition: form-data; name="model"\r\n\r\nauto\r\n`
    + `--${boundary}\r\nContent-Disposition: form-data; name="response_format"\r\n\r\njson\r\n--${boundary}--\r\n`);
  const headers = { 'content-type': `multipart/form-data; boundary=${boundary}`, 'content-length': String(head.length + audio.length + tail.length) };
  if (key) headers.authorization = `Bearer ${key}`;
  return new Promise((resolve) => {
    let settled = false;
    let timer = null;
    const settle = (value) => { if (settled) return; settled = true; clearTimeout(timer); resolve(value); };
    const failed = () => settle({ status: 502, body: { error: CANNOT } });
    const request = http.request({ hostname: target.hostname.replace(/^\[|\]$/g, ''), port: Number(target.port), path: target.pathname,
      method: 'POST', headers, agent: false }, (reply) => {
      if (reply.statusCode === 503) { reply.resume(); settle({ status: 503, body: { error: BUSY } }); return; }
      if (reply.statusCode !== 200) { reply.resume(); failed(); return; }
      const chunks = [];
      let size = 0;
      reply.on('data', (chunk) => {
        size += chunk.length;
        if (size > REPLY_LIMIT_BYTES) { reply.destroy(); failed(); return; }
        chunks.push(chunk);
      });
      reply.on('end', () => {
        let value;
        try { value = JSON.parse(Buffer.concat(chunks).toString('utf8')); } catch {}
        if (typeof value?.text !== 'string') { failed(); return; }
        settle({ status: 200, body: { text: cleanTranscript(value.text), cleaned: false } });
      });
      reply.on('error', failed);
    });
    timer = setTimeout(() => { request.destroy(); failed(); }, timeoutMs);
    timer.unref?.();
    request.on('error', failed);
    request.end(Buffer.concat([head, audio, tail]));
  });
}

export function createPhoneVoice({ settingsPath, now = Date.now, uploadMs = UPLOAD_TIMEOUT_MS, upstreamMs = UPSTREAM_TIMEOUT_MS } = {}) {
  if (typeof settingsPath !== 'string' || !settingsPath) throw new Error('A voice settings path is needed.');
  let settings = { url: '', key: '' };
  let loaded = false;
  const rate = new Map();
  const inFlight = new Set();
  const status = async () => { await load(); return { url: settings.url, hasKey: settings.key !== '' }; };

  const validFile = (value) => value !== null && typeof value === 'object' && !Array.isArray(value)
    && value.schema === 1
    && ['schema,sttUrl', 'schema,sttKey,sttUrl'].includes(Object.keys(value).sort().join(','))
    && parseVoiceUrl(value.sttUrl) !== ''
    && (value.sttKey === undefined || validVoiceKey(value.sttKey));

  async function load() {
    if (loaded) return;
    loaded = true;
    let value;
    try { value = JSON.parse(await fs.readFile(settingsPath, 'utf8')); } catch { return; }
    // Missing, bad, or unreadable is off, and the file is moved nowhere.
    if (validFile(value)) settings = { url: value.sttUrl, key: value.sttKey ?? '' };
  }

  async function save(next) {
    if (!next.url) {
      settings = { url: '', key: '' };
      await fs.rm(settingsPath, { force: true });
      return;
    }
    const value = { schema: 1, sttUrl: next.url, ...(next.key ? { sttKey: next.key } : {}) };
    const temporary = `${settingsPath}.tmp`;
    await fs.rm(temporary, { force: true });
    await fs.mkdir(path.dirname(settingsPath), { recursive: true, mode: 0o700 });
    try {
      await fs.writeFile(temporary, JSON.stringify(value, null, 2) + '\n', { flag: 'wx', mode: 0o600 });
      await fs.rename(temporary, settingsPath);
    } finally { await fs.rm(temporary, { force: true }); }
    settings = { url: next.url, key: next.key };
  }

  // One recording after its body: the per-device rate (6 per sliding minute) and the in-flight rule, then the STT call. The reply
  // is `{ text, cleaned: false }` or one fixed error.
  async function receive({ deviceId, contentType, audio }) {
    await load();
    const atMs = now();
    const times = (rate.get(deviceId) ?? []).filter((at) => at > atMs - RATE_WINDOW_MS);
    rate.set(deviceId, times);
    while (rate.size > RATE_MAP_LIMIT) rate.delete(rate.keys().next().value);
    if (times.length >= RATE_LIMIT) return { status: 429, body: { error: TOO_MANY } };
    if (inFlight.has(deviceId)) return { status: 409, body: { error: IN_FLIGHT } };
    inFlight.add(deviceId);
    times.push(atMs);
    try { return await callStt({ url: settings.url, key: settings.key, contentType, audio, timeoutMs: upstreamMs }); }
    finally { inFlight.delete(deviceId); }
  }

  return {
    load,
    status,
    // The route exists only while the URL is set (the engine adds the message switch).
    available: () => settings.url !== '',
    // The body rules of both routes; the gateway and the loopback twin read their own request with it.
    readBody: (request) => readTranscribeBody(request, { uploadMs }),
    // `{ url: "" | <url>, key?: "" | <key> }`: "" clears the file, an omitted key keeps the saved one, "" removes it.
    async update(value) {
      await load();
      const body = value;
      if (body === null || typeof body !== 'object' || Array.isArray(body) || typeof body.url !== 'string'
        || (body.key !== undefined && typeof body.key !== 'string')) throw reject(400, 'Invalid phone action.');
      const url = body.url === '' ? '' : parseVoiceUrl(body.url);
      if (!url && body.url !== '') throw reject(400, URL_ERROR);
      const key = body.key === undefined ? settings.key : body.key;
      if (key !== '' && !validVoiceKey(key)) throw reject(400, KEY_ERROR);
      await save({ url, key: url ? key : '' });
      return status();
    },
    receive,
  };
}
