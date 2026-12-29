// Makes http.json: what a Node.js server and client with the settings of the baseline do with fixed and random bytes (always the same input).
// Use: ASB_BASELINE=<baseline folder> node make-http.mjs [<random cases>] > http.json
// A larger count or another SEED gives a longer check: `ASB_HTTP_VALUES=<file> cargo test -p asb-engine --test baseline http`.
// It needs openssl 3.4 or newer. Each server listens on a free port of 127.0.0.1. The certificates are made up.
import { execFile, execFileSync, spawn } from 'node:child_process';
import { constants, sign } from 'node:crypto';
import { copyFileSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import http from 'node:http';
import https from 'node:https';
import { createRequire } from 'node:module';
import net from 'node:net';
import os from 'node:os';
import path from 'node:path';
import tls from 'node:tls';
import { domainToASCII, pathToFileURL } from 'node:url';
import { promisify } from 'node:util';
import zlib from 'node:zlib';

const { readJsonBody, sendJson } = await import(pathToFileURL(path.resolve(process.env.ASB_BASELINE, 'src/local-http.mjs')));
const count = Number(process.argv[2] ?? 60);

let seed = Number(process.env.SEED ?? 20261222);
const random = () => {
  seed = (seed + 0x6d2b79f5) | 0;
  let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
  t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
  return ((t ^ (t >>> 14)) >>> 0) / 2 ** 32;
};
const int = (max) => Math.floor(random() * max);
const pick = (list) => list[int(list.length)];
const words = (list, max) => Array.from({ length: int(max + 1) }, () => pick(list)).join('');
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

// --- URLs ---
const parsed = (target, base) => {
  try {
    const url = new URL(target, base);
    return { path: url.pathname, query: [...url.searchParams].map((pair) => pair.map((text) => text.toWellFormed())) };
  } catch { return null; }
};
const TARGETS = ['/', '//', '///', '/a/../api/panel', '/a/%2e%2e/b', '/a/.%2E/b', '/a/./b', '/a/%2e', '/a/..', '/..', '/api\\panel', '\\api\\panel', '//other/api/panel', '//other',
  '//other:99999/x', '//a b/x', '//[', 'http://[', 'http://other/api/panel', 'HTTP://other/api/panel', 'https://u:p@h:1/x?y=1', 'http:/x', 'http:x/y', 'http:', 'http:///x/y', 'https:x/y',
  'https:/x', 'mailto:x', 'mailto:a?b=1', 'asb://h/p?q=1', 'asb:/p/../q', '://h/x', 'a1://h/x', '1a://h/x', 'a-b://h/x', 'data:,x y', 'file:///a/b', 'file://h/a', 'file:a', '*', '/api/%70anel', '/api//panel', '/api/panel/', '/a#b?c', '/a?b#c', '/a?b=1&b=2&c',
  '/a?b=x+y%20z', '/a?=1&&x=', '/a?%zz=%f', '/a?x=%ff%c3%a9', '/a?x=%ed%a0%80', '/a?a%2Cb=1', "/a?'=\"<>`", '/a<b>"`{}|^~', '/a%', '/a%2f..%2fb', '/a;b=c,d', '/a:b@c!$&()*+=', '/C:/x', '/C|/../x', '/C:/../x', '/a/C:/../x', '/a//C|/..//b', '/C:/D:/../../x', '//C:/../x', 'C:/../x', '/C:/%2e%2e/x', '/:/C:/../api/panel', '/}%26C:/C:/.%2e', '/a:/C|/../x', 'http://h/C:/../x', 'https://h:/C:/../x', 'http:/C:/../x', 'http:C:/../x', 'http://C:/../x', 'http:///C:/../x', 'asb:/C:/../x', 'asb://C:/../x', 'asb:///C:/../x', 'asb://h/C:/../x', '/file:/C:/../x', '//h?/C:/../x', 'asb://@/x', 'asb://u:p@/x', 'asb://@', 'asb://u@h/@/x', 'http://u@/x', 'http://h\\@/x', '/a?b=/C:/../x', '/xn--a/..', '//xn--a/xn--b?c=XN--d', '//XN--A.com:1/x',
  '/\t', '/a\tb', '/%00', '/%0a', '/a?\\', '//EXAMPLE.com/x', '//xn--/x', '//%78n--/x', '//x%6e--/x', '//%58%4E--/x', '//xn%2d-/x', '//xn-%2D/x', '//%78%6e%2d%2d/x', '//%78n--1/x', '//a.%78n--/x', '//%77n--/x', 'http://%78n--1/', 'http://%78n--/', '//xn--a/x', '//xn--.%c3%a9/x', '//xn--a.%C3%A9/x', '//xn--ls8h.%c3%a9/x', '//xn--a.b/%c3%a9', '//%c3%a9@xn--a/x', '//1.2.3/x', '//1.2.3.256/x', '//0x7f.1/x', '//a%2fb/x', '//a%41b/x', '//a..b/x', '//a_b/x', '//[::1]/x', '//[::g]/x',
  '//h:/x', '//h:0/x', '//h:a/x', '//@/x', '//u@/x', '//u@h/x', '//h?x=1', '//h#x', '/?', '/?x', '?x=1', '#x', '', 'a', 'a/b', '../a', '..', '/a/b/../../../c', '/a/b/../', '/.', '/...', '/a/.../b', '/%2E%2E/%2e/x', '*x', '*?a', 'http://h%41/x',
  // The marks that the port puts in a target.
  '/asb00000000c', '/asb00000000c/C:/../x', '/C:/asb00000000/asb00000001c/C|/x', '/asb0000\t0000c/C:/../x', '/a?b=asb00000000c', '//xn--a/asb00000000h', '//asb00000000h/C:/x', '/asb0000000/C:/../x', '/asb00000000', '/C:/asb0000000é',
  '/asb0colon0mark', '/a?asb0colon0mark=1', '/api/threads/xasb0colon0marky/open', '/asb0colon', '/asb0bar', '//xn--a/asb0hyphens', '/asb0/C:/../asb0colon', '/asb00/asb0/C|/../x', '/C:/../asb0colon?asb0colon=asb0bar#asb0', '/a?asb0col%6Fn=asb0b%61r', '/asb0\tcolon/C:/../x', '//xn--a/asb0hyphens/C:/../asb00?xn--b',
  ...['///a//b', '////api/panel', 'a/../b', '/C|/../x', '//C:/../x', '//h/C:/../x', '///a/../C|/../x', '///x/C:/../../y', '//h:8/x', '//u@h/x', '//[::1]/x', '//[::1]:8/x', '//[/x', '//localhost/x', '', '//', '?a', '#a', '\\\\h\\x', '///C:', '///C:/..', '///C:/.', '////C:/../x', '///C:x/../y', '//C:', '//C|', '//%43:/x', '///%43:/../x', 'C|/a/%2e%2E/%2E.', '//a%2fb/x', '///C|/C|/..', '///1:/..'].map((text) => `file:${text}`)];
const PIECES = ['/', '/', '/', '/', '.', '..', '%2e', '%2E%2e', '%2f', '%5c', '\\', 'a', 'api', 'B', ':', '@', '?', '?', '&', '=', '+', '%20', '%', '%4', '%41', '%c3%a9', '%ff', '%F0%9F%98%80', '#', '[', ']', '^', '|', '{', '}',
  '"', '<', '>', '`', "'", '~', '!', '$', '(', ')', '*', ',', ';', '-', '_', '0', '1.2', '//', 'http:', 'https:', 'file:', 'http://h', '//h', '//h:8', '%7e', '%00', '%0a', 'C:', 'C|', 'xn--'];
const urls = ['http://127.0.0.1', 'https://asb', 'http://asb'].flatMap((base) => [...TARGETS, ...Array.from({ length: count * 4 }, () => pick(['', '/', '/', 'file:']) + words(PIECES, 9))]
  // The server takes no target that starts with a letter and a bar.
  .filter((target) => !target.startsWith('C|')).map((target) => [target, base, parsed(target, base)]));

// --- The parser ---
// Rows: `[kind, parts, the limit of the head, no body, events]`. The parser of Node.js gets the parts one after the other, and then the end.
const { HTTPParser, methods: METHOD_NAMES } = createRequire(import.meta.url)('_http_common');
function parse(kind, parts, maxHead, noBody) {
  const parser = new HTTPParser();
  // `maxHeadersCount` of a server and of a client.
  parser.maxHeaderPairs = 2000;
  parser.initialize(HTTPParser[kind === 'request' ? 'REQUEST' : 'RESPONSE'], {}, maxHead, 0);
  const events = [];
  let [names, target] = [[], ''];
  parser[HTTPParser.kOnMessageBegin | 0] = () => { events.push(['begin']); };
  parser[HTTPParser.kOnHeaders | 0] = (more, text) => { names.push(...more); target += text; };
  parser[HTTPParser.kOnHeadersComplete | 0] = (major, minor, list = names, method, url = target, status = 0, message, upgrade, keepAlive) => {
    const headers = Array.from({ length: Math.min(1000, list.length / 2) }, (_, index) => [list[index * 2].toLowerCase(), list[index * 2 + 1]]);
    events.push(['head', kind === 'request' ? (method === 46 ? 'QUERY' : METHOD_NAMES.slice(0, 34)[method] ?? 'RTSP') : '', kind === 'request' ? url : '', status, `${major}.${minor}`, headers, keepAlive]);
    [names, target] = [[], ''];
    return noBody ? 1 : 0;
  };
  parser[HTTPParser.kOnBody | 0] = (chunk) => {
    if (events.at(-1)[0] === 'body') events.at(-1)[1] += chunk.toString('latin1');
    else events.push(['body', chunk.toString('latin1')]);
  };
  parser[HTTPParser.kOnMessageComplete | 0] = () => { [names, target] = [[], '']; events.push(['end']); };
  for (const part of [...parts, null]) {
    const result = part === null ? parser.finish() : parser.execute(Buffer.from(part, 'latin1'));
    if (result instanceof Error) { events.push(['error', result.code, result.reason]); break; }
  }
  return events;
}
const HEAD_SIZE = 16 * 1024;
const LINE = 'POST / HTTP/1.1\r\n';
const REPLY = 'HTTP/1.1 200 OK\r\n';
const CHUNKS = 'Transfer-Encoding: chunked\r\n\r\n';
const EXTENSIONS = ['', ' ', '\t', '\r', '\n', 'x', ';', ';a', ';a;b', ';a=b;c', ';a=', ';=b', '; a=b', ';a b', ';a= b', ';a\x01', ';a=\xe9', ';a="b c"', ';a="b\\"c"', ';a="b"x', ';a="b";c', ';a="b', ';a="\\\x01"', ';a="\x01"', ';a=b"c"', ';a\n', ';a=b\n', ';a="b"\n', ';a="b" ',
  ';a=b=c', ';a"', ';a=\n', ';\n', ';;', ';a;;', ';a=b;=c', ';"a"', ';a="\xe9\t "', ';\t'];
const VALUES = ['', ' ', 'close', 'x, close', 'close,x', 'x close', 'close x', 'close ,x', 'close\t', 'closex', 'keep-alive, close', 'Keep-Alive', 'x,\tclose', 'close\t,x', 'x,,close', 'close;', 'upgrade', '3', '0', '3 ', '3\t', '3 4', '+3', '18446744073709551615', '18446744073709551616', 'chunked', 'gzip', 'gzip, chunked', 'chunked, gzip',
  'chunked,', 'chunked ', 'chunked\t', 'chunked x', 'xchunked', 'chunkedx', ',chunked', 'gzip,\tChunked', 'chunke, chunked', 'b\x01', 'b\x7f', 'b\xff', 'b\0', 'b\r\n c', '\r\n c', 'b\n', 'b\rx', '\n', '\rx', '\x01'];
const NAMES_OF_LLHTTP = ['Connection', 'Proxy-Connection', 'Content-Length', 'Transfer-Encoding', 'Upgrade', 'a'];
const first = (line) => [`${line}\r\n\r\n`];
const REQUEST_LINES = [...METHOD_NAMES, 'PRI', 'ANNOUNCE', 'DESCRIBE', 'FLUSH', 'GET_PARAMETER', 'PAUSE', 'PLAY', 'RECORD', 'REDIRECT', 'SETUP', 'SET_PARAMETER', 'TEARDOWN'].flatMap((method) => [`${method} / HTTP/1.1`, `${method} /`, `${method}X / HTTP/1.1`]).map((line) => [line])
  .concat(['GET / RTSP/1.0', 'PLAY / RTSP/1.0', 'PUT / RTSP/1.0', 'PLAY / ICE/1.0', 'SOURCE / ICE/1.0', 'PRI * HTTP/2.0\r\n\r\nSM', 'PRI * HTTP/2.0\r\n\r\nSX', 'PRI / HTTP/1.1', 'GET / HTTP/0.9', 'GET / HTTP/2.0', 'GET / HTTP/1.2', 'GET / HTTP/1.x', 'GET / HTTP/x', 'GET / HTTP/1x', 'GET / HTTQ', 'GET / HTTP/1.1 ', 'GET / HTTP/1.1\n',
    'GET / HTTP/1.1\rx', 'GET /\n', 'GET /\rx', 'GET /   HTTP/1.1', 'GET   / HTTP/1.1', 'GET \t/', 'GET', 'GETX', 'X', 'XYZ', 'get /', '\r\n\r\nGET / HTTP/1.1', 'CONNECT h:1 HTTP/1.1', 'CONNECT / HTTP/1.1', 'CONNECT a@@b', 'CONNECT " HTTP/1.1', 'CONNECT [::1]:2 HTTP/1.1']).map((line) => first(line))
  .concat(['http://h/a', 'http:///x', 'http://h', 'http://', 'http://a@b@c', 'http://a@@c', 'http://@', 'http', 'a1', 'http:x', 'http:/x', 'http://h\\', 'http://h"', 'http://h#', 'http://h%41/x', 'http://[::1]/', 'http://h?a', '/\t', '/\f', '/\x7f', '/\x01', '/?\x01', '/#\x01', '/#a\x01', '/##', '/#a#?b', '/?a?b', '/a"<>`{}|^\\', '?a', '\x80', '/\xe9', '*x', '*?a', '*', ''].map((target) => first(`GET ${target} HTTP/1.1`)));
const REPLY_LINES = ['HTTP/1.1 200 OK', 'HTTP/1.2 200 OK', 'HTTP/2.0 200 OK', 'HTTP/0.9 200 OK', 'HTTP/1.0 200 OK', 'HTTP/1.1  200', 'HTTP/1.1 2000', 'HTTP/1.1 20', 'HTTP/1.1 20 ', 'HTTP/1.1 abc', 'HTTP/1.1 200', 'HTTP/1.1 200 ', 'HTTP/1.1 200\n', 'HTTP/1.1 200 \n', 'HTTP/1.1 200 O\n', 'HTTP/1.1 200 O\rx', 'HTTP/1.1 200\rx', 'HTTP/1.1 200\x01', 'HTTP/1.1 200 \x01\xff', 'HTTP/1.1 099 x', 'HTTP/1.1 999 x',
  'HTTP/1.1 000', 'XTTP', 'GET / HTTP/1.1', 'RTSP/1.0 200 OK', 'ICE/1.0 200 OK', ' HTTP/1.1', '\r\nHTTP/1.1 200 OK', 'HTTP/1.1x', 'HTTP/x', 'HTTP/1x', 'HTTP/1.x', 'HTTP/1.1 100 C', 'HTTP/1.1 103 C', 'HTTP/1.1 204 N', 'HTTP/1.1 304 N'].map((line) => first(line));
const HEADERS = ['\n', '\rx', ': a', 'a b: c', 'a : c', 'connection : c', 'content-length : 3', 'a', 'a\n', 'a(b: c', 'a\x80: b', '"a": b', 'A_b-C.1!#$%&\'*+^`|~: b', ' a: b', '\ta: b', 'a: b\r\n c: d'].map((line) => `${line}\r\n`)
  .concat(NAMES_OF_LLHTTP.flatMap((name) => VALUES.map((value) => `${name}: ${value}\r\n`)))
  .concat(['Content-Length', 'Transfer-Encoding'].flatMap((one) => ['Content-Length', 'Transfer-Encoding'].flatMap((two) => [['3', '3'], ['chunked', 'chunked'], ['gzip', 'chunked'], ['chunked', 'gzip'], ['0', 'x'], ['chunked', ''], ['3', '4']].map(([a, b]) => `${one}: ${a}\r\n${two}: ${b}\r\n`))));
const BODIES = [...EXTENSIONS.map((text) => `3${text}\r\nabc\r\n0\r\n\r\n`), '\r\n', 'x', '3\n', '3\rx', '3\r\nabcd', '3\r\nabc\n', '3\r\nabc\rx', '1\r\na\r\n1\r\nb\r\n0\r\n\r\n', '0\r\nx: y\r\n\r\n', '0\r\nConnection: close\r\n\r\nGET', '0\r\nContent-Length: 3\r\n\r\n', '0\r\nTransfer-Encoding: x\r\n\r\n', '0\r\n: y', '0\r\n x', '0\r\n\n', '0\r\n\rx', '000\r\n\r\n', 'ffffffffffffffff\r\nabc', '10000000000000000\r\n',
  '00000000000000000000003\r\nabc\r\n', ...[16_383, 16_384, 16_385].flatMap((size) => [`3;${'a'.repeat(size)}\r\n`, `3;a=${'b'.repeat(size - 1)}\r\n`, `3;a="${'b'.repeat(size - 3)}"\r\n`, `0\r\na: ${'b'.repeat(size - 1)}\r\n\r\n`])];
const fixedRows = [
  ...REQUEST_LINES.map((parts) => ['request', parts]), ...REPLY_LINES.map((parts) => ['reply', parts]),
  ...HEADERS.flatMap((text) => [['request', [`${LINE}${text}\r\nabcdef`]], ['reply', [`${REPLY}${text}\r\nabcdef`]]]),
  ...BODIES.map((text) => ['request', [`${LINE}${CHUNKS}${text}`]]),
  ...['close', 'keep-alive', 'keep-alive, close'].flatMap((value) => ['1.0', '1.1'].map((version) => ['request', [`GET / HTTP/${version}\r\nConnection: ${value}\r\n\r\n\r\n\r\nx`]])),
  ...['', 'Content-Length: 2\r\n', CHUNKS.slice(0, -2)].flatMap((text) => [['request', [`${LINE}Connection: Upgrade\r\nUpgrade: x\r\n${text}\r\n2\r\nab\r\n0\r\n\r\nGET`, 'GET / HTTP/1.1\r\n\r\n']], ['reply', [`${REPLY}${text}\r\n2\r\nab\r\n0\r\n\r\n`], HEAD_SIZE, true]]),
  ...[102, 103, 104, 199, 204, 205, 304].flatMap((status) => ['', 'Content-Length: 1\r\n', 'Transfer-Encoding: chunked\r\n', 'Transfer-Encoding: gzip\r\n'].map((text) => ['reply', [`HTTP/1.1 ${status} OK\r\n${text}\r\n1\r\na\r\n0\r\n\r\n`]])),
  ...[16_382, 16_383, 16_384].flatMap((size) => [[`GET /${'b'.repeat(size - 1)} HTTP/1.1\r\n\r\n`], [`GET / HTTP/1.1\r\na: ${'b'.repeat(size - 2)}\r\n\r\n`], [`GET /${'b'.repeat(size - 1)}`]].map((parts) => ['request', parts]).concat([['reply', [`HTTP/1.1 200 ${'O'.repeat(size)}\r\n\r\n`]]])),
  ...[999, 1000, 1001, 1500].flatMap((number) => ['reply', 'request'].flatMap((kind) => {
    const [line, lines] = [kind === 'reply' ? REPLY : LINE, 'a: b\r\n'.repeat(number)];
    return [`${line}${lines}Content-Length: 1\r\n\r\nx`, `${line}${lines}a`, `${line}${lines}a(`, `${line}${CHUNKS}0\r\n${lines}\r\n`].map((text) => [kind, [text]]);
  })),
];
const SOME = ['Host: h', 'a: b', 'Connection: close', 'Connection: keep-alive', 'Content-Length: 3', 'Content-Length: 0', 'Transfer-Encoding: chunked', 'Transfer-Encoding: chunked', 'Upgrade: x', 'Connection: upgrade', ...NAMES_OF_LLHTTP.map((name) => `${name}: `)];
const BYTES = ['\0', '\x01', '\t', '\n', '\r', '\r\n', ' ', '"', '#', '%', '(', ',', '/', '0', '3', ':', ';', '=', '?', '@', 'A', 'a', '\\', '\x7f', '\x80', '\xff', '//', 'chunked', 'close', '\f'];
const SOME_TARGETS = ['/', '/a?b=c#d', '*', 'http://h/x', '/\xe9'];
function randomRow() {
  const kind = pick(['request', 'request', 'reply']);
  const one = () => {
    const lines = Array.from({ length: int(4) }, () => pick(SOME) + pick(['', '', pick(VALUES)]));
    const line = kind === 'request' ? `${pick(['GET', 'POST', pick(METHOD_NAMES)])} ${pick(SOME_TARGETS)} HTTP/1.${pick(['1', '1', '0'])}` : `HTTP/1.${pick(['1', '1', '0'])} ${pick([200, 200, 404, 100, 204, 304])} OK`;
    return `${[line, ...lines].join('\r\n')}\r\n\r\n${pick(['', 'abc', '3\r\nabc\r\n0\r\n\r\n', pick(BODIES.slice(0, 50))])}`;
  };
  let text = one() + (int(3) ? '' : one());
  for (let change = int(4); change > 0; change -= 1) {
    const at = int(text.length);
    text = pick([() => text.slice(0, at) + pick(BYTES) + text.slice(at), () => text.slice(0, at) + pick(BYTES) + text.slice(at + 1), () => text.slice(0, at) + text.slice(at + 1)])();
  }
  const [one_, two] = [int(text.length), int(text.length)].sort((a, b) => a - b);
  const parts = int(2) ? [text] : [text.slice(0, one_), text.slice(one_, two), text.slice(two)].filter(Boolean);
  return [kind, parts, pick([...Array(8).fill(HEAD_SIZE), 8, 20, 40]), int(5) === 0];
}
const messages = [...fixedRows, ...Array.from({ length: count * 20 }, randomRow)].map(([kind, parts, maxHead = HEAD_SIZE, noBody = false]) => [kind, parts, maxHead, noBody, parse(kind, parts, maxHead, noBody)]);

// --- The server ---
// A request names its handler in `x-do`, so that its target is free.
async function readBytes(request, limit) {
  const chunks = [];
  let size = 0;
  for await (const chunk of request) { size += chunk.length; if (size > limit) return null; chunks.push(chunk); }
  return Buffer.concat(chunks);
}
const HANDLERS = {
  async none(request, response) {
    const { headers, method } = request;
    const body = await readBytes(request, Infinity);
    sendJson(response, 200, { method, url: parsed(request.url, 'https://asb'), headers, body: body.toString('latin1') });
  },
  json: (request, response) => sendJson(response, 200, { ok: true }),
  headers(request, response) { response.setHeader('cache-control', 'no-store'); response.setHeader('etag', '"x"'); sendJson(response, 404, { error: 'é' }); },
  sized: (request, response) => { response.setHeader('content-type', 'text/plain'); response.end(Buffer.from('sized')); },
  empty: (request, response) => { response.writeHead(202, {}); response.end(''); },
  'empty-sized': (request, response) => { response.statusCode = 200; response.end(); },
  unchanged: (request, response) => { response.writeHead(304, { etag: '"x"' }); response.end(); },
  'no-content': (request, response) => { response.writeHead(204); response.end(); },
  allow(request, response) { response.setHeader('allow', 'POST'); request.resume(); response.statusCode = 405; response.end('Method not allowed'); },
  refuse(request, response) { request.resume(); sendJson(response, 403, { error: 'no' }); },
  async limit(request, response) {
    try { sendJson(response, 200, await readJsonBody(request, 100)); }
    catch (error) { sendJson(response, error.statusCode || 400, { error: error.statusCode ? error.message : 'syntax' }); }
  },
  // As the gateway does it.
  async close(request, response) {
    const size = await new Promise((resolve) => {
      let size = 0;
      request.on('data', (chunk) => { size += chunk.length; if (size > 1000) resolve(size); });
      request.on('end', () => resolve(size));
      request.on('error', () => {});
    });
    if (size <= 1000) { sendJson(response, 200, {}); return; }
    response.setHeader('connection', 'close');
    response.once('finish', () => request.socket.destroySoon());
    request.resume();
    sendJson(response, 413, { error: 'large' });
  },
  // As the connector does it.
  async destroy(request, response) {
    let size = 0;
    for await (const chunk of request) {
      size += chunk.length;
      if (size > 1000) {
        response.setHeader('connection', 'close');
        response.once('finish', () => request.destroy());
        sendJson(response, 413, { error: 'large' });
        return;
      }
    }
    sendJson(response, 200, {});
  },
  events(request, response) {
    response.writeHead(200, { 'content-type': 'text/event-stream; charset=utf-8', 'cache-control': 'no-cache, no-transform', connection: 'keep-alive' });
    response.write('\n');
    response.write('event: a\n');
    setTimeout(() => { response.write('data: 1\n\n'); response.end(); }, 20);
  },
  cut(request, response) { response.writeHead(200, { 'content-type': 'text/plain' }); response.write('part'); setTimeout(() => response.destroy(), 20); },
  silent: (request) => { request.socket.destroy(); },
  slow: (request, response) => { setTimeout(() => sendJson(response, 200, { slow: true }), 100); },
  hold: () => {},
};
const DEFAULTS = {};
const SHORT = { headersTimeout: 300, requestTimeout: 900, keepAliveTimeout: 1, keepAliveTimeoutBuffer: 499, connectionsCheckingInterval: 20 };
async function handle(request, response) {
  // A client that left.
  try { await HANDLERS[request.headers['x-do'] ?? 'none'](request, response); } catch {}
}
const servers = {};
for (const [name, options] of Object.entries({ loopback: DEFAULTS, gateway: { keepAliveTimeout: 65_000, headersTimeout: 10_000, requestTimeout: 75_000 }, short: SHORT })) {
  const server = http.createServer(options, handle);
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  servers[name] = server;
}

// A step is text to send, `{ repeat, count }` for a long text, a number of milliseconds to wait, `{ until }` text that must come first, or `{ fin: true }`.
// The result has all bytes from the server, and if and when it closed the connection.
async function exchange({ server, port = servers[server].address().port, steps, quietMs = 120, isSecure = false }) {
  const socket = isSecure ? tls.connect({ port, host: '127.0.0.1', allowHalfOpen: true, rejectUnauthorized: false }) : net.connect({ port, host: '127.0.0.1', allowHalfOpen: true });
  let text = '';
  let closedAtMs = null;
  const startedAtMs = Date.now();
  let lastAtMs = startedAtMs;
  socket.on('data', (chunk) => { text += chunk.toString('latin1'); lastAtMs = Date.now(); });
  const closed = () => { closedAtMs ??= Date.now() - startedAtMs; };
  socket.on('end', closed);
  socket.on('close', closed);
  socket.on('error', closed);
  await new Promise((resolve) => { socket.once(isSecure ? 'secureConnect' : 'connect', resolve); socket.once('error', resolve); });
  for (const step of steps) {
    if (typeof step === 'string') { if (closedAtMs === null) socket.write(Buffer.from(step, 'latin1')); }
    else if (typeof step === 'number') await sleep(step);
    else if (step.fin) socket.end();
    else if (step.repeat) { if (closedAtMs === null) socket.write(step.repeat.repeat(step.count)); }
    else for (let round = 0; round < 300 && !text.includes(step.until) && closedAtMs === null; round += 1) await sleep(5);
    lastAtMs = Date.now();
  }
  while (closedAtMs === null && Date.now() - lastAtMs < quietMs) await sleep(5);
  const ended = closedAtMs !== null;
  socket.destroy();
  return { text, ended, ...(quietMs > 1000 && ended ? { endedAtMs: closedAtMs } : {}) };
}

const head = (line, headers = {}, body = '') => `${line} HTTP/1.1\r\nHost: h\r\n${Object.entries(headers).map(([name, value]) => `${name}: ${value}\r\n`).join('')}\r\n${body}`;
const call = (name, headers = {}, body = '', method = body ? 'POST' : 'GET') => head(`${method} /x`, { 'x-do': name, ...(body && !headers['transfer-encoding'] ? { 'content-length': body.length } : {}), ...headers }, body);
const chunked = (...parts) => `${parts.map((part) => `${part.length.toString(16)}\r\n${part}\r\n`).join('')}0\r\n\r\n`;
const TE = { 'transfer-encoding': 'chunked' };
const NEXT = call('sized');
const cases = [];
const add = (name, steps, options = {}) => cases.push({ name, server: 'loopback', steps: Array.isArray(steps) ? steps : [steps], ...options });

for (const name of Object.keys(HANDLERS).filter((key) => key !== 'hold')) {
  for (const server of ['loopback', 'gateway']) add(`${name} on ${server}`, [call(name), { until: '\r\n\r\n' }, 40, NEXT], { server });
  // A cut reply to HEAD has no part to cut, and no ASB route streams to HEAD.
  if (name !== 'cut') add(`${name} HEAD`, [call(name, {}, '', 'HEAD'), 60, NEXT]);
  add(`${name} with connection close`, [call(name, { connection: 'close' }), 60, NEXT]);
  add(`${name} 1.0`, [call(name).replace('HTTP/1.1', 'HTTP/1.0'), 60, NEXT]);
  add(`${name} 1.0 keep-alive`, [call(name, { connection: 'keep-alive' }).replace('HTTP/1.1', 'HTTP/1.0'), 60, NEXT]);
  add(`${name} POST`, [call(name, {}, 'x'.repeat(50)), 60, NEXT]);
  add(`${name} POST chunked`, [call(name, TE, '', 'POST'), 20, chunked('abc', 'defg'), 60, NEXT]);
  // The client ends its side at once: the replies that are ready go out before the end.
  add(`${name}, fin at once`, [call(name), { fin: true }]);
  add(`${name} with connection close, fin at once`, [call(name, { connection: 'close' }), { fin: true }]);
  add(`${name} POST, fin at once`, [call(name, {}, 'x'.repeat(50)), { fin: true }]);
  add(`${name} two times, fin at once`, [call(name) + call(name, {}, 'abc'), { fin: true }]);
  // More bytes in the same packet and in the next one.
  add(`${name} and garbage`, [`${call(name)}hello\r\n\r\n`]);
  add(`${name} and garbage later`, [call(name), 40, 'hello\r\n\r\n']);
}
// Early replies: the rest of the body goes away, and the next request gets its reply.
for (const size of [0, 1, 99, 100, 101, 999, 1000, 1001, 70_000, 300_000, 3_000_000]) {
  const body = size < 2 ? ['""'] : ['"', { repeat: 'y', count: size - 2 }, '"'];
  const length = Math.max(2, size);
  for (const name of ['refuse', 'close', 'destroy']) add(`${name} ${size}`, [call(name, { 'content-length': length }, '', 'POST'), ...body, { until: '\r\n0\r\n\r\n' }, 40, ...(name === 'refuse' ? [NEXT] : [])]);
  if (size < 60_000) add(`limit ${size}`, [call('limit', { 'content-length': length }, '', 'POST'), ...body, { until: '\r\n0\r\n\r\n' }, 40, NEXT]);
}
add('refuse before the body', [call('refuse', { 'content-length': 10 }, '', 'POST'), { until: '\r\n0\r\n\r\n' }, 'x'.repeat(10), 30, NEXT]);
add('close with a longer body', [call('close', { 'content-length': 5000 }, '', 'POST'), 'x'.repeat(1001), { until: '\r\n0\r\n\r\n' }]);
add('limit in utf-16 units', [call('limit', { 'content-length': 194 }, '', 'POST'), Buffer.from(JSON.stringify('é'.repeat(96))).toString('latin1'), 30, NEXT]);
// Expect.
for (const value of ['100-continue', '100-Continue', '100-continue, x', 'x 100-continue', '1100-continue', 'x', '']) {
  add(`expect ${value}`, [call('none', { expect: value, 'content-length': 3 }, '', 'POST'), 40, 'abc', 40, NEXT]);
  add(`expect ${value} with no body`, [call('none', { expect: value }), 40, NEXT]);
}
add('expect with a refusal', [call('refuse', { expect: '100-continue', 'content-length': 3 }, '', 'POST'), 40, 'abc', 40, NEXT]);
add('expect 1.0', [call('none', { expect: 'x' }).replace('HTTP/1.1', 'HTTP/1.0')]);
// Heads.
for (const [name, text] of Object.entries({
  garbage: 'hello\r\n\r\n', 'garbage with no line end': 'hello', 'no host': 'GET / HTTP/1.1\r\n\r\n', 'no host 1.0': 'GET / HTTP/1.0\r\n\r\n', 'empty host': 'GET / HTTP/1.1\r\nHost:\r\n\r\n',
  'two hosts': 'GET / HTTP/1.1\r\nHost: a\r\nHost: b\r\n\r\n', 'no host with a body': 'POST / HTTP/1.1\r\nContent-Length: 3\r\n\r\nabc', 'version 1.2': 'GET / HTTP/1.2\r\nHost: h\r\n\r\n',
  'lower case method': head('get /'), 'unknown method': head('FOO /'), 'a method of http': head('PROPFIND /'), 'M-SEARCH': head('M-SEARCH /'), QUERY: head('QUERY /'), PRI: head('PRI *'), LINK: head('LINK /'), SOURCE: head('SOURCE /'),
  DESCRIBE: head('DESCRIBE /'), CONNECT: 'CONNECT h:1 HTTP/1.1\r\nHost: h\r\n\r\n', 'CONNECT with a path': head('CONNECT /'), OPTIONS: head('OPTIONS *'), upgrade: call('json', { connection: 'Upgrade', upgrade: 'websocket' }),
  'upgrade h2c': call('json', { connection: 'Upgrade, HTTP2-Settings', upgrade: 'h2c' }), 'h2 preface': 'PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n', 'leading lines': `\r\n\r\n${call('json')}`,
  'control byte in a value': head('GET /', { a: 'b\x01c' }), 'nul in a value': head('GET /', { a: 'b\0c' }), 'del in a value': head('GET /', { a: 'b\x7fc' }), 'tab in a value': head('GET /', { a: '\tb\tc\t' }),
  'latin1 value': head('GET /', { a: 'b\xc3\xa9\xff\x80' }), 'latin1 name': head('GET /', { 'a\xe9': 'b' }), 'folded header': 'GET / HTTP/1.1\r\nHost: h\r\na: b\r\n c\r\n\r\n', 'space before the colon': 'GET / HTTP/1.1\r\nHost: h\r\na : b\r\n\r\n',
  'no colon': 'GET / HTTP/1.1\r\nHost: h\r\nabc\r\n\r\n', 'empty name': 'GET / HTTP/1.1\r\nHost: h\r\n: b\r\n\r\n', 'bad name': head('GET /', { 'a(b': 'c' }), 'high byte in the target': head('GET /\xe9'), 'control byte in the target': head('GET /a\x01'),
  'tab in the target': head('GET /a\tb'), 'del in the target': head('GET /a\x7f'), 'target foo': head('GET foo'), 'target with a backslash first': head('GET \\a'), 'target ?': head('GET ?a'), 'target asb:x': head('GET asb:x'),
  'space in the target': head('GET /a b'), 'no target': 'GET HTTP/1.1\r\nHost: h\r\n\r\n', 'length 0': head('POST /', { 'content-length': '0' }), 'length +3': head('POST /', { 'content-length': '+3' }, 'abc'),
  'length -1': head('POST /', { 'content-length': '-1' }), 'length 0x3': head('POST /', { 'content-length': '0x3' }, 'abc'), 'empty length': head('POST /', { 'content-length': '' }), 'large length': head('POST /', { 'content-length': '99999999999999999999999' }),
  'length 003': head('POST /', { 'content-length': '003' }, 'abc'), 'two different lengths': 'POST / HTTP/1.1\r\nHost: h\r\nContent-Length: 3\r\nContent-Length: 4\r\n\r\nabc', 'GET with a body': head('GET /', { 'content-length': 3 }, 'abc'),
  'POST with no length': head('POST /'), 'chunk size with letters': head('POST /', TE, 'A\r\n0123456789\r\n0\r\n\r\n'), 'chunk extension': head('POST /', TE, '3;a=b\r\nabc\r\n0\r\n\r\n'), 'chunk trailer': head('POST /', TE, '3\r\nabc\r\n0\r\nx: y\r\n\r\n'),
  'bad chunk size': head('POST /', TE, 'zz\r\nabc\r\n0\r\n\r\n'), 'bad chunk end': head('POST /', TE, '3\r\nabcd\r\n0\r\n\r\n'), 'bad second chunk': head('POST /', TE, '3\r\nabc\r\nxyz\r\n'), 'huge chunk size': head('POST /', TE, 'fffffffffffffffff\r\n'),
  'chunked in capitals': head('POST /', { 'transfer-encoding': 'Chunked' }, '3\r\nabc\r\n0\r\n\r\n'), 'connection close in capitals': call('json', { connection: 'Close' }), 'connection list': call('json', { connection: 'x, close' }), 'another connection list': call('json', { connection: 'close ,x' }), 'connection close with a mark': call('json', { connection: '@close' }), 'two connection words': call('json', { connection: 'x close' }),
  'two requests at once': call('json') + NEXT, 'three requests at once': call('slow') + call('json') + call('none', {}, 'abc'), 'a post and a get at once': call('none', {}, 'abc') + NEXT, 'close and a get at once': call('json', { connection: 'close' }) + NEXT,
  'names in capitals': head('GET /', { 'X-Abc': 'D' }), 'only empty lines': '\r\n\r\n', 'two spaces before the target': head('GET  /'), 'three spaces before the version': 'GET /   HTTP/1.1\r\nHost: h\r\n\r\n',
  'a slow request and garbage': `${call('slow')}hello\r\n\r\n`, 'expect with gzip': call('none', { expect: '100-continue', 'transfer-encoding': 'gzip' }, '', 'POST'), 'gzip': call('json', { 'transfer-encoding': 'gzip' }, '', 'POST'),
  'chunked two times': head('POST /', { 'transfer-encoding': 'chunked,chunked' }, '3\r\nabc\r\n0\r\n\r\n'), 'a long trailer': head('POST /', TE, `3\r\nabc\r\n0\r\na: ${'b'.repeat(17_000)}\r\n\r\n`), 'a long chunk extension': head('POST /', TE, `3;a=${'b'.repeat(17_000)}\r\nabc\r\n0\r\n\r\n`),
  'chunked 1.0': head('POST /', TE, '3\r\nabc\r\n0\r\n\r\n').replace('HTTP/1.1', 'HTTP/1.0'), 'chunked 1.0 with TE': call('sized', { ...TE, te: 'chunked', connection: 'keep-alive' }, '0\r\n\r\n').replace('HTTP/1.1', 'HTTP/1.0'),
  'length with chunked': head('POST /', { 'content-length': 3, ...TE }, '3\r\nabc\r\n0\r\n\r\n'), 'two equal lengths': 'POST / HTTP/1.1\r\nHost: h\r\nContent-Length: 3\r\nContent-Length: 3\r\n\r\nabc', 'bare line feeds': 'GET / HTTP/1.1\nHost: h\n\n', 'version 2.0': 'GET / HTTP/2.0\r\nHost: h\r\n\r\n', 'version 0.9': 'GET /\r\n\r\n',
  'upgrade and more': `${call('json', { connection: 'Upgrade', upgrade: 'h2c' })}hello\r\n\r\n`, ...Object.fromEntries(['X', 'XYZ', 'GETX', 'GET', 'POS', 'GET \t'].map((text) => [`only ${JSON.stringify(text)}`, text])),
  ...Object.fromEntries([' ', ';', ';a\x01', ';a=\xe9', ';a=b', ';a="b c"'].map((text) => [`chunk size with ${JSON.stringify(text)}`, head('POST /', TE, `3${text}\r\nabc\r\n0\r\n\r\n`)])),
})) add(name, [text, 60, NEXT]);
for (const method of http.METHODS) add(`method ${method}`, [head(`${method} /`), 60, NEXT]);
add('a head in pieces', [...call('json')].flatMap((letter) => [letter]).concat([30, NEXT]));
add('a body in pieces', [call('none', { 'content-length': 4 }, '', 'POST'), 20, 'a', 10, 'bc', 10, 'd', 30, NEXT]);
add('a reply after the bad chunk', [call('json', TE, '', 'POST'), { until: '\r\n0\r\n\r\n' }, 'zz\r\n', 40]);
// Duplicate headers.
for (const name of ['age', 'authorization', 'content-type', 'etag', 'expires', 'from', 'host', 'if-modified-since', 'if-unmodified-since', 'last-modified', 'location', 'max-forwards', 'proxy-authorization', 'referer', 'retry-after',
  'server', 'user-agent', 'cookie', 'origin', 'if-none-match', 'accept-encoding', 'accept', 'x-asb-file-name', 'x-asb-phone-device-id', 'x-asb-source-token', 'connection', 'date', 'vary', 'mcp-method', 'webhook-id', 'expect-ct']) {
  for (const [first, second] of [['a', 'b'], ['', 'b'], ['a', ''], ['b, c', ' d ']]) {
    if (name === 'host') add(`two of host ${first}/${second}`, `GET / HTTP/1.1\r\nHost: ${first}\r\nHost: ${second}\r\n\r\n`);
    else add(`two of ${name} ${first}/${second}`, `GET / HTTP/1.1\r\nHost: h\r\n${name}: ${first}\r\nx: 1\r\n${name.toUpperCase()}: ${second}\r\n\r\n`);
  }
}
// Limits of the head. The exact byte is free (H-03), so the cases stay away from it.
for (const size of [15_000, 17_000, 40_000]) add(`a head of ${size}`, [head('GET /', { a: 'b'.repeat(size) }), 60, NEXT]);
for (const size of [15_000, 17_000]) add(`a target of ${size}`, [head(`GET /${'b'.repeat(size)}`), 60, NEXT]);
add('a head of 17000 with no end', ['GET / HTTP/1.1\r\nHost: h\r\na: ', 'b'.repeat(17_000), 60]);
for (const number of [150, 998, 999, 1000, 1900]) add(`${number} headers`, [`GET / HTTP/1.1\r\nHost: h\r\n${'a: b\r\n'.repeat(number)}\r\n`, 60, NEXT]);
// The client goes.
add('fin after the request', [call('json'), { until: '\r\n0\r\n\r\n' }, { fin: true }]);
add('three requests and fin at once', [call('json') + call('slow') + call('json'), { fin: true }]);
add('garbage and fin at once', ['hello\r\n\r\n', { fin: true }]);
add('half a head and fin at once', ['GET / HTT', { fin: true }]);
add('fin with a slow handler', [call('slow'), 20, { fin: true }]);
add('fin in the head', ['GET / HTT', 20, { fin: true }]);
add('fin in the body', [call('none', { 'content-length': 10 }, '', 'POST'), 'abc', 20, { fin: true }]);
add('fin in a chunked body', [call('none', TE, '', 'POST'), '3\r\nabc\r\n', 20, { fin: true }]);
add('fin with no request', [{ fin: true }]);
// Time limits: 300 ms for the head, 900 ms for the request, 500 ms idle.
const long = { server: 'short', quietMs: 1500 };
add('no request', [], long);
add('half a head', ['GET / HTT'], long);
add('a late first byte', [200, 'GET / HTT'], long);
add('late empty lines', [200, '\r\n'], long);
add('a late head', [250, call('none', { 'content-length': 10 }, 'ab', 'POST')], long);
add('empty lines after a reply', [call('json'), 100, '\r\n', 300, '\r\n'], long);
add('a slow head', ['GET / HTT', 200, 'P/1.1\r\n', 200, 'Host: h\r\n'], long);
add('idle after a reply', [call('json')], long);
add('a second request before the idle limit', [call('json'), 350, call('json')], long);
add('half a second head', [call('json'), 100, 'GET / HTT'], long);
add('half a body', [call('none', { 'content-length': 10 }, '', 'POST'), 'abc'], long);
add('half a body, refused', [call('refuse', { 'content-length': 10 }, '', 'POST'), 'abc'], long);
add('a slow refused body', [call('refuse', { 'content-length': 10 }, '', 'POST'), ...['a', 200, 'a', 200, 'a', 200, 'a', 200, 'a', 200, 'a', 200]], long);
add('a held reply', [call('hold')], { server: 'short', quietMs: 1400 });
add('a held reply and half a head', [call('hold'), 50, 'GET / HTT'], long);
add('a held body and reply', [call('hold', { 'content-length': 10 }, '', 'POST')], long);

// Several requests in one packet, or in two. Node.js runs what waits only after a part of a body.
const PARTS = {
  json: call('json'), sized: NEXT, 'json close': call('json', { connection: 'close' }), 'POST refuse': call('refuse', {}, 'abc'), 'POST refuse close': call('refuse', { connection: 'close' }, 'abc'), 'POST refuse chunked': call('refuse', TE, chunked('abc', 'de'), 'POST'), 'POST': call('none', {}, 'abc'), 'POST close': call('none', { connection: 'close' }, 'abc'),
  'POST chunked': call('none', TE, chunked('abc', 'de'), 'POST'), 'POST limit': call('limit', {}, '[1]'), 'POST too long': call('close', {}, 'x'.repeat(1001)), 'POST too long and close': call('destroy', { connection: 'close' }, 'x'.repeat(1001)), events: call('events'), 'POST events': call('events', {}, 'abc'), slow: call('slow'), 'POST slow': call('slow', {}, 'abc'), HEAD: call('sized', {}, '', 'HEAD'),
  'expect sized': call('sized', { expect: '100-continue' }), 'expect json': call('json', { expect: '100-continue' }), 'expect HEAD': call('sized', { expect: '100-continue' }, '', 'HEAD'), 'expect POST': call('none', { expect: '100-continue' }, 'abc'), 'bad expect': call('none', { expect: 'x', ...TE }, chunked('abc'), 'PUT'), 'no host': 'POST / HTTP/1.1\r\nContent-Length: 3\r\n\r\nabc', silent: call('silent'), 'POST silent': call('silent', {}, 'abc'), garbage: 'zz\r\n', 'bad chunk': call('json', TE, '3\r\nabc\r\nzz\r\n', 'POST'),
};
// The baseline ends a socket itself only for an address that is not allowed, so then for each request of a connection.
const isPossible = (names) => !names.slice(1).some((name) => name.endsWith('silent'));
const pipelines = Object.keys(PARTS).flatMap((one) => Object.keys(PARTS).map((two) => [one, two])).concat(Array.from({ length: count * 4 }, () => Array.from({ length: 3 + int(2) }, () => pick(Object.keys(PARTS))))).filter(isPossible);
const packets = (names) => {
  const text = names.map((name) => PARTS[name]).join('');
  if (names.length === 2 || int(2)) return [text];
  const at = 1 + int(text.length - 1);
  return [text.slice(0, at), 60, text.slice(at)];
};
for (const names of pipelines) add(`packet of ${names.join(', ')}`, packets(names), { quietMs: 200 });
// It also does so at the trailers of a message, and at the 32nd header of a head: there it gives headers to its JavaScript code.
const TRAILER = call('none', TE, chunked('abc').replace(/\r\n$/, 'x: y\r\n\r\n'), 'POST');
const MANY = (number) => call('json', Object.fromEntries(Array.from({ length: number }, (_, index) => [`a${index}`, 'b'])));
for (const name of Object.keys(PARTS).filter((key) => !key.endsWith('silent'))) {
  for (const [title, text] of Object.entries({ 'a trailer and': TRAILER + PARTS[name], 'a trailer after': PARTS[name] + TRAILER, '32 headers after': PARTS[name] + MANY(30), '31 headers after': PARTS[name] + MANY(29) })) {
    add(`${title} ${name}, and garbage`, `${text}hello\r\n\r\n`, { quietMs: 200 });
  }
}
for (const name of ['silent', 'POST silent']) add(`${name} with expect`, [PARTS[name].replace('\r\n\r\n', '\r\nExpect: 100-continue\r\n\r\n')]);
add('silent chunked with expect', [call('silent', { expect: '100-continue', ...TE }, chunked('abc'), 'POST')]);
add('silent with expect, 1.0', [call('silent', { expect: '100-continue' }).replace('HTTP/1.1', 'HTTP/1.0')]);
for (const size of [999, 1000, 1001, 1200]) add(`${size} bytes and more in two packets`, [call('destroy', { connection: 'close', 'content-length': size }, 'x'.repeat(500), 'POST'), 30, `${'x'.repeat(size - 500)}more`]);

// Targets on the wire.
for (const target of [...TARGETS, ...Array.from({ length: count * 2 }, () => pick(['/', '/', '/', 'http://', 'https://h/', '//h/', 'HTTP://h:8', 'file://']) + words(PIECES, 6))]) {
  add(`target ${target}`, [head(`GET ${target}`), 60]);
}

// Random heads: a good request with a few changes. Only the kind of the reply counts.
const LINES = ['Host: h', 'a: b', 'Connection: close', 'Connection: keep-alive', 'Content-Length: 3', 'Content-Length: 0', 'Expect: 100-continue', 'Expect: y', 'Accept-Encoding: gzip', 'x-y_z.1: "q"; r', 'Origin: http://127.0.0.1:1', 'Transfer-Encoding: chunked'];
const JUNK = ['\x00', '\x01', '\x1f', '\x7f', '\x80', '\xff', ' ', '\t', ':', '\r\n', '(', '@', 'a', ',', '"', '\x0b', '/', ';'];
for (let index = 0; index < count * 2; index += 1) {
  const lines = ['Host: h', ...Array.from({ length: int(4) }, () => pick(LINES))];
  const target = pick(['/', '/a?b=c', '/a%20b', 'http://h/x', '//h/x', '/a\\b', '*', '/{}|^~', '/a;b']);
  let text = `${pick(['GET', 'GET', 'POST', 'PUT', 'DELETE'])} ${target} HTTP/1.1\r\n${lines.join('\r\n')}\r\n\r\n`;
  for (let change = int(3); change > 0; change -= 1) {
    const at = int(text.length - 4);
    text = pick([() => text.slice(0, at) + pick(JUNK) + text.slice(at), () => text.slice(0, at) + pick(JUNK) + text.slice(at + 1)])();
  }
  const body = lines.includes('Transfer-Encoding: chunked') ? '3\r\nabc\r\n0\r\n\r\n' : 'abc';
  add(`random ${index}`, [text, 80, body, 80], { random: true });
}

async function exchangeAll(items, options = {}) {
  const results = [];
  for (let index = 0; index < items.length; index += 16) {
    results.push(...await Promise.all(items.slice(index, index + 16).map(async (item) => ({ ...item, ...await exchange({ ...item, ...options }) }))));
  }
  return results;
}
const exchanges = await exchangeAll(cases);
for (const server of Object.values(servers)) { server.closeAllConnections(); server.close(); }

// --- The client: the bytes of a raw server, and what `http.request` makes of them ---
const FIN = { fin: true };
const REPLIES = {
  sized: ['HTTP/1.1 200 OK\r\nContent-Length: 2\r\nETag: "a"\r\n\r\nok'], chunked: ['HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nok\r\n0\r\n\r\n'],
  'until the end': ['HTTP/1.1 200 OK\r\n\r\nok', { fin: true }], 'no body': ['HTTP/1.1 304 Not Modified\r\nETag: "a"\r\n\r\n'], 'version 1.0': ['HTTP/1.0 200 OK\r\n\r\nok', { fin: true }],
  'after 100': ['HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok'], 'closed at once': [{ fin: true }], reset: [{ reset: true }], 'closed in the head': ['HTTP/1.1 200', { fin: true }],
  'reset in the head': ['HTTP/1.1 200', 30, { reset: true }], 'closed in the body': ['HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nok', 30, { fin: true }], 'reset in the body': ['HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nok', 30, { reset: true }],
  'closed in a chunk': ['HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n9\r\nok', 30, { fin: true }], 'no http': ['SSH-2.0-OpenSSH_9.9\r\n'], 'no http, a letter': ['x'], 'a request': ['GET / HTTP/1.1\r\n\r\n'],
  'a large head': [`HTTP/1.1 200 OK\r\na: ${'b'.repeat(20_000)}\r\n\r\n`], 'bad chunk': ['HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nzz\r\n'],
  // The first line, and lines with a good body after them.
  ...Object.fromEntries(['HTTP/1.2 200 OK', 'HTTP/2.0 200 OK', 'HTTP/1.1 2000 OK', 'HTTP/1.1 abc OK', 'HTTP/1.1 20 OK', 'HTTP/1.1 200', 'HTTP/1.1  200 OK', 'HTTP/1.1 200 O\x01K', 'HTTP/1.1 000 x', 'HTTP/1.1 999 x', 'HTTP/1.1 101 Switching Protocols', 'HTTP/1.1 100 Continue', 'HTTP/1.1 103 Early Hints', 'HTTP/1.1 304 x', 'HTTP/1.1 204 x']
    .map((line) => [line, [`${line}\r\nContent-Length: 2\r\n\r\nok`, 30, FIN]])),
  ...Object.fromEntries(['a(b: c', 'abc', 'a : b', ': b', ' a: b', 'a: b\x01', 'a: b\0', 'a: b\x7f', 'a: b\xff', 'a: b\r\n c', 'a: b\rc', 'Content-Length: x', 'Content-Length: 2', 'Content-Length: 3', 'Content-Length: ', 'content-length: +2', 'Transfer-Encoding: chunked', 'Transfer-Encoding: gzip', 'Connection: close', 'Connection: upgrade\r\nUpgrade: x', 'Etag: "b"\r\nEtag: "c"']
    .map((line) => [`with ${JSON.stringify(line)}`, [`${REPLY}Content-Length: 2\r\n${line}\r\n\r\nok`, 30, FIN]])),
  ...Object.fromEntries(['3 ', '3;', '3;a', '3;a=b', '3;a=\x01', '3x', '-3', '0x3', '', 'fffffffffffffffff'].map((size) => [`chunk size ${JSON.stringify(size)}`, [`${REPLY}${CHUNKS}${size}\r\nabc\r\n0\r\n\r\n`, 30, FIN]])),
  ...Object.fromEntries(['3\r\nabcd\r\n', '3\r\nabc0\r\n\r\n', '3\nabc\n0\n\n', '3\r\nabc\r\n0\r\na: b\r\n\r\n', '3\r\nabc\r\n0\r\na(\r\n\r\n', '3\r\nabc\r\n0\r\n', '3\r\nabc\r\n0\r\n\r\nmore'].map((body) => [`chunks ${JSON.stringify(body)}`, [`${REPLY}${CHUNKS}${body}`, 30, FIN]])),
  'line feeds': ['HTTP/1.1 200 OK\nContent-Length: 2\n\nok'], 'a line feed after a header': [`${REPLY}Content-Length: 2\n\r\nok`], 'more than the length': [`${REPLY}Content-Length: 2\r\n\r\nokmore`], 'more later': [`${REPLY}Content-Length: 2\r\n\r\nok`, 30, 'more'], 'more than the length and close': [`${REPLY}Connection: close\r\nContent-Length: 2\r\n\r\nokmore`],
  'a good reply after a reply': [`${REPLY}Content-Length: 2\r\n\r\nok${REPLY}Content-Length: 1\r\n\r\nx`], 'two times 100': ['HTTP/1.1 100 x\r\n\r\nHTTP/1.1 102 x\r\n\r\n', `${REPLY}Content-Length: 2\r\n\r\nok`], 'empty lines first': [`\r\n\r\n${REPLY}Content-Length: 2\r\n\r\nok`], 'gzip until the end': [`${REPLY}Transfer-Encoding: gzip\r\n\r\nok`, 30, FIN],
  'a reply in pieces': [...`${REPLY}${CHUNKS}2\r\nok\r\n0\r\n\r\n`].flatMap((letter) => [letter, 1]), '1500 headers': [`${REPLY}${'a: b\r\n'.repeat(1500)}ETag: "a"\r\nContent-Length: 2\r\n\r\nok`, 30, FIN], 'closed after 100': ['HTTP/1.1 100 Continue\r\n\r\n', 30, FIN], 'bad after a part': [`${REPLY}${CHUNKS}2\r\nok\r\n`, 30, 'zz\r\n'],
};
const result = (options, body, protocol = http) => new Promise((resolve) => {
  const fail = ({ code, message }) => resolve({ code, message });
  const request = protocol.request({ host: '127.0.0.1', agent: false, ...options }, (response) => {
    const chunks = [];
    response.on('data', (chunk) => chunks.push(chunk));
    response.on('error', fail);
    response.on('end', () => resolve({ status: response.statusCode, etag: response.headers.etag ?? '', body: Buffer.concat(chunks).toString('latin1') }));
  });
  request.on('error', fail);
  request.end(body);
});
const listen = async (server) => { await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve)); return server.address().port; };
const replies = [];
for (const [name, steps] of Object.entries(REPLIES)) {
  const server = net.createServer({ allowHalfOpen: true }, async (socket) => {
    socket.on('error', () => {});
    await new Promise((resolve) => socket.once('data', resolve));
    for (const step of steps) {
      if (typeof step === 'string') socket.write(Buffer.from(step, 'latin1'));
      else if (typeof step === 'number') await sleep(step);
      else if (step.fin) socket.end();
      else socket.resetAndDestroy();
    }
  });
  const port = await listen(server);
  replies.push({ name, steps, result: await result({ port, path: '/a' }) });
  server.close();
}
// The request heads: `[method, body, kept]`.
const heads = [];
for (const [method, body, kept] of [['GET', null, false], ['GET', null, true], ['POST', null, false], ['POST', 'abc', false], ['DELETE', null, false], ['PUT', null, false], ['HEAD', null, false]]) {
  let text = '';
  const server = net.createServer((socket) => socket.on('data', (chunk) => { text += chunk.toString('latin1'); if (text.includes('\r\n\r\n')) socket.end('HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n'); }));
  const port = await listen(server);
  await result({ port, path: '/a?b', method, headers: { 'x-a': '1' }, ...(kept ? { agent: new http.Agent({ keepAlive: true }) } : {}) }, body ?? undefined);
  heads.push([method, body, kept, text.replace(`:${port}`, ':<port>')]);
  server.close();
}

