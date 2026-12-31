import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import { once } from "node:events";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { resolve } from "node:path";
import { createInterface } from "node:readline";
import { text } from "node:stream/consumers";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { Client, Conflict, NotCommitted, OutcomeUnknown } from "atticdb";

const token = "token-a-0123456789abcdefghijklmnopqrstuv";
const turns = [{role: "user", content: "orchid watering"}];

async function listen(t, handler) {
  const server = createServer(handler).listen(0, "127.0.0.1");
  await once(server, "listening");
  t.after(() => server.close());
  return `http://127.0.0.1:${server.address().port}`;
}

async function store(t) {
  const root = fileURLToPath(new URL("../../target/s/", import.meta.url));
  mkdirSync(root, {recursive: true});
  const dir = mkdtempSync(root + "js");
  writeFileSync(dir + "/config.json", JSON.stringify({tenants: [{name: "a", token}]}), {mode: 0o600});
  const binary = process.env.ATTICDB_BIN ? resolve(process.env.ATTICDB_BIN) : "atticdb";
  const server = spawn(binary, ["serve", "--config", "config.json", "--data-dir", "data",
    "--listen", "127.0.0.1:0"], {
    cwd: dir, timeout: 20000,
    env: {...process.env, HOME: dir, ATTICDB_HOME: dir, ATTICDB_NO_UPDATE_CHECK: "1"},
  });
  t.after(async () => {
    if (server.kill()) await once(server, "exit");
    rmSync(dir, {recursive: true, force: true});
  });
  for await (const line of createInterface({input: server.stderr})) {
    if (line.startsWith("atticdb: serving ")) return "http://" + line.match(/tcp=(\S+)/)[1];
  }
  throw new Error("atticdb serve exited before startup");
}

test("notes, paged reads, conditional facts and a lost write reply", {timeout: 15000}, async t => {
  const url = await store(t);
  const db = new Client(url, token);
  await db.append("a", "s", [{...turns[0], meta: {commit_time_ns: 42}}, {role: "assistant", content: "x".repeat(80000)}]);
  const hit = (await db.search("orchid", {kind: "turn"})).hits[0];
  assert.equal(hit.content, "orchid watering");
  const raw = await (await fetch(url + "/v1/search?q=orchid", {headers: {authorization: "Bearer " + token}})).text();
  assert.equal(hit.commit_time_ns, raw.match(/"commit_time_ns":(\d{16,})/)[1]);
  assert.equal(hit.meta.commit_time_ns, 42);
  await assert.rejects(db.append("a", "s", [{role: "user", content: "\ud800"}]), NotCommitted);
  const page = await db.window("a", "s", {sinceSeq: 1, maxBytes: 64});
  assert.equal(page.next, 2);
  await assert.rejects(db.window("a", "s", {sinceSeq: page.next, maxBytes: 64}), /maxBytes/);
  assert.equal((await db.window("a", "s", {sinceSeq: page.next})).turns[0].content.length, 80000);
  const backup = await db.export({maxBytes: 65536});
  assert.ok(backup.next.offset > 0);
  const tail = await db.export({after: backup.next});
  assert.equal(tail.chunks[0].offset, backup.next.offset);
  assert.equal(tail.next, null);
  const escaped = '"'.repeat(3500000) + '{"commit_time_ns":7}';
  await db.append("a", "big", [{role: "user", content: escaped}]);
  await assert.rejects(db.window("a", "big", {sinceSeq: 1}), /maxBytes/);
  await assert.rejects(db.window("a", "big", {last: 1}), /maxBytes/);
  const large = await db.window("a", "big", {last: 1, maxBytes: 4 << 20});
  assert.ok(large.turns[0].content === escaped);

  const key = "plants/a b+é";
  const fact = await db.factPut(key, "weekly", {ifLsn: 0});
  await assert.rejects(db.factPut(key, "daily", {ifLsn: 0}), Conflict);
  assert.equal((await db.factGet(key)).content, "weekly");
  assert.equal((await db.factList("plants/")).facts[0].lsn, fact.lsn);
  await db.factDelete(key, {ifLsn: fact.lsn});
  assert.equal(await db.factGet(key), null);

  // Drop the receipt only after a real commit. Throttle the retry to force a resume.
  let saved;
  const proxy = await listen(t, async (req, res) => {
    const body = await text(req);
    if (saved) return res.writeHead(429, {"Retry-After": "60"}).end("Busy");
    saved = await (await fetch(url + req.url, {
      method: "POST", body, headers: {authorization: req.headers.authorization},
    })).json();
    res.destroy();
  });
  const flaky = new Client(proxy, token, 4);
  const resume = await flaky.append("a", "lost", turns).catch(error => error);
  assert.ok(resume instanceof OutcomeUnknown);
  const retry = await db.append("a", "lost", turns, {resume});
  assert.ok(retry.deduplicated);
  assert.equal(retry.txn, saved.txn);
  assert.equal((await db.window("a", "lost", {last: 10})).turns.length, 1);
});