// Paths and headers: `[path, headers, result, the bytes at the server]`. A bad one gives its error with no connection.
const requests = [];
for (const [path, headers] of [...['/a b', '/a\tb', '/a\x7f', '/a\0', '/\xe9', '/\u20ac', '/a<b', '/a#b', '/a"b', '/a\\b', '/%', '*', 'a', '//x', '/a?b c', '/[]{}|^`'].map((path) => [path, {}]),
  ...['a\nb', 'a\rb', 'a\0', 'a\x01', 'a\x7f', 'a\tb', '', ' a ', '\xe9', '\u20ac'].map((value) => ['/', { 'x-a': value }]), ['/', { host: 'other', connection: 'keep-alive' }]]) {
  let text = null;
  const server = net.createServer((socket) => { text = ''; socket.on('error', () => {}); socket.on('data', (chunk) => { text += chunk.toString('latin1'); if (text.includes('\r\n\r\n')) socket.end(`${REPLY}Content-Length: 0\r\n\r\n`); }); });
  const port = await listen(server);
  // `http.request` itself throws these errors.
  const outcome = await new Promise((resolve) => { result({ port, path, headers }).then(resolve, ({ code, message }) => resolve({ code, message })); });
  await sleep(10);
  requests.push([path, headers, outcome, text?.replace(`:${port}`, ':<port>') ?? null]);
  server.close();
}
// Nothing listens on port 1. The last three fail in the call itself.
const refused = [];
for (const host of ['127.0.0.1', '::1', '255.255.255.255', '224.0.0.1', 'ff02::1']) refused.push([host, await result({ host, port: 1, path: '/' })]);
// `localhost` has two addresses. What the client asks for depends on the addresses of the computer, so each row has its own network: `[addresses, host, result]`. The other hosts have no route there.
const networks = [];
for (const [addresses, host] of [...[[], ['10.9.0.1/24'], ['2001:db8::1/128'], ['10.9.0.1/24', '2001:db8::1/128']].map((addresses) => [addresses, 'localhost']), ...['192.168.7.7', '100.64.0.9', '2001:db8::9', 'fe80::1'].map((host) => [[], host])]) {
  const script = `require('node:http').get({ host: '${host}', port: 1, agent: false }).on('error', ({ code, message }) => console.log(JSON.stringify({ code, message })))`;
  const { stdout } = await promisify(execFile)('unshare', ['-rn', 'sh', '-c', `ip link set lo up; ${addresses.map((address) => `ip addr add ${address} dev lo; `).join('')}exec "$0" -e "$1"`, process.execPath, script]);
  networks.push([addresses, host, JSON.parse(stdout)]);
}
// A process that cannot open one more file: `[host, result]`.
const noFiles = [];
for (const host of ['127.0.0.1', '::1']) {
  const script = `try { for (;;) require('node:fs').openSync('/dev/null'); } catch {} require('node:http').get({ host: '${host}', port: 1, agent: false }).on('error', ({ code, message }) => console.log(JSON.stringify({ code, message })))`;
  const { stdout } = await promisify(execFile)('sh', ['-c', 'ulimit -n 64; exec "$0" -e "$1"', process.execPath, script]);
  noFiles.push([host, JSON.parse(stdout)]);
}
// --- `fetch` ---
const fetches = [];
for (const headers of [{}, { accept: 'application/json', 'user-agent': 'x', 'x-a': '1' }]) {
  let text = '';
  const server = net.createServer((socket) => socket.on('data', (chunk) => { text += chunk.toString('latin1'); if (text.includes('\r\n\r\n')) socket.end(`${REPLY}Connection: close\r\nContent-Length: 0\r\n\r\n`); }));
  const port = await listen(server);
  await fetch(`http://127.0.0.1:${port}/a?b#c`, { headers });
  fetches.push([headers, text.replace(`:${port}`, ':<port>')]);
  server.close();
}
// Packed replies: `[coding, body, text]`, and no text for an error.
const TEXT = 'text '.repeat(40);
const [zip, deflated, bare] = [zlib.gzipSync(TEXT), zlib.deflateSync(TEXT), zlib.deflateRawSync(TEXT)];
const changed = (data, place) => { const copy = Buffer.from(data); copy[copy.length - place] ^= 1; return copy; };
const packed = [];
for (const [coding, data] of [['gzip', zip], ['GZIP', zip], ['x-gzip', zip], ['gzip', zip.subarray(0, -3)], ['gzip', zip.subarray(0, 5)], ['gzip', Buffer.concat([zip, zip])], ['gzip', Buffer.concat([zip, Buffer.from('junk')])], ['gzip', changed(zip, 6)], ['gzip', Buffer.from('plain')], ['gzip', Buffer.alloc(0)],
  ['deflate', deflated], ['deflate', bare], ['deflate', deflated.subarray(0, -2)], ['deflate', Buffer.concat([deflated, Buffer.from('junk')])], ['deflate', changed(deflated, 1)], ['deflate', Buffer.from('plain')], ['deflate', Buffer.alloc(0)], ['x-deflate', deflated], ['identity', zip], ['foo', zip]]) {
  const server = http.createServer((request, response) => { response.writeHead(200, { 'content-encoding': coding }); response.end(data); });
  const port = await listen(server);
  let text = null;
  try { text = Buffer.from(await (await fetch(`http://127.0.0.1:${port}/`)).arrayBuffer()).toString('latin1'); } catch {}
  packed.push([coding, data.toString('base64'), text]);
  server.closeAllConnections();
  server.close();
}