test("HTTP replies preserve write outcomes and respect Retry-After", {timeout: 15000}, async t => {
  assert.throws(() => new Client("http://127.0.0.1.example.org", token));
  assert.throws(() => new Client("https://example.org/v1", token), /path/);
  // Bun caches proxy settings. Isolate them from the rest of the suite.
  const proxy = spawnSync(process.execPath, ["--input-type=module", "-e", `
    import assert from "node:assert/strict";
    import { Client } from "atticdb";
    const url = "http://127.0.0.1:1";
    assert.throws(() => new Client(url, "fixture"), /NO_PROXY/);
    process.env.no_proxy = "127.0.0.1";
    const db = new Client(url, "fixture");
    delete process.env.no_proxy;
    delete process.env.HTTP_PROXY;
    await assert.rejects(db.search("orchid"), /NO_PROXY/);
  `], {
    cwd: fileURLToPath(new URL(".", import.meta.url)), timeout: 5000, encoding: "utf8",
    env: {...process.env, NODE_USE_ENV_PROXY: "1", HTTP_PROXY: "http://127.0.0.1:1", NO_PROXY: "", no_proxy: ""},
  });
  assert.equal(proxy.status, 0, proxy.stderr);
  const stopped = createServer().listen(0, "127.0.0.1");
  await once(stopped, "listening");
  const offline = new Client(`http://127.0.0.1:${stopped.address().port}`, token, 2.3);
  await new Promise(resolve => stopped.close(resolve));
  await assert.rejects(offline.append("a", "s", turns),
    e => e instanceof NotCommitted && /ECONNREFUSED|ConnectionRefused/.test(e.message));
  const cases = JSON.parse(readFileSync(new URL("../replies.json", import.meta.url)));
  for (const {name, replies, error, read, message} of cases) {
    const calls = [];
    const url = await listen(t, async (req, res) => {
      const row = replies[Math.min(calls.length, replies.length - 1)];
      calls.push({time: performance.now(), body: await text(req)});
      if (row.retry_after != null) res.setHeader("Retry-After", row.retry_after);
      res.writeHead(row.status).end(typeof row.body === "string" ? row.body : JSON.stringify(row.body));
    });
    const db = new Client(url, token, 4);
    const call = read ? db.search("hello") : db.append("a", "s", turns);
    if (error) {
      await assert.rejects(call, e => e.constructor.name === error && e.message.includes(message ?? "") &&
        e.idemKey === JSON.parse(calls[0].body).idem_key, name);
    } else if (read) {
      assert.deepEqual(await call, replies.at(-1).body, name);
    } else {
      assert.deepEqual((await call).seqs, [1], name);
    }
    assert.equal(calls.length, replies.length, name);
    assert.ok(calls.every(c => c.body === calls[0].body), name);
    if (replies[0].retry_after && calls.length > 1)
      assert.ok(calls[1].time - calls[0].time >= replies[0].retry_after * 1000 - 10, name);
  }
});