// --- TLS ---
const directory = mkdtempSync(path.join(os.tmpdir(), 'asb-make-http-'));
const file = (name) => path.join(directory, name);
const openssl = (...args) => execFileSync('openssl', args, { stdio: ['ignore', 'pipe', 'ignore'] });
const DATES = { good: ['20260101000000Z', '20660101000000Z'], expired: ['20240101000000Z', '20250101000000Z'], early: ['20650101000000Z', '20660101000000Z'] };
// `keyOf` takes the key of another certificate, and `noIds` leaves out the key IDs.
function certificate(name, { dates = 'good', issuer = null, authority = false, host = 'localhost', common = name, key = ['ec', 'ec_paramgen_curve:prime256v1'], keyOf = null, digest = 'sha256', extensions = [authority ? 'basicConstraints=critical,CA:TRUE' : `subjectAltName=DNS:${host},IP:127.0.0.1`], noIds = false,
  ids = noIds ? ['subjectKeyIdentifier=none', 'authorityKeyIdentifier=none'] : ['subjectKeyIdentifier=hash', 'authorityKeyIdentifier=keyid'], more = [], sections = '', subject = `/CN=${common}`, mask = 'utf8only', isVersion1 = false } = {}) {
  if (keyOf) copyFileSync(file(`${keyOf}.key`), file(`${name}.key`));
  else openssl('genpkey', '-algorithm', key[0], ...key.slice(1).flatMap((option) => ['-pkeyopt', option]), '-out', file(`${name}.key`));
  writeFileSync(file(`${name}.ext`), `[x]\n${[...extensions, ...more, ...ids].join('\n')}\n${sections}\n`);
  writeFileSync(file('req.conf'), `[req]\ndistinguished_name=d\nstring_mask=${mask}\n[d]\n`);
  const period = ['-not_before', DATES[dates][0], '-not_after', DATES[dates][1]];
  if (isVersion1) {
    openssl('req', '-x509', '-x509v1', '-config', file('req.conf'), '-key', file(`${name}.key`), '-subj', subject, '-out', file(`${name}.crt`), ...period, ...(issuer ? ['-CA', file(`${issuer}.crt`), '-CAkey', file(`${issuer}.key`)] : []));
    return;
  }
  openssl('req', '-new', '-config', file('req.conf'), '-key', file(`${name}.key`), '-out', file(`${name}.csr`), '-subj', subject);
  openssl('x509', '-req', '-in', file(`${name}.csr`), `-${digest}`, '-extfile', file(`${name}.ext`), '-extensions', 'x', '-out', file(`${name}.crt`), ...period,
    ...(issuer ? ['-CA', file(`${issuer}.crt`), '-CAkey', file(`${issuer}.key`)] : ['-key', file(`${name}.key`)]));
}
const RSA = (bits) => ({ key: ['RSA', `rsa_keygen_bits:${bits}`] });
const EC = (curve) => ({ key: ['ec', `ec_paramgen_curve:${curve}`] });
const NAME = 'subjectAltName=DNS:localhost';
const AUTHORITY = 'basicConstraints=critical,CA:TRUE';
// Each one goes on a root, on a middle certificate, and on the certificate of a server: `[name, extensions, sections]`.
const EXTRAS_OF_ALL = Object.entries({
  policies: ['certificatePolicies=critical,1.2.3.4'], 'policy-limit': ['policyConstraints=critical,requireExplicitPolicy:0'], 'no-any-policy': ['inhibitAnyPolicy=critical,0'], 'policy-map': ['policyMappings=critical,1.2.3:1.2.4'], lists: ['crlDistributionPoints=critical,URI:http://h/x'], 'old-server': ['nsCertType=critical,server'], 'old-client': ['nsCertType=client'], 'old-authority': ['nsCertType=critical,sslCA'], 'old-other': ['nsCertType=objCA'],
  'ms-gated': ['extendedKeyUsage=msSGC'], 'ns-gated': ['extendedKeyUsage=nsSGC'], unknown: ['1.2.3.4=critical,DER:0500'], 'unknown-and-free': ['1.2.3.4=DER:0500'], 'must-staple': ['tlsfeature=critical,status_request'], poison: ['ct_precert_poison=critical,NULL'], 'no-check': ['1.3.6.1.5.5.7.48.1.5=critical,DER:0500'], proxy: ['proxyCertInfo=critical,language:id-ppl-anyLanguage'],
  'empty-usage': ['2.5.29.15=critical,DER:03020700'], 'bad-usage': ['2.5.29.15=DER:0403020780'], 'bad-server-use': ['2.5.29.37=DER:30050601'], 'bad-names': ['2.5.29.30=DER:3003a00130'], 'critical-names': ['issuerAltName=critical,DNS:x'],
});
const derHex = (tag, content) => tag + (content.length / 2).toString(16).padStart(2, '0') + content;
// `nameConstraints`, and what more the certificate of the server has: `[constraints, names, subject]`.
const LIMITS_OF_NAMES = Object.entries({
  fits: ['permitted;DNS:localhost'], 'critical-fits': ['critical,permitted;DNS:localhost'], other: ['permitted;DNS:.corp.test'], 'critical-other': ['critical,permitted;DNS:corp.test'], 'one-of-two': ['permitted;DNS:corp.test,permitted;DNS:LOCALHOST'], excluded: ['excluded;DNS:localhost'], 'excluded-other': ['excluded;DNS:other'], 'both': ['permitted;DNS:localhost,excluded;DNS:localhost'], 'all-hosts': [null, 'DNS:localhost', '/CN=x', '', '2.5.29.30=DER:3006a00430028200'], 'no-host': [null, 'DNS:localhost', '/CN=x', '', '2.5.29.30=DER:3006a10430028200'],
  address: ['permitted;IP:127.0.0.0/255.0.0.0', 'DNS:localhost,IP:127.0.0.1'], 'other-address': ['permitted;IP:10.0.0.0/255.0.0.0', 'DNS:localhost,IP:127.0.0.1'], 'address-with-no-address': ['permitted;IP:10.0.0.0/255.0.0.0'], 'address-6': ['permitted;IP:127.0.0.0/255.0.0.0', 'DNS:localhost,IP:::1'], 'excluded-address-6': ['excluded;IP:2001:db8::/ffff:ffff::', 'DNS:localhost,IP:2001:db8::1'],
  // Addresses and bases with a wrong length: `[bytes of the base, bytes of the address]`.
  ...Object.fromEntries([[9, 5], [9, 4], [8, 5], [0, 0], [0, 4], [7, 4], [16, 8], [33, 16], [32, 17]].flatMap(([base, address]) => ['a0', 'a1'].map((list) => [`${list === 'a0' ? 'permitted' : 'excluded'}-${base}-for-${address}`, [null, `DER:${derHex('30', `82096c6f63616c686f7374${derHex('87', '00'.repeat(address))}`)}`, '/CN=x', '', `2.5.29.30=DER:${derHex('30', derHex(list, derHex('30', derHex('87', '00'.repeat(base)))))}`]]))),
  'under-label': ['permitted;DNS:a.test', 'DNS:localhost,DNS:x.a.test,DNS:a.test'], 'under-dot': ['excluded;DNS:.a.test', 'DNS:localhost,DNS:a.test'], 'under-dot-more': ['excluded;DNS:.a.test', 'DNS:localhost,DNS:x.A.test'], 'part-of-label': ['excluded;DNS:a.test', 'DNS:localhost,DNS:xa.test'],
  directory: ['permitted;dirName:d', NAME.slice(15), '/O=Corp/CN=x', '[d]\nO=corp\n'],
  mail: ['permitted;email:corp.test', 'DNS:localhost,email:a@corp.test'], 'mail-in-subject': ['permitted;email:corp.test', 'DNS:localhost', '/CN=x/emailAddress=a@other.test'],
  uri: ['permitted;URI:corp.test', 'DNS:localhost,URI:https://corp.test:8/x'], 'another-kind': ['excluded;otherName:1.2.3;UTF8:x', 'DNS:localhost,otherName:1.2.4;UTF8:x'],
  common: ['permitted;DNS:corp.test', 'IP:127.0.0.1', '/CN=a.other.test'], 'common-with-a-host': ['permitted;DNS:corp.test', 'DNS:corp.test', '/CN=a.other.test'], 'common-no-host': ['permitted;DNS:corp.test', 'IP:127.0.0.1', '/CN=a name.x'], 'common-localhost': ['permitted;DNS:corp.test', 'IP:127.0.0.1', '/CN=localhost'], 'depth': [null, 'DNS:localhost', '/CN=x', '', '2.5.29.30=DER:3012a010300e82096c6f63616c686f7374810101'],
});
const CERTIFICATES = {
  root: { authority: true }, middle: { authority: true, issuer: 'root' }, good: { issuer: 'root' }, deep: { issuer: 'middle' }, self: {}, 'self-expired': { dates: 'expired' }, expired: { issuer: 'root', dates: 'expired' }, early: { issuer: 'root', dates: 'early' },
  'other-host': { issuer: 'root', host: 'other.test' },
  // A certificate as the baseline makes it for the gateway: self-signed, with `CA:TRUE`.
  gateway: { authority: true }, member: { authority: true }, 'gateway-expired': { authority: true, dates: 'expired' },
  'old-root': { authority: true, dates: 'expired' }, 'under-old-root': { issuer: 'old-root' }, 'renewed-root': { authority: true, common: 'old-root', keyOf: 'old-root' }, 'early-root': { authority: true, dates: 'early', common: 'old-root', keyOf: 'old-root' },
  'old-middle': { authority: true, issuer: 'root', dates: 'expired' }, 'under-old-middle': { issuer: 'old-middle' }, 'renewed-middle': { authority: true, issuer: 'root', common: 'old-middle', keyOf: 'old-middle' }, 'expired-under-old-middle': { issuer: 'old-middle', dates: 'expired' },
  'no-authority': { issuer: 'root' }, 'under-no-authority': { issuer: 'no-authority' }, 'under-self': { issuer: 'self' }, 'expired-under-no-authority': { issuer: 'no-authority', dates: 'expired' },
  'no-constraints': { issuer: 'root', extensions: ['keyUsage=keyCertSign'] }, 'under-no-constraints': { issuer: 'no-constraints' }, 'no-constraints-root': { extensions: ['keyUsage=keyCertSign'] }, 'under-no-constraints-root': { issuer: 'no-constraints-root' },
  'no-sign': { issuer: 'root', extensions: ['basicConstraints=critical,CA:TRUE', 'keyUsage=digitalSignature'] }, 'under-no-sign': { issuer: 'no-sign' },
  'short-root': { extensions: ['basicConstraints=critical,CA:TRUE,pathlen:0'] }, 'under-short-root': { authority: true, issuer: 'short-root' }, 'too-deep': { issuer: 'under-short-root' }, 'under-short': { issuer: 'short-root' },
  // The same name as `root`, and another key.
  'other-root': { authority: true, common: 'root' }, 'no-ids': { issuer: 'root', noIds: true }, 'no-ids-root': { authority: true, noIds: true, common: 'root' },
  client: { issuer: 'root', extensions: ['subjectAltName=DNS:localhost', 'extendedKeyUsage=clientAuth'] }, 'both-uses': { issuer: 'root', extensions: ['subjectAltName=DNS:localhost', 'extendedKeyUsage=clientAuth,serverAuth'] }, 'any-use': { issuer: 'root', extensions: ['subjectAltName=DNS:localhost', 'extendedKeyUsage=anyExtendedKeyUsage'] },
  'no-tls-use': { issuer: 'root', extensions: ['subjectAltName=DNS:localhost', 'keyUsage=nonRepudiation'] }, 'client-middle': { issuer: 'root', extensions: ['basicConstraints=critical,CA:TRUE', 'extendedKeyUsage=clientAuth'] }, 'under-client-middle': { issuer: 'client-middle' },
  'only-common-name': { issuer: 'root', common: 'localhost', extensions: [] }, 'only-address': { issuer: 'root', common: 'localhost', extensions: ['subjectAltName=IP:127.0.0.1'] }, 'other-common-name': { issuer: 'root', common: 'localhost', extensions: ['subjectAltName=DNS:other.test'] }, 'no-name': { issuer: 'root', extensions: ['subjectAltName=IP:127.0.0.1'], common: 'x' },
  'rsa-root': { authority: true, ...RSA(2048) }, 'under-rsa-root': { issuer: 'rsa-root', ...RSA(2048) }, 'sha1': { issuer: 'rsa-root', digest: 'sha1' }, 'sha1-root': { authority: true, digest: 'sha1', ...RSA(2048) }, 'under-sha1-root': { issuer: 'sha1-root' }, 'weak-root': { authority: true, ...RSA(1024) }, 'under-weak-root': { issuer: 'weak-root' }, 'expired-sha1': { issuer: 'rsa-root', digest: 'sha1', dates: 'expired' },
  'sha384': { issuer: 'rsa-root', digest: 'sha384' },
  // A certificate of a server that is also an authority.
  'authority-server': { issuer: 'root', extensions: [AUTHORITY, NAME] }, 'authority-server-with-usage': { issuer: 'root', extensions: [AUTHORITY, NAME, 'keyUsage=digitalSignature,keyCertSign'] }, 'authority-server-only-signs': { issuer: 'root', extensions: [AUTHORITY, NAME, 'keyUsage=keyCertSign'] },
  ...Object.fromEntries(EXTRAS_OF_ALL.flatMap(([name, more]) => [[`leaf-${name}`, { issuer: 'root', more }], [`middle-${name}`, { authority: true, issuer: 'root', more }], [`under-middle-${name}`, { issuer: `middle-${name}` }], [`root-${name}`, { authority: true, more }], [`under-root-${name}`, { issuer: `root-${name}` }], [`bare-${name}`, { extensions: more }], [`under-bare-${name}`, { issuer: `bare-${name}` }]])),
  ...Object.fromEntries(LIMITS_OF_NAMES.flatMap(([name, [limits, names = 'DNS:localhost', subject = '/CN=x', sections = '', raw = `nameConstraints=${limits}`]]) => [[`limit-${name}`, { authority: true, issuer: 'root', more: [raw], sections }], [`under-limit-${name}`, { issuer: `limit-${name}`, extensions: [`subjectAltName=${names}`], subject }]])),
  'limit-root': { authority: true, more: ['nameConstraints=permitted;DNS:corp.test'] }, 'under-limit-root': { issuer: 'limit-root' }, 'middle-of-limit-root': { authority: true, issuer: 'limit-root' }, 'deep-in-limit-root': { issuer: 'middle-of-limit-root' },
  ...Object.fromEntries(Array.from({ length: 7 }, (_, index) => [`step-${index}`, { authority: true, issuer: index ? `step-${index - 1}` : 'root' }])), ...Object.fromEntries([5, 6].map((index) => [`after-${index}`, { issuer: `step-${index}` }])),
  // Version 1 has no extensions.
  'version-1-root': { isVersion1: true }, 'under-version-1-root': { issuer: 'version-1-root' }, 'version-1': { isVersion1: true, common: 'localhost', issuer: 'root' }, 'version-1-middle': { isVersion1: true, issuer: 'root' }, 'under-version-1-middle': { issuer: 'version-1-middle' },
  // Two texts for one name.
  'spaced-root': { authority: true, subject: '/O=My  Corp /CN=A Root', noIds: true }, 'spaced': { authority: true, subject: '/O=my corp/CN=a root', keyOf: 'spaced-root', mask: 'nombstr', noIds: true }, 'under-spaced': { issuer: 'spaced', noIds: true }, 'other-order': { authority: true, subject: '/CN=a root/O=my corp', keyOf: 'spaced-root', noIds: true },
  // The key ID, the serial number, and the name of the issuer.
  'under-serial': { issuer: 'root', ids: ['subjectKeyIdentifier=hash', 'authorityKeyIdentifier=keyid:always,issuer:always'] }, 'root-again': { authority: true, common: 'root', keyOf: 'root' },
  // The same name, and another kind of key.
  'rsa-of-root': { authority: true, common: 'root', noIds: true, ...RSA(2048) },
  'weak-server': { issuer: 'root', ...RSA(1024) }, 'weak-server-expired': { issuer: 'root', dates: 'expired', ...RSA(1024) }, 'weak-self': RSA(1024), 'weak-client': { issuer: 'root', extensions: [NAME, 'extendedKeyUsage=clientAuth'], ...RSA(1024) }, 'weak-sha1': { issuer: 'rsa-root', digest: 'sha1', ...RSA(1024) }, 'weak-curve-root': { authority: true, ...EC('prime192v1') }, 'under-weak-curve-root': { issuer: 'weak-curve-root' }, 'rsa-1962': { issuer: 'root', ...RSA(1962) }, 'rsa-1963': { issuer: 'root', ...RSA(1963) }, 'rsa-2047-root': { authority: true, ...RSA(2047) }, 'under-rsa-2047-root': { issuer: 'rsa-2047-root' }, 'rsa-2041-root': { authority: true, ...RSA(2041) }, 'under-rsa-2041-root': { issuer: 'rsa-2041-root' },
  'next-usage': { issuer: 'root', more: ['keyUsage=digitalSignature', '2.5.29.77=DER:03020780'] }, ...Object.fromEntries([['proxy', 'root'], ['proxy-of-good', 'good']].map(([name, issuer]) => [name, { issuer, subject: `/CN=${issuer}/CN=localhost`, extensions: ['proxyCertInfo=critical,language:id-ppl-anyLanguage'] }])),
  'p384-root': { authority: true, ...EC('secp384r1') }, 'p384-sha256': { issuer: 'p384-root' }, 'p384-sha384': { issuer: 'p384-root', digest: 'sha384', ...EC('secp384r1') }, 'p256-sha384': { issuer: 'root', digest: 'sha384' }, 'ed25519-root': { authority: true, key: ['ed25519'] }, 'under-ed25519-root': { issuer: 'ed25519-root', key: ['ed25519'] }, 'pss-root': { authority: true, key: ['RSA-PSS', 'rsa_keygen_bits:2048'] }, 'under-pss-root': { issuer: 'pss-root', key: ['RSA-PSS', 'rsa_keygen_bits:2048'] },
  'pss-256-root': { authority: true, key: ['RSA-PSS', 'rsa_keygen_bits:2048', 'rsa_pss_keygen_md:sha256', 'rsa_pss_keygen_mgf1_md:sha256', 'rsa_pss_keygen_saltlen:32'] }, 'under-pss-256-root': { issuer: 'pss-256-root', key: ['RSA-PSS', 'rsa_keygen_bits:2048', 'rsa_pss_keygen_md:sha256', 'rsa_pss_keygen_mgf1_md:sha256', 'rsa_pss_keygen_saltlen:32'] }, 'rsa-server': { issuer: 'rsa-root', digest: 'sha512', ...RSA(2048) },
  // Good for Node.js, and not possible with ring.
  ...Object.fromEntries(['sha224', 'sha512', 'sha3-256'].map((digest) => [`p256-${digest}`, { issuer: 'root', digest }])), 'p384-sha512': { issuer: 'p384-root', digest: 'sha512' }, ...Object.fromEntries(['sha224', 'sha3-256'].map((digest) => [`rsa-${digest}`, { issuer: 'rsa-root', digest }])),
  ...Object.fromEntries([['p521', EC('secp521r1')], ['p224', EC('secp224r1')], ['ed448', { key: ['ed448'] }], ['rsa-2000', RSA(2000)]].flatMap(([name, key]) => [[`${name}-root`, { authority: true, ...key }], [`under-${name}-root`, { issuer: `${name}-root` }]])),
};
for (const [name, options] of Object.entries(CERTIFICATES)) certificate(name, options);
// Another signature: the last byte is different. One has the same extension two times.
for (const [name, from] of [['changed', 'good'], ['changed-expired', 'expired'], ['changed-middle', 'middle'], ['doubled', 'next-usage']]) {
  const [start, text, end] = readFileSync(file(`${from}.crt`), 'latin1').split(/(?<=BEGIN CERTIFICATE-----)|(?=-----END)/);
  const data = Buffer.from(text, 'base64');
  if (name === 'doubled') data[data.indexOf(Buffer.from([0x55, 0x1d, 77])) + 2] = 15;
  else data[data.length - 1] ^= 1;
  writeFileSync(file(`${name}.crt`), `${start}\n${data.toString('base64').replace(/.{64}/g, '$&\n')}\n${end}`);
  copyFileSync(file(`${from}.key`), file(`${name}.key`));
}
const NAMES = [...Object.keys(CERTIFICATES), 'changed', 'changed-expired', 'changed-middle', 'doubled'];
const base64 = (name) => readFileSync(file(name), 'latin1').replace(/-----[A-Z ]+-----|\s/g, '');
const certificates = Object.fromEntries(NAMES.map((name) => [name, { cert: base64(`${name}.crt`), key: base64(`${name}.key`) }]));
// `[chain of the server, trusted certificates, result]`
const CHECKS = [[['good'], ['root']], [['good'], []], [['good', 'root'], []], [['good', 'root'], ['root']], [['deep', 'middle'], ['root']], [['deep', 'middle'], []], [['deep', 'middle', 'root'], []], [['deep'], ['root']], [['deep', 'root', 'middle'], []], [['deep', 'good', 'middle'], ['root']],
  [['self'], []], [['self-expired'], []], [['expired'], ['root']], [['expired'], []], [['early'], ['root']], [['early'], []], [['other-host'], ['root']], [['other-host'], []], [['gateway'], []], [['good', 'self'], ['root']], [['good', 'self'], []],
  [['under-old-root'], ['old-root']], [['under-old-root', 'old-root'], ['old-root']], [['under-old-root'], ['old-root', 'renewed-root']], [['under-old-root'], ['early-root', 'old-root']], [['under-old-root', 'old-root'], ['renewed-root']], [['under-old-root', 'old-root'], []], [['under-old-root', 'old-root', 'renewed-root'], []],
  [['deep', 'middle'], ['middle']], [['deep'], ['middle']], [['deep', 'middle', 'root'], ['middle']], [['deep'], ['middle', 'root']], [['good'], ['good']], [['good'], ['good', 'root']], [['gateway'], ['gateway']], [['self'], ['self']], [['self-expired'], ['self-expired']], [['gateway-expired'], ['gateway-expired']], [['gateway'], ['member']],
  [['under-old-middle', 'old-middle'], []], [['under-old-middle', 'old-middle'], ['root']], [['under-old-middle', 'old-middle', 'renewed-middle'], ['root']], [['under-old-middle', 'old-middle'], ['old-middle']], [['under-old-middle', 'old-middle'], ['renewed-middle', 'root']], [['expired-under-old-middle', 'old-middle'], []],
  [['under-no-authority', 'no-authority'], ['root']], [['under-no-authority', 'no-authority'], []], [['under-no-authority'], []], [['under-self', 'self'], []], [['under-self'], ['self']], [['expired-under-no-authority', 'no-authority'], ['root']],
  [['under-no-constraints', 'no-constraints'], ['root']], [['under-no-constraints', 'no-constraints'], []], [['under-no-constraints-root'], ['no-constraints-root']], [['under-no-sign', 'no-sign'], ['root']], [['too-deep', 'under-short-root'], ['short-root']], [['too-deep', 'under-short-root', 'short-root'], []], [['under-short'], ['short-root']],
  [['good'], ['other-root']], [['good'], ['other-root', 'root']], [['no-ids'], ['root']], [['no-ids'], ['other-root']], [['no-ids'], ['other-root', 'root']], [['good'], ['no-ids-root']], [['good', 'other-root'], []], [['no-ids', 'other-root'], []],
  [['client'], ['root']], [['client'], []], [['both-uses'], ['root']], [['any-use'], ['root']], [['no-tls-use'], ['root']], [['under-client-middle', 'client-middle'], ['root']], [['only-common-name'], ['root']], [['only-address'], ['root']], [['other-common-name'], ['root']], [['no-name'], ['root']],
  [['changed'], ['root']], [['changed'], []], [['changed-expired'], ['root']], [['deep', 'changed-middle'], ['root']], [['deep', 'changed-middle'], []], [['deep', 'changed-middle'], ['middle', 'root']], [['deep', 'middle', 'gateway'], ['gateway']],
  [['under-rsa-root'], ['rsa-root']], [['sha384'], ['rsa-root']], [['sha1'], ['rsa-root']], [['sha1'], []], [['under-sha1-root'], ['sha1-root']], [['under-sha1-root', 'sha1-root'], []], [['under-weak-root'], ['weak-root']], [['under-weak-root', 'weak-root'], []], [['expired-sha1'], ['rsa-root']],
  ...['authority-server', 'authority-server-with-usage', 'authority-server-only-signs', 'p256-sha384', 'version-1', 'under-serial', 'weak-server', 'weak-server-expired', 'rsa-1962', 'rsa-1963'].flatMap((name) => [[[name], ['root']], [[name], []]]),
  ...EXTRAS_OF_ALL.flatMap(([name]) => [[[`leaf-${name}`], ['root']], [[`leaf-${name}`], []], [[`under-middle-${name}`, `middle-${name}`], ['root']], [[`under-root-${name}`], [`root-${name}`]], [[`under-root-${name}`, `root-${name}`], []], [[`under-bare-${name}`], [`bare-${name}`]]]),
  ...LIMITS_OF_NAMES.map(([name]) => [[`under-limit-${name}`, `limit-${name}`], ['root']]), [['under-limit-root'], ['limit-root']], [['deep-in-limit-root', 'middle-of-limit-root'], ['limit-root']],
  ...[5, 6].map((index) => [[`after-${index}`, ...Array.from({ length: index + 1 }, (_, step) => `step-${index - step}`)], ['root']]), [['under-version-1-root'], ['version-1-root']], [['under-version-1-middle', 'version-1-middle'], ['root']],
  [['under-spaced'], ['spaced-root']], [['under-spaced'], ['spaced']], [['under-spaced'], ['other-order']], [['under-serial'], ['root-again']], [['under-serial', 'root-again'], ['root']], [['good'], ['root-again']], [['good'], ['rsa-of-root']], [['good'], ['rsa-of-root', 'root']], [['no-ids'], ['rsa-of-root']], [['weak-self'], []], [['weak-client'], ['root']], [['weak-sha1'], ['rsa-root']], [['under-weak-curve-root'], ['weak-curve-root']], [['doubled'], ['root']], [['next-usage'], ['root']], [['proxy'], ['root']], [['proxy-of-good', 'good'], ['root']], [['weak-self'], ['weak-self']],
  [['under-rsa-2047-root'], ['rsa-2047-root']], [['under-rsa-2047-root', 'rsa-2047-root'], []], [['under-rsa-2041-root'], ['rsa-2041-root']], [['p384-sha256'], ['p384-root']], [['p384-sha384'], ['p384-root']], [['under-ed25519-root'], ['ed25519-root']], [['under-pss-root'], ['pss-root']], [['under-pss-256-root'], ['pss-256-root']], [['rsa-server'], ['rsa-root']],
  [['p256-sha224'], ['root']], [['p256-sha512'], ['root']], [['p384-sha512'], ['p384-root']], [['rsa-sha224'], ['rsa-root']], [['under-rsa-2000-root'], ['rsa-2000-root']], [['p256-sha3-256'], ['root']], [['rsa-sha3-256'], ['rsa-root']], ...['p521', 'p224', 'ed448'].flatMap((name) => [[[`under-${name}-root`], [`${name}-root`]], [[`under-${name}-root`, `${name}-root`], []]])];
// The rows where the port has another result, `EPROTO` when it is not here, and the entry of `allowed-differences.md` for it.
const [NO_FAULT, UNKNOWN] = [{ status: 200, etag: '', body: 'ok' }, { code: 'EPROTO', message: 'EPROTO' }];
const PORT = [
  [/^authority-server(-with-usage)? < root$/, 'D-46, webpki: a server certificate with CA:TRUE that is not itself trusted'], [/^version-1 < root$/, 'D-46, webpki: version 1 below the root'],
  [/^under-limit-directory /, 'D-46, webpki: a constraint for a directory name'], [/^under-limit-another-kind /, 'D-46, webpki: an odd other name below constraints'], [/^under-limit-depth /, 'D-46 (d): both refuse'], [/^under-limit-(mail|uri) /, 'D-46, group 2: a mailbox or URI name against a constraint'],
  [/^under-limit-mail-in-subject /, 'D-46, group 2: a mailbox or URI name against a constraint', NO_FAULT],
  [/^under-spaced < spaced-root$/, 'D-46, webpki: names that are equal only without case, spaces, or string type', { code: 'UNABLE_TO_VERIFY_LEAF_SIGNATURE', message: 'unable to verify the first certificate' }],
  [/^under-rsa-2000-root < /, 'D-46, webpki: an RSA key of 1,963 to 2,047 bits'], [/^(p256-sha224|p256-sha512|p384-sha512|rsa-sha224|p256-sha3-256|rsa-sha3-256|under-(p521|p224|ed448|pss|pss-256)-root) < ./, 'D-41 (3)'],
  [/^(weak-server|rsa-1962) < root$|^weak-self < weak-self$/, 'T-05 (b): a weak server key', NO_FAULT], [/^weak-self < $/, 'T-05 (b): a weak server key', { code: 'DEPTH_ZERO_SELF_SIGNED_CERT', message: 'self-signed certificate' }], [/^under-weak-curve-root /, 'D-46 (d): both refuse'],
  [/^leaf-proxy < $/, 'D-46 (d): both refuse', { code: 'UNABLE_TO_VERIFY_LEAF_SIGNATURE', message: 'unable to verify the first certificate' }], [/^proxy-of-good good < root$/, 'D-46 (d): both refuse', { code: 'INVALID_PURPOSE', message: 'unsuitable certificate purpose' }],
  [/^(leaf-proxy|under-(middle|root)-proxy .*|proxy) < /, 'D-46 (d): both refuse', { code: 'UNSPECIFIED', message: 'proxy certificates not allowed, please set the appropriate flag' }], [/^under-root-proxy < /, 'D-46 (d): both refuse', { code: 'UNSPECIFIED', message: 'proxy certificates not allowed, please set the appropriate flag' }],
  [/^(leaf-old-server < root|under-middle-old-(server|authority) .*)$/, 'no entry: a critical nsCertType'], [/^(leaf|under-middle)-(ms|ns)-gated .*root$/, 'no entry: only msSGC or nsSGC in extendedKeyUsage'], [/^after-6 /, 'no entry: 7 to 98 middle certificates'],
];
const isSame = (one, two) => one.status === two.status && one.code === two.code && one.message === two.message;
// `[..., result in the port, entry]` for a row with another result there.
const checks = [];
for (const [chain, trusted] of CHECKS) {
  const texts = (names) => names.map((name) => readFileSync(file(`${name}.crt`), 'latin1'));
  const server = https.createServer({ key: readFileSync(file(`${chain[0]}.key`)), cert: texts(chain).join(''), ciphers: 'DEFAULT@SECLEVEL=0' }, (request, response) => response.end('ok'));
  const port = await listen(server);
  const outcome = await result({ port, path: '/', servername: 'localhost', headers: { host: 'localhost' }, ca: texts(trusted) }, undefined, https);
  // Node.js adds a hint about its own option after `;`; it differs by version. ASB never shows the names (`tlsReason` of `asb-connector.mjs`).
  const wanted = outcome.code ? { code: outcome.code, message: outcome.message.split(/;|: Host/)[0] } : outcome;
  const [, entry, inPort = UNKNOWN] = PORT.find(([rows]) => rows.test(`${chain.join(' ')} < ${trusted.join(' ')}`)) ?? [];
  if (entry && isSame(inPort, wanted)) throw new Error(`No difference: ${chain}`);
  checks.push(entry ? [chain, trusted, wanted, inPort, entry] : [chain, trusted, wanted]);
  server.close();
}
// Signatures of a handshake: `[certificate, scheme, if it is TLS 1.3, signature of TEXT, if it is good]`.
const PSS = { padding: constants.RSA_PKCS1_PSS_PADDING };
const signatures = [];
for (const [name, digest, options, scheme, old, now] of [['good', 'sha256', {}, 0x0403, true, true], ['good', 'sha384', {}, 0x0503, true, false], ['good', 'sha256', {}, 0x0503, false, false], ['p384-sha384', 'sha384', {}, 0x0503, true, true], ['p384-sha384', 'sha256', {}, 0x0403, true, false], ['under-ed25519-root', null, {}, 0x0807, true, true],
  ['rsa-server', 'sha256', {}, 0x0401, true, false], ['rsa-server', 'sha512', {}, 0x0601, true, false], ['rsa-server', 'sha256', { ...PSS, saltLength: 32 }, 0x0804, true, true], ['rsa-server', 'sha512', { ...PSS, saltLength: 64 }, 0x0806, true, true], ['rsa-server', 'sha256', { ...PSS, saltLength: 32 }, 0x0809, false, false], // A key for RSA-PSS is not in the port (D-41).
  ['under-pss-root', 'sha256', { ...PSS, saltLength: 32 }, 0x0809, false, false], ['under-pss-root', 'sha256', { ...PSS, saltLength: 32 }, 0x0804, false, false], ['leaf-unknown', 'sha256', {}, 0x0403, true, true], ['authority-server', 'sha256', {}, 0x0403, true, true], ['version-1', 'sha256', {}, 0x0403, true, true]]) {
  const signature = sign(digest, Buffer.from(TEXT), { key: readFileSync(file(`${name}.key`)), ...options }).toString('base64');
  signatures.push([name, scheme, false, signature, old], [name, scheme, true, signature, now]);
}
// `key.pem` and `cert.pem` of the gateway: `[name, text of cert.pem, if the listener starts]`.
const pems = Object.entries({ good: ['good'], two: ['good', 'middle'], 'junk after': ['good', 'junk'], 'junk before': ['junk', 'good'], 'cut after': ['good', 'cut'], 'bad base64 after': ['good', 'base64'], 'text after': ['good', 'text'], 'a key after': ['good', 'key'], empty: [], 'only text': ['text'], 'another certificate': ['middle'] }).map(([name, parts]) => {
  const good = readFileSync(file('good.crt'), 'latin1');
  const texts = { good, middle: readFileSync(file('middle.crt'), 'latin1'), junk: '-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n', cut: good.slice(0, 300), base64: good.replace('MII', '!!!'), text: 'words\n', key: readFileSync(file('good.key'), 'latin1') };
  const text = parts.map((part) => texts[part]).join('');
  let starts = true;
  try { https.createServer({ key: readFileSync(file('good.key')), cert: Buffer.from(text) }); } catch { starts = false; }
  return [name, text, starts];
});
// A server that wants the certificate of the client says so after the handshake of the client: `[certificate of the client, result]`.
const late = [];
for (const name of [null, 'self', 'expired']) {
  const free = net.createServer();
  const port = await listen(free);
  await new Promise((resolve) => free.close(resolve));
  const server = spawn('openssl', ['s_server', '-accept', `127.0.0.1:${port}`, '-tls1_3', '-Verify', '1', '-verify_return_error', '-CAfile', file('root.crt'), '-cert', file('good.crt'), '-key', file('good.key'), '-www'], { stdio: ['pipe', 'pipe', 'ignore'] });
  await new Promise((resolve) => server.stdout.on('data', (text) => { if (String(text).includes('ACCEPT')) resolve(); }));
  const own = name ? { key: readFileSync(file(`${name}.key`)), cert: readFileSync(file(`${name}.crt`)) } : {};
  const { code, message } = await result({ port, path: '/', rejectUnauthorized: false, ...own }, undefined, https);
  late.push([name, { code, message: message.match(/SSL routines:[^:]*:([^:]+):/)?.[1] ?? message }]);
  server.kill();
}
// The protocols (ALPN) that a client names: `[client, protocols]`.
const protocols = [];
for (const client of ['request', 'fetch']) {
  let named = null;
  const server = https.createServer({ key: readFileSync(file('good.key')), cert: readFileSync(file('good.crt')), ALPNCallback: ({ protocols: list }) => { named = list; return list[0]; } }, (request, response) => response.end('ok'));
  const port = await listen(server);
  if (client === 'request') await result({ port, path: '/', rejectUnauthorized: false }, undefined, https);
  else {
    process.env.NODE_TLS_REJECT_UNAUTHORIZED = '0';
    await (await fetch(`https://127.0.0.1:${port}/`)).text();
    delete process.env.NODE_TLS_REJECT_UNAUTHORIZED;
  }
  protocols.push([client, named]);
  server.closeAllConnections();
  server.close();
}
// Files of `NODE_EXTRA_CA_CERTS`, and what a client gets from a server with the certificate `good`: `[name, text, result]`.
const [ROOT, OTHER, JUNK_DER] = [readFileSync(file('root.crt'), 'latin1'), readFileSync(file('other-root.crt'), 'latin1'), '-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n'];
const extraServer = https.createServer({ key: readFileSync(file('good.key')), cert: readFileSync(file('good.crt')) }, (request, response) => response.end('ok'));
const extraPort = await listen(extraServer);
const EXTRA_CLIENT = `require('node:https').get({ host: '127.0.0.1', port: ${extraPort}, servername: 'localhost', headers: { host: 'localhost' }, agent: false }, ({ statusCode }) => { console.log(statusCode); process.exit(); }).on('error', ({ code }) => console.log(code))`;
const extras = [];
for (const [name, text] of Object.entries({ root: ROOT, 'another root': OTHER, two: OTHER + ROOT, 'other text': `# words\n\n${ROOT}more\n`, 'bad base64 first': OTHER.replace('MII', '!!!') + ROOT, 'bad base64 last': ROOT + OTHER.replace('MII', '!!!'), 'no certificate first': JUNK_DER + ROOT, 'no certificate last': ROOT + JUNK_DER,
  'cut last': ROOT + OTHER.slice(0, 300), 'a key first': readFileSync(file('root.key'), 'latin1') + ROOT, 'old label': ROOT.replaceAll('CERTIFICATE', 'X509 CERTIFICATE'), 'trusted label': ROOT.replaceAll('CERTIFICATE', 'TRUSTED CERTIFICATE'), empty: '', 'windows lines': ROOT.replaceAll('\n', '\r\n'), 'the certificate of the server': readFileSync(file('good.crt'), 'latin1'), missing: null })) {
  if (text !== null) writeFileSync(file('extra.pem'), text);
  const { stdout } = await promisify(execFile)(process.execPath, ['-e', EXTRA_CLIENT], { env: { NODE_EXTRA_CA_CERTS: file(text === null ? 'missing.pem' : 'extra.pem') } });
  extras.push([name, text, stdout.trim()]);
}
extraServer.close();
// The names of a certificate: `[host, DNS names, addresses, common names, if they fit]`.
const names = [];
for (const [host, dns, addresses, common] of [
  ...['localhost', 'a.test', 'x.a.test', 'y.x.a.test', 'xn--a.a.test', 'a.test.', '127.0.0.1', '::1'].flatMap((host) => ['localhost', 'LOCALHOST', 'a.test', 'a.test.', '*.a.test', 'x*.a.test', '*x.a.test', 'x*x.a.test', '*.*.a.test', '**.a.test', 'x.*.test', '*.test', '*', 'y.*.a.test', 'xn--*.a.test', 'xn--a.a.test', '.a.test', 'a..test', ' a.test', 'a.test\0', '\xe9.test', '', '.', '127.0.0.1', '::1'].flatMap((name) => [[host, [name], [], ['q']], [host, [], [], [name]]])),
  ['localhost', [], [], ['b', 'localhost']], ['localhost', ['b'], [], ['localhost']], ['localhost', ['b', 'localhost'], [], []], ['localhost', [], ['127.0.0.1'], ['localhost']], ['localhost', [], [], []], ['127.0.0.1', [], ['127.0.0.1'], []], ['127.0.0.1', [], ['127.0.0.2', '127.0.0.1'], []], ['127.0.0.1', ['127.0.0.1'], ['127.0.0.2'], ['127.0.0.1']],
  ['::1', [], ['0:0:0:0:0:0:0:1'], []], ['::1', [], ['127.0.0.1'], []], ['::ffff:127.0.0.1', [], ['127.0.0.1'], []],
]) {
  const altNames = [...dns.map((name) => `DNS:${/[^!#-+\-./0-9A-Za-z*]/.test(name) ? JSON.stringify(name) : name}`), ...addresses.map((address) => `IP Address:${address}`)].join(', ');
  const fault = tls.checkServerIdentity(host, { subject: { CN: common.length < 2 ? common[0] : common }, subjectaltname: altNames || undefined });
  names.push([host, dns, addresses, common, !fault]);
}
// Alerts of the server, and servers with no TLS.
const alerts = [];
for (const [level, number] of [[1, 0], [1, 100], ...Array.from({ length: 256 }, (_, number) => [2, number])]) {
  const server = net.createServer((socket) => { socket.on('error', () => {}); socket.once('data', () => socket.write(Buffer.from([21, 3, 3, 0, 2, level, number]))); });
  const port = await listen(server);
  const { code, message } = await result({ port, path: '/', rejectUnauthorized: false }, undefined, https);
  alerts.push([level, number, code, message.match(/SSL routines:[^:]*:([^:]+):/)?.[1] ?? message]);
  server.close();
}
const plain = [];
for (const [name, steps] of Object.entries({ 'plain http': ['HTTP/1.1 400 Bad Request\r\n\r\n'], 'closed at once': [{ fin: true }], reset: [{ reset: true }] })) {
  const server = net.createServer((socket) => {
    socket.on('error', () => {});
    socket.once('data', () => { for (const step of steps) if (typeof step === 'string') socket.write(step); else if (step.fin) socket.end(); else socket.resetAndDestroy(); });
  });
  const port = await listen(server);
  const { code, message } = await result({ port, path: '/', rejectUnauthorized: false }, undefined, https);
  plain.push([name, steps, { code, message: message.match(/SSL routines:[^:]*:([^:]+):/)?.[1] ?? message }]);
  server.close();
}
// The first bytes of a client on the TLS listener of the gateway: `[name, steps, bytes, ended]`. A `ServerHello` stands for all that follows it.
const gateway = https.createServer({ key: readFileSync(file('gateway.key')), cert: readFileSync(file('gateway.crt')), minVersion: 'TLSv1.3', requestCert: true, rejectUnauthorized: false, keepAliveTimeout: 65_000 }, handle);
await listen(gateway);
const clientHello = (options) => new Promise((resolve) => {
  const server = net.createServer((socket) => socket.once('data', (chunk) => { resolve(chunk.toString('latin1')); socket.destroy(); server.close(); }));
  listen(server).then((port) => tls.connect({ port, host: '127.0.0.1', rejectUnauthorized: false, ...options }).on('error', () => {}));
});
const HELLO = await clientHello({ minVersion: 'TLSv1.3' });
const bytes = (...list) => Buffer.from(list).toString('latin1');
const record = (type, body, version = 0x0301, length = body.length) => bytes(type, version >> 8, version & 255, length >> 8, length & 255) + body;
const HANDSHAKES = {
  'plain http': [head('GET /')], 'plain http with a body': [head('POST /', { 'content-length': 50_000 }, 'x'.repeat(50_000))], 'a line': ['hello there\r\n'], zeros: ['\0'.repeat(50)], '4 zeros': ['\0'.repeat(4)], '5 zeros': ['\0'.repeat(5)], 'a letter': ['x'], 'a letter and fin': ['x', FIN], fin: [FIN], 'plain http in pieces': ['G', 20, 'ET', 20, ' /', 20, ' HTTP'],
  hello: [HELLO], 'hello in pieces': [HELLO.slice(0, 1), 20, HELLO.slice(1, 6), 20, HELLO.slice(6, 70), 20, HELLO.slice(70)], 'hello in two records': [record(22, HELLO.slice(5, 30)) + record(22, HELLO.slice(30))], 'half a hello': [HELLO.slice(0, 100)], 'half a hello and fin': [HELLO.slice(0, 100), FIN],
  'hello for TLS 1.2': [await clientHello({ maxVersion: 'TLSv1.2' })], 'hello for each version': [await clientHello({})], 'an empty record and hello': [record(22, '') + HELLO], 'hello and more in its record': [record(22, `${HELLO.slice(5)}\0`)], 'hello and plain http': [HELLO + head('GET /')], 'hello and an alert': [HELLO + record(21, bytes(2, 40), 0x0303)],
  'a handshake with text': [record(22, 'hello')], 'a handshake with text in pieces': [bytes(22), 20, bytes(3, 1, 0), 20, bytes(5), 20, 'hel', 20, 'lo'], 'an empty hello': [record(22, bytes(1, 0, 0, 0))], 'a short hello': [record(22, bytes(1, 0, 0, 3, 3, 3, 0))], 'a huge hello': [record(22, bytes(1, 255, 255, 255, 3, 3, 0))], 'an SSL 2.0 hello': [bytes(0x80, 0x2e, 1, 3, 3, 0, 0x15, 0, 0, 0, 0x10) + '\0'.repeat(60)], 'half a head': [record(22, bytes(1, 0))], 'half a head of another message': [record(22, bytes(9))],
  ...Object.fromEntries([20, 21, 22, 23, 24, 99, 128].flatMap((type) => [0x0200, 0x0300, 0x0301, 0x0303, 0x0304, 0x0305, 0x0401].flatMap((version) => [[`record ${type} ${version}`, [record(type, bytes(2, 40, 0, 0, 0), version)]], [`long record ${type} ${version}`, [record(type, bytes(2, 40), version, 16_385)]], [`empty record ${type} ${version}`, [record(type, '', version)]]]))),
};
const handshakes = await Promise.all(Object.entries(HANDSHAKES).map(async ([name, steps]) => {
  const { text, ended } = await exchange({ port: gateway.address().port, steps, quietMs: 200 });
  return [name, steps, text.startsWith(bytes(22)) ? 'ServerHello' : Buffer.from(text, 'latin1').toString('hex'), ended];
}));
// The end of a client inside TLS. Of two requests in one packet with that end, Node.js answers one or both, so they are not here.
const ends = await exchangeAll([
  ...Object.keys(HANDLERS).filter((name) => name !== 'hold').flatMap((name) => [[`${name}, fin at once`, [call(name), FIN]], [`${name} with connection close, fin at once`, [call(name, { connection: 'close' }), FIN]], [`${name} with connection close`, [call(name, { connection: 'close' })]],
    [`${name} POST, fin at once`, [call(name, {}, 'x'.repeat(50)), FIN]], [`${name} and garbage`, [`${call(name)}hello\r\n\r\n`]]]),
  ['fin after the request', [call('json'), { until: '\r\n0\r\n\r\n' }, FIN]], ['fin with a slow handler', [call('slow'), 20, FIN]], ['fin in the head', ['GET / HTT', 20, FIN]], ['fin in the body', [call('none', { 'content-length': 10 }, '', 'POST'), 'abc', 20, FIN]], ['fin with no request', [FIN]], ['garbage', ['hello\r\n\r\n']],
  // A reply is complete only after the packet.
  ...pipelines.map((names) => [`packet of ${names.join(', ')}`, packets(names)]),
].map(([name, steps]) => ({ name, steps, quietMs: 200 })), { port: gateway.address().port, isSecure: true });
gateway.closeAllConnections();
gateway.close();
rmSync(directory, { recursive: true });

// --- gunzip with a limit of 100 bytes ---
const zipped = zlib.gzipSync('a'.repeat(100));
const broken = Buffer.from(zipped); broken[broken.length - 6] ^= 1;
const gunzip = Object.entries({ whole: zipped, one: zlib.gzipSync('a'.repeat(99)), 'too long': zlib.gzipSync('a'.repeat(101)), empty: Buffer.alloc(0), cut: zipped.subarray(0, -3), 'cut in the middle': zipped.subarray(0, 14), 'two members': Buffer.concat([zlib.gzipSync('a'), zlib.gzipSync('b')]),
  'two members, too long': Buffer.concat([zipped, zipped]), 'zeros after': Buffer.concat([zipped, Buffer.alloc(8)]), 'junk after': Buffer.concat([zipped, Buffer.from('junk')]), 'a magic byte after': Buffer.concat([zipped, Buffer.from([0x1f])]),
  'no gzip': Buffer.from('plain text'), 'bad checksum': broken, 'empty member': zlib.gzipSync('') }).map(([name, data]) => {
  let text = null;
  try { text = zlib.gunzipSync(data, { maxOutputLength: 100 }).toString('latin1'); } catch {}
  return [name, data.toString('base64'), text];
});

const rows = (list) => `[\n${list.map((row) => JSON.stringify(row)).join(',\n')}\n]`;
// --- The URLs of a client ---
// Rows: `[url, null or [host, port, path]]`, as the agent of `https.request(url)` gets them. ONLY_CLIENT_URLS=1 gives only this table.
const clientUrl = (text) => {
  let got = null;
  const agent = (protocol, defaultPort) => ({ protocol, defaultPort, addRequest: (request, { host, port }) => { got = [host, Number(port), request.path]; } });
  try {
    const url = new URL(text);
    if (url.protocol === 'https:') https.request(url, { agent: agent('https:', 443) });
    else if (url.protocol === 'http:') http.request(url, { agent: agent('http:', 80) });
  } catch {}
  return got;
};
const CLIENT_URLS = ['https://h:0', 'http://h:0/x', 'https://h:443/', 'http://h:443/', 'https://h:65536', 'https://h/x?', 'https://h/?#a', 'https://h/?', 'https://h?', 'https://h/x?a?', 'https://h/x??', 'https://h/#?', 'https://h/C:/..', 'https://h/C|/../x?y', 'https://h/a/C:/../..',
  'https://xn--a.b', 'https://xn--.test/x', 'https://xn--a./', 'https://xn--bcher-kva.test', 'https://XN--A.test:8443/x', 'https://b\u00fccher.test/x', 'https://%78n--a.b/C:/..?', 'https:h/x', 'https:/h/x', 'https:///h/x', 'file:///x', 'file://h/x', 'FILE:/C:/x', 'ftp://h/', 'mailto:x', 'h/x', '//h/x', '/x', '', ' https://h/x ', 'htt\tps://h/x', 'https://[::1]:8/x', 'https://[::1', 'https://127.1/x', 'https://a+b.test', 'https://a-.test', 'https://foo_bar.test.', 'https://u:p@h/x', 'https://h/asb0colon?asb0bar',
  ' https://h:/', ' \t https://h:/x?a ', '\x01https://h:/C:/..\x1f',
  'https://g.io/\nC:/..\t', 'https://xn\t\n--a.io/D:x', 'https://h/C\r:/../x', 'https:/\t//h/x', 'https://x\nn--.\u00fc/x', 'https://h/asb0000\t0000c/C:/..', 'https://%@h/x', 'https://u:%ff@h/x', 'https://%41:%c3%a9@h/x'];
const HOSTS = ['h', 'a.b', 'xn--', 'xn--a', 'XN--', '%78n--', '-', '.', '_', '\u00fc', ':0', ':8', ':443', '@', '[::1]', '127.0.0.1', '1'];
const clientText = () => pick(['https://', 'http://', 'https:', 'HTTPS://', 'https:/']) + words(HOSTS, 3) + pick(['', '/', '?', '#']) + words(PIECES, 5);
// A URL drops each tab and line break.
const withBreaks = (text) => Array.from({ length: 1 + int(3) }).reduce((text) => { const at = int(text.length + 1); return text.slice(0, at) + pick(['\t', '\n', '\r']) + text.slice(at); }, text);
const clientUrls = [...CLIENT_URLS, ...Array.from({ length: count * 5 }, clientText), ...Array.from({ length: count * 5 }, () => withBreaks(clientText())),
  // With `letters` as ONLY_CLIENT_URLS, also each letter that Node.js takes as a name.
  ...(process.env.ONLY_CLIENT_URLS === 'letters' ? Array.from({ length: 0x110000 }, (_, code) => (code > 127 && (code < 0xd800 || code > 0xdfff) ? domainToASCII(String.fromCodePoint(code)) : '')).filter((name) => name.startsWith('xn--')).map((name) => `https://${name}/`) : [])].map((url) => [url, clientUrl(url)]);

if (process.env.ONLY_CLIENT_URLS) process.stdout.write(`{ "clientUrls": ${rows(clientUrls)} }`);
else process.stdout.write(`{\n${Object.entries({ urls, clientUrls, messages, reasons: Object.entries(http.STATUS_CODES).filter(([status]) => status >= 200), exchanges, replies, heads, requests, refused, networks, noFiles, fetches, packed, checks, signatures, pems, late, protocols, extras, names, alerts, plain, handshakes, ends, gunzip }).map(([name, list]) => `"${name}": ${rows(list)}`).join(',\n')},\n"certificates": ${JSON.stringify(certificates, null, 1)}\n}\n`);
