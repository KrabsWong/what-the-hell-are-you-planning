import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { fileURLToPath } from "node:url";

import { handleRequest } from "../src/index.ts";
import type {
  D1DatabaseLike,
  D1PreparedStatementLike,
  Env,
  R2BucketLike,
  R2ObjectLike,
  R2PutOptionsLike,
} from "../src/types.ts";

const __dirname = dirname(fileURLToPath(import.meta.url));
const SCHEMA_SQL = readFileSync(
  join(__dirname, "../migrations/0001_initial.sql"),
  "utf8",
);

function translateD1Bindings(
  sql: string,
  params: unknown[],
): { sql: string; params: Array<string | number | null> } {
  const reordered: Array<string | number | null> = [];
  let autoIndex = 0;
  let inSingleQuote = false;
  let out = "";
  for (let i = 0; i < sql.length; i++) {
    const ch = sql[i];
    if (ch === "'") {
      inSingleQuote = !inSingleQuote;
      out += ch;
      continue;
    }
    if (!inSingleQuote && ch === "?") {
      let j = i + 1;
      while (j < sql.length && sql[j] >= "0" && sql[j] <= "9") {
        j++;
      }
      if (j > i + 1) {
        const idx = Number(sql.slice(i + 1, j)) - 1;
        reordered.push((params[idx] ?? null) as string | number | null);
        out += "?";
        i = j - 1;
        continue;
      }
      reordered.push((params[autoIndex++] ?? null) as string | number | null);
    }
    out += ch;
  }
  return { sql: out, params: reordered };
}

class SqliteD1Stmt implements D1PreparedStatementLike {
  #db: DatabaseSync;
  #sql: string;
  #params: unknown[];

  constructor(db: DatabaseSync, sql: string, params: unknown[] = []) {
    this.#db = db;
    this.#sql = sql;
    this.#params = params;
  }

  get sql(): string {
    return this.#sql;
  }

  bind(...values: unknown[]): D1PreparedStatementLike {
    return new SqliteD1Stmt(this.#db, this.#sql, values);
  }

  async first<T = Record<string, unknown>>(): Promise<T | null> {
    const compiled = translateD1Bindings(this.#sql, this.#params);
    const stmt = this.#db.prepare(compiled.sql);
    const row = stmt.get(...compiled.params);
    return (row as T | undefined) ?? null;
  }

  async all<T = Record<string, unknown>>(): Promise<{ results: T[] }> {
    const compiled = translateD1Bindings(this.#sql, this.#params);
    const stmt = this.#db.prepare(compiled.sql);
    const rows = stmt.all(...compiled.params);
    return { results: rows as T[] };
  }

  async run(): Promise<{ success: boolean }> {
    const compiled = translateD1Bindings(this.#sql, this.#params);
    const stmt = this.#db.prepare(compiled.sql);
    stmt.run(...compiled.params);
    return { success: true };
  }
}

class SqliteD1Mock implements D1DatabaseLike {
  #db: DatabaseSync;

  constructor() {
    this.#db = new DatabaseSync(":memory:");
    this.#db.exec(SCHEMA_SQL);
  }

  prepare(query: string): D1PreparedStatementLike {
    return new SqliteD1Stmt(this.#db, query);
  }

  async batch<T = Record<string, unknown>>(
    statements: D1PreparedStatementLike[],
  ): Promise<Array<{ results: T[]; success: boolean }>> {
    const out: Array<{ results: T[]; success: boolean }> = [];
    this.#db.exec("BEGIN");
    try {
      for (const stmt of statements) {
        if (stmt instanceof SqliteD1Stmt) {
          if (/^\s*SELECT\b|\bRETURNING\b/i.test(stmt.sql)) {
            const { results } = await stmt.all<T>();
            out.push({ results, success: true });
          } else {
            await stmt.run();
            out.push({ results: [], success: true });
          }
        }
      }
      this.#db.exec("COMMIT");
    } catch (error) {
      this.#db.exec("ROLLBACK");
      throw error;
    }
    return out;
  }
}

class MemoryR2Mock implements R2BucketLike {
  #objects = new Map<
    string,
    { bytes: Uint8Array; contentType?: string; etag: string }
  >();

  async get(key: string): Promise<R2ObjectLike | null> {
    const entry = this.#objects.get(key);
    if (!entry) return null;
    const bytes = entry.bytes;
    return {
      size: bytes.byteLength,
      httpEtag: entry.etag,
      httpMetadata: entry.contentType
        ? { contentType: entry.contentType }
        : undefined,
      body: new ReadableStream({
        start(controller) {
          controller.enqueue(bytes);
          controller.close();
        },
      }),
    };
  }

  async head(key: string): Promise<R2ObjectLike | null> {
    const entry = this.#objects.get(key);
    if (!entry) return null;
    return {
      size: entry.bytes.byteLength,
      httpEtag: entry.etag,
      httpMetadata: entry.contentType
        ? { contentType: entry.contentType }
        : undefined,
      body: null,
    };
  }

  async put(
    key: string,
    value: ArrayBuffer | ArrayBufferView | ReadableStream | string | null,
    options?: R2PutOptionsLike,
  ): Promise<R2ObjectLike | null> {
    let bytes: Uint8Array;
    if (value instanceof ArrayBuffer) {
      bytes = new Uint8Array(value);
    } else if (ArrayBuffer.isView(value)) {
      bytes = new Uint8Array(value.buffer, value.byteOffset, value.byteLength);
    } else if (typeof value === "string") {
      bytes = new TextEncoder().encode(value);
    } else {
      bytes = new Uint8Array(0);
    }
    const etag = `"${createHash("md5").update(bytes).digest("hex")}"`;
    this.#objects.set(key, {
      bytes,
      contentType: options?.httpMetadata?.contentType,
      etag,
    });
    return this.head(key);
  }
}

function createTestEnv(): Env {
  return {
    DB: new SqliteD1Mock(),
    ATTACHMENTS: new MemoryR2Mock(),
    API_TOKEN: "test-secret-token",
  };
}

function authedRequest(
  path: string,
  init: RequestInit = {},
  token = "test-secret-token",
): Request {
  const headers = new Headers(init.headers);
  headers.set("Authorization", `Bearer ${token}`);
  return new Request(`https://sync.example.com${path}`, {
    ...init,
    headers,
  });
}

test("health is unauthenticated and protected routes require Bearer token", async () => {
  const env = createTestEnv();

  const healthRes = await handleRequest(
    new Request("https://sync.example.com/v1/health"),
    env,
  );
  assert.equal(healthRes.status, 200);
  assert.equal(healthRes.headers.get("Cache-Control"), "no-store");
  assert.deepEqual(await healthRes.json(), { ok: true, server_rev: 0 });

  const unauthRes = await handleRequest(
    new Request("https://sync.example.com/v1/bootstrap"),
    env,
  );
  assert.equal(unauthRes.status, 401);

  const wrongRes = await handleRequest(
    authedRequest("/v1/bootstrap", {}, "wrong-token"),
    env,
  );
  assert.equal(wrongRes.status, 401);
});

test("device registration, commit, idempotency, conflict, bootstrap, changes, and run bodies", async () => {
  const env = createTestEnv();

  const reg1 = await handleRequest(
    authedRequest("/v1/devices/register", {
      method: "POST",
      body: JSON.stringify({ name: "MacBook Pro", platform: "macos" }),
    }),
    env,
  );
  assert.equal(reg1.status, 200);
  const dev1 = (await reg1.json()) as { device_id: number; id_epoch_ms: number };
  assert.equal(dev1.device_id, 1);

  const reg2 = await handleRequest(
    authedRequest("/v1/devices/register", {
      method: "POST",
      body: JSON.stringify({ name: "Mac Studio", platform: "macos" }),
    }),
    env,
  );
  const dev2 = (await reg2.json()) as { device_id: number };
  assert.equal(dev2.device_id, 2);

  // Commit project, task, run, and run_body
  const commit1 = await handleRequest(
    authedRequest("/v1/commit", {
      method: "POST",
      body: JSON.stringify({
        device_id: 1,
        client_gen: 1,
        expected_rev: 0,
        changes: [
          {
            table: "projects",
            row: {
              position: 0,
              id: 101,
              kind: "Personal",
              payload: JSON.stringify({ id: 101, name: "AI Research" }),
            },
          },
          {
            table: "runs",
            row: {
              position: 0,
              id: 501,
              task_id: 201,
              occurrence_id: null,
              status: "Succeeded",
              research_kind: "Advise",
              has_body: 1,
              body_bytes: 18,
              payload: JSON.stringify({ id: 501, status: "Succeeded" }),
            },
          },
          {
            table: "run_bodies",
            row: {
              run_id: 501,
              body: "## Final Report\nOk",
            },
          },
        ],
        metadata: [
          { key: "max_concurrent_runs", payload: "3" },
        ],
      }),
    }),
    env,
  );
  assert.equal(commit1.status, 200);
  assert.deepEqual(await commit1.json(), {
    server_rev: 1,
    already_durable: false,
  });

  // Idempotent retry
  const retry1 = await handleRequest(
    authedRequest("/v1/commit", {
      method: "POST",
      body: JSON.stringify({
        device_id: 1,
        client_gen: 1,
        expected_rev: 0,
      }),
    }),
    env,
  );
  assert.equal(retry1.status, 200);
  assert.deepEqual(await retry1.json(), {
    server_rev: 1,
    already_durable: true,
  });

  // Conflict when device 2 uses stale expected_rev = 0
  const conflict = await handleRequest(
    authedRequest("/v1/commit", {
      method: "POST",
      body: JSON.stringify({
        device_id: 2,
        client_gen: 1,
        expected_rev: 0,
        changes: [],
      }),
    }),
    env,
  );
  assert.equal(conflict.status, 409);

  // Bootstrap excludes run_bodies
  const bootRes = await handleRequest(authedRequest("/v1/bootstrap"), env);
  assert.equal(bootRes.status, 200);
  const boot = (await bootRes.json()) as Record<string, unknown>;
  assert.equal(boot.server_rev, 1);
  assert.equal((boot.projects as unknown[]).length, 1);
  assert.equal((boot.runs as unknown[]).length, 1);
  assert.equal("run_bodies" in boot, false);

  // Lazy run body fetch
  const bodyRes = await handleRequest(authedRequest("/v1/runs/501/body"), env);
  assert.equal(bodyRes.status, 200);
  assert.deepEqual(await bodyRes.json(), {
    run_id: 501,
    body: "## Final Report\nOk",
    rev: 1,
  });

  // Changes since rev 0
  const changesRes = await handleRequest(
    authedRequest("/v1/changes?since=0"),
    env,
  );
  assert.equal(changesRes.status, 200);
  const changes = (await changesRes.json()) as {
    server_rev: number;
    full_refresh: boolean;
    entities: Array<{ table: string }>;
  };
  assert.equal(changes.server_rev, 1);
  assert.equal(changes.full_refresh, false);
  assert.equal(changes.entities.length, 4);
});

test("a second device can refresh past a conflict and retry", async () => {
  const env = createTestEnv();
  const taskRow = (title: string) => ({
    table: "tasks",
    row: {
      position: 1,
      id: 201,
      project_id: 101,
      topic_id: null,
      stage: "InProgress",
      archived: 0,
      automation_id: null,
      payload: JSON.stringify({ id: 201, title }),
    },
  });
  const commit = async (
    deviceId: number,
    expectedRev: number,
    title: string,
  ) =>
    handleRequest(
      authedRequest("/v1/commit", {
        method: "POST",
        body: JSON.stringify({
          device_id: deviceId,
          client_gen: 1,
          expected_rev: expectedRev,
          changes: [taskRow(title)],
        }),
      }),
      env,
    );

  const first = await commit(1, 0, "From device one");
  assert.equal(first.status, 200);
  assert.deepEqual(await first.json(), {
    server_rev: 1,
    already_durable: false,
  });

  const stale = await commit(2, 0, "From device two");
  assert.equal(stale.status, 409);
  assert.equal((await stale.json()).server_rev, 1);

  // This is the retry shape used after RemoteStorage refreshes bootstrap.
  const retried = await commit(2, 1, "From device two");
  assert.equal(retried.status, 200);
  assert.deepEqual(await retried.json(), {
    server_rev: 2,
    already_durable: false,
  });

  const changesRes = await handleRequest(
    authedRequest("/v1/changes?since=0"),
    env,
  );
  const changes = (await changesRes.json()) as {
    server_rev: number;
    commits: Array<{ device_id: number }>;
  };
  assert.equal(changes.server_rev, 2);
  assert.deepEqual(
    changes.commits.map((entry) => entry.device_id),
    [1, 2],
  );
});

test("attachments HEAD, PUT (with sha256 verification), and GET", async () => {
  const env = createTestEnv();
  const content = new TextEncoder().encode("%PDF-1.4\nhello world\n");
  const sha = createHash("sha256").update(content).digest("hex");

  const miss = await handleRequest(
    authedRequest(`/v1/attachments/${sha}`, { method: "HEAD" }),
    env,
  );
  assert.equal(miss.status, 404);

  const badHash = await handleRequest(
    authedRequest(`/v1/attachments/${"0".repeat(64)}`, {
      method: "PUT",
      headers: { "Content-Type": "application/pdf" },
      body: content,
    }),
    env,
  );
  assert.equal(badHash.status, 400);

  const put = await handleRequest(
    authedRequest(`/v1/attachments/${sha}`, {
      method: "PUT",
      headers: {
        "Content-Type": "application/pdf",
        "X-Attachment-Ext": "pdf",
      },
      body: content,
    }),
    env,
  );
  assert.equal(put.status, 200);
  const putBody = (await put.json()) as { r2_key: string; size: number };
  assert.equal(putBody.r2_key, `attachments/${sha}.pdf`);
  assert.equal(putBody.size, content.byteLength);

  const head = await handleRequest(
    authedRequest(`/v1/attachments/${sha}`, { method: "HEAD" }),
    env,
  );
  assert.equal(head.status, 200);
  assert.equal(head.headers.get("Content-Type"), "application/pdf");

  const get = await handleRequest(
    authedRequest(`/v1/attachments/${sha}`, { method: "GET" }),
    env,
  );
  assert.equal(get.status, 200);
  const downloaded = new Uint8Array(await get.arrayBuffer());
  assert.deepEqual(downloaded, content);
});

test("automation leases prevent concurrent execution and allow renew/release", async () => {
  const env = createTestEnv();

  const acq1 = await handleRequest(
    authedRequest("/v1/leases/acquire", {
      method: "POST",
      body: JSON.stringify({
        automation_id: 7,
        trigger_key: "2026-11-30T10:00",
        device_id: 1,
        ttl_sec: 120,
      }),
    }),
    env,
  );
  assert.equal(acq1.status, 200);
  assert.equal(((await acq1.json()) as { acquired: boolean }).acquired, true);

  const acq2 = await handleRequest(
    authedRequest("/v1/leases/acquire", {
      method: "POST",
      body: JSON.stringify({
        automation_id: 7,
        trigger_key: "2026-11-30T10:00",
        device_id: 2,
        ttl_sec: 120,
      }),
    }),
    env,
  );
  const body2 = (await acq2.json()) as {
    acquired: boolean;
    holder_device_id: number;
  };
  assert.equal(body2.acquired, false);
  assert.equal(body2.holder_device_id, 1);

  const renew = await handleRequest(
    authedRequest("/v1/leases/renew", {
      method: "POST",
      body: JSON.stringify({
        automation_id: 7,
        trigger_key: "2026-11-30T10:00",
        device_id: 1,
        ttl_sec: 180,
      }),
    }),
    env,
  );
  assert.equal(((await renew.json()) as { renewed: boolean }).renewed, true);

  const release = await handleRequest(
    authedRequest("/v1/leases/release", {
      method: "POST",
      body: JSON.stringify({
        automation_id: 7,
        trigger_key: "2026-11-30T10:00",
        device_id: 1,
      }),
    }),
    env,
  );
  assert.equal(((await release.json()) as { released: boolean }).released, true);

  const acq2After = await handleRequest(
    authedRequest("/v1/leases/acquire", {
      method: "POST",
      body: JSON.stringify({
        automation_id: 7,
        trigger_key: "2026-11-30T10:00",
        device_id: 2,
        ttl_sec: 120,
      }),
    }),
    env,
  );
  assert.equal(
    ((await acq2After.json()) as { acquired: boolean }).acquired,
    true,
  );
});

test("automation activity pages by keyset and invalidates a stale watermark", async () => {
  const env = createTestEnv();

  const occurrence = (
    id: number,
    activityUtc: number,
    activityRank: number,
    unread: number,
  ) => ({
    position: 0,
    id,
    automation_id: 7,
    status: "Succeeded",
    unread,
    activity_utc: activityUtc,
    activity_rank: activityRank,
    activity_seq: 1,
    reference_time: activityUtc,
    trigger_key: `2026-12-01T0${id}`,
    snapshot_hash: "snapshot",
    payload: JSON.stringify({ id, run_ids: [100 + id] }),
  });

  const commit = await handleRequest(
    authedRequest("/v1/commit", {
      method: "POST",
      body: JSON.stringify({
        device_id: 1,
        client_gen: 1,
        expected_rev: 0,
        changes: [
          { table: "automations", row: { position: 0, id: 7, project_id: 1, status: "Enabled", updated_at: 1, payload: "{}" } },
          { table: "occurrence_snapshots", row: { hash: "snapshot", payload: JSON.stringify({ template: "x" }) } },
          { table: "automation_occurrences", row: occurrence(1, 100, 3, 1) },
          { table: "automation_occurrences", row: occurrence(2, 100, 2, 0) },
          { table: "automation_occurrences", row: occurrence(3, 90, 9, 1) },
        ],
      }),
    }),
    env,
  );
  assert.equal(commit.status, 200);
  assert.equal(((await commit.json()) as { server_rev: number }).server_rev, 1);

  const bootstrap = (await (
    await handleRequest(authedRequest("/v1/bootstrap"), env)
  ).json()) as {
    occurrence_snapshots: Array<{ hash: string; refs: number }>;
  };
  assert.deepEqual(
    bootstrap.occurrence_snapshots.map((row) => [row.hash, row.refs]),
    [["snapshot", 3]],
  );

  const firstRes = await handleRequest(
    authedRequest("/v1/automations/7/activity?watermark=1&limit=2"),
    env,
  );
  assert.equal(firstRes.status, 200);
  const first = (await firstRes.json()) as {
    contract: { kind: string; watermark: number };
    rows: Array<{ id: number; unread: boolean; run_ids: number[] }>;
    next: { activity_utc: number; activity_rank: number; id: number } | null;
    total: number;
    unread: number;
  };
  assert.deepEqual(first.contract, { kind: "stable", watermark: 1 });
  assert.deepEqual(
    first.rows.map((row) => row.id),
    [1, 2],
  );
  assert.deepEqual(first.rows[0].run_ids, [101]);
  assert.equal(first.rows[0].unread, true);
  assert.deepEqual(first.next, { activity_utc: 100, activity_rank: 2, id: 2 });
  assert.equal(first.total, 3);
  assert.equal(first.unread, 2);

  const secondRes = await handleRequest(
    authedRequest(
      "/v1/automations/7/activity?watermark=1&limit=2&cursor_utc=100&cursor_rank=2&cursor_id=2",
    ),
    env,
  );
  const second = (await secondRes.json()) as {
    rows: Array<{ id: number }>;
    next: unknown;
  };
  assert.deepEqual(
    second.rows.map((row) => row.id),
    [3],
  );
  assert.equal(second.next, null);

  const newCommit = await handleRequest(
    authedRequest("/v1/commit", {
      method: "POST",
      body: JSON.stringify({
        device_id: 1,
        client_gen: 2,
        expected_rev: 1,
        changes: [
          {
            table: "occurrence_snapshots",
            row: { hash: "snapshot-2", payload: JSON.stringify({ template: "y" }) },
          },
          {
            table: "automation_occurrences",
            row: { ...occurrence(4, 110, 1, 1), snapshot_hash: "snapshot-2" },
          },
        ],
      }),
    }),
    env,
  );
  assert.equal(newCommit.status, 200);
  const snapshotRefs = async () =>
    ((await (
      await handleRequest(authedRequest("/v1/bootstrap"), env)
    ).json()) as {
      occurrence_snapshots: Array<{ hash: string; refs: number }>;
    }).occurrence_snapshots.map((row) => [row.hash, row.refs]);
  assert.deepEqual(await snapshotRefs(), [
    ["snapshot", 3],
    ["snapshot-2", 1],
  ]);

  const staleRes = await handleRequest(
    authedRequest("/v1/automations/7/activity?watermark=1"),
    env,
  );
  assert.equal(staleRes.status, 200);
  const stale = (await staleRes.json()) as {
    contract: { kind: string; watermark: number; latest: number };
    rows: unknown[];
    next: unknown;
  };
  assert.deepEqual(stale.contract, {
    kind: "invalidated",
    watermark: 1,
    latest: 2,
  });
  assert.deepEqual(stale.rows, []);
  assert.equal(stale.next, null);

  const freshRes = await handleRequest(
    authedRequest("/v1/automations/7/activity?watermark=2"),
    env,
  );
  const fresh = (await freshRes.json()) as {
    contract: { kind: string };
    rows: Array<{ id: number }>;
  };
  assert.equal(fresh.contract.kind, "stable");
  assert.deepEqual(
    fresh.rows.map((row) => row.id),
    [4, 1, 2, 3],
  );
});

test("migrate batch and verify report exact row counts and payload sizes", async () => {
  const env = createTestEnv();

  const batch = await handleRequest(
    authedRequest("/v1/migrate/batch", {
      method: "POST",
      body: JSON.stringify({
        table: "tasks",
        bump_rev: true,
        rows: [
          {
            position: 0,
            id: 1,
            project_id: 1,
            topic_id: null,
            stage: "Done",
            archived: 0,
            automation_id: null,
            payload: "{\"id\":1}",
          },
          {
            position: 1,
            id: 2,
            project_id: 1,
            topic_id: null,
            stage: "Backlog",
            archived: 0,
            automation_id: null,
            payload: "{\"id\":22}",
          },
        ],
      }),
    }),
    env,
  );
  assert.equal(batch.status, 200);
  assert.equal(((await batch.json()) as { server_rev: number }).server_rev, 1);

  const verify = await handleRequest(
    authedRequest("/v1/migrate/verify"),
    env,
  );
  assert.equal(verify.status, 200);
  const summary = (await verify.json()) as {
    server_rev: number;
    tables: Record<string, { rows: number; payload_bytes: number }>;
  };
  assert.equal(summary.server_rev, 1);
  assert.deepEqual(summary.tables.tasks, { rows: 2, payload_bytes: 17 });
  assert.deepEqual(summary.tables.projects, { rows: 0, payload_bytes: 0 });
});

test("migrated activity rows with high activity_seq remain visible and exact-limit pages return next=null", async () => {
  const env = createTestEnv();

  const migrate = await handleRequest(
    authedRequest("/v1/migrate/batch", {
      method: "POST",
      body: JSON.stringify({
        table: "automation_occurrences",
        bump_rev: true,
        rows: [
          {
            position: 0,
            id: 10,
            automation_id: 9,
            status: "Succeeded",
            unread: 1,
            activity_utc: 500,
            activity_rank: 1,
            activity_seq: 9999,
            reference_time: 500,
            trigger_key: "9:500",
            snapshot_hash: "snap-9",
            payload: JSON.stringify({ run_ids: [88] }),
          },
          {
            position: 1,
            id: 11,
            automation_id: 9,
            status: "Succeeded",
            unread: 0,
            activity_utc: 400,
            activity_rank: 1,
            activity_seq: 8888,
            reference_time: 400,
            trigger_key: "9:400",
            snapshot_hash: "snap-9",
            payload: JSON.stringify({ run_ids: [89] }),
          },
        ],
      }),
    }),
    env,
  );
  assert.equal(migrate.status, 200);

  const page = await handleRequest(
    authedRequest("/v1/automations/9/activity?watermark=1&limit=2"),
    env,
  );
  assert.equal(page.status, 200);
  const data = (await page.json()) as {
    contract: { kind: string };
    rows: Array<{ id: number; activity_seq: number }>;
    next: unknown;
    total: number;
  };
  assert.equal(data.contract.kind, "stable");
  assert.deepEqual(
    data.rows.map((r) => r.id),
    [10, 11],
  );
  assert.equal(data.next, null);
  assert.equal(data.total, 2);

  // Post-migration changes?since=0 with empty server_commits must request full_refresh.
  const changesRes = await handleRequest(
    authedRequest("/v1/changes?since=0"),
    env,
  );
  assert.equal(changesRes.status, 200);
  const changes = (await changesRes.json()) as { full_refresh: boolean; server_rev: number };
  assert.equal(changes.server_rev, 1);
  assert.equal(changes.full_refresh, true);
});

test("commit guards prototype table names, deduplicates deleted_keys, and refcounts snapshots on update/delete", async () => {
  const env = createTestEnv();

  const protoCommit = await handleRequest(
    authedRequest("/v1/commit", {
      method: "POST",
      body: JSON.stringify({
        device_id: 1,
        client_gen: 1,
        expected_rev: 0,
        changes: [{ table: "toString", row: { id: 1 } }],
      }),
    }),
    env,
  );
  assert.equal(protoCommit.status, 400);

  // Create occurrence with snap-a, update to snap-b, then delete occurrence.
  const c1 = await handleRequest(
    authedRequest("/v1/commit", {
      method: "POST",
      body: JSON.stringify({
        device_id: 1,
        client_gen: 1,
        expected_rev: 0,
        changes: [
          { table: "occurrence_snapshots", row: { hash: "snap-a", payload: "{}" } },
          {
            table: "automation_occurrences",
            row: {
              position: 0,
              id: 1,
              automation_id: 3,
              status: "Running",
              unread: 1,
              activity_utc: 10,
              activity_rank: 1,
              activity_seq: 1,
              reference_time: 10,
              trigger_key: "3:10",
              snapshot_hash: "snap-a",
              payload: "{}",
            },
          },
          { table: "publications", row: { position: 0, id: "pub-1", payload: "{}" } },
        ],
      }),
    }),
    env,
  );
  assert.equal(c1.status, 200);

  const c2 = await handleRequest(
    authedRequest("/v1/commit", {
      method: "POST",
      body: JSON.stringify({
        device_id: 1,
        client_gen: 2,
        expected_rev: 1,
        changes: [
          { table: "occurrence_snapshots", row: { hash: "snap-b", payload: "{}" } },
          {
            table: "automation_occurrences",
            row: {
              position: 0,
              id: 1,
              automation_id: 3,
              status: "Succeeded",
              unread: 1,
              activity_utc: 10,
              activity_rank: 1,
              activity_seq: 2,
              reference_time: 10,
              trigger_key: "3:10",
              snapshot_hash: "snap-b",
              payload: "{}",
            },
          },
        ],
        deletions: [{ table: "publications", key: "pub-1" }],
      }),
    }),
    env,
  );
  assert.equal(c2.status, 200);

  // Re-upsert pub-1 and delete it again; also delete occurrence to drop snap-b.
  const c3 = await handleRequest(
    authedRequest("/v1/commit", {
      method: "POST",
      body: JSON.stringify({
        device_id: 1,
        client_gen: 3,
        expected_rev: 2,
        changes: [{ table: "publications", row: { position: 0, id: "pub-1", payload: "{\"v\":2}" } }],
        deletions: [{ table: "automation_occurrences", key: 1 }],
      }),
    }),
    env,
  );
  assert.equal(c3.status, 200);

  const boot = (await (
    await handleRequest(authedRequest("/v1/bootstrap"), env)
  ).json()) as { occurrence_snapshots: unknown[] };
  assert.equal(boot.occurrence_snapshots.length, 0);

  const changesSince1 = (await (
    await handleRequest(authedRequest("/v1/changes?since=1"), env)
  ).json()) as {
    entities: Array<{ table: string; row: Record<string, unknown> }>;
    deleted_keys: Array<{ table: string; key: string | number }>;
  };
  assert.equal(
    changesSince1.deleted_keys.some((d) => d.table === "publications" && d.key === "pub-1"),
    false,
  );
  assert.equal(
    changesSince1.entities.some((e) => e.table === "publications" && e.row.id === "pub-1"),
    true,
  );
  assert.deepEqual(changesSince1.deleted_keys, [{ table: "automation_occurrences", key: 1 }]);
});

test("lease validation, migrate body limit, and UTF-8 verify payload_bytes", async () => {
  const env = createTestEnv();

  const badRenew = await handleRequest(
    authedRequest("/v1/leases/renew", {
      method: "POST",
      body: JSON.stringify({ automation_id: 1, trigger_key: "k", device_id: 0, ttl_sec: "bad" }),
    }),
    env,
  );
  assert.equal(badRenew.status, 400);

  const badRelease = await handleRequest(
    authedRequest("/v1/leases/release", {
      method: "POST",
      body: JSON.stringify({ automation_id: 1, trigger_key: "k", device_id: 0 }),
    }),
    env,
  );
  assert.equal(badRelease.status, 400);

  const oversized = await handleRequest(
    authedRequest("/v1/migrate/batch", {
      method: "POST",
      body: JSON.stringify({
        table: "meta",
        rows: [{ key: "big", payload: "x".repeat(410_000) }],
      }),
    }),
    env,
  );
  assert.equal(oversized.status, 413);

  const utf8Migrate = await handleRequest(
    authedRequest("/v1/migrate/batch", {
      method: "POST",
      body: JSON.stringify({
        table: "meta",
        bump_rev: true,
        rows: [{ key: "cjk", payload: "中文" }],
      }),
    }),
    env,
  );
  assert.equal(utf8Migrate.status, 200);
  const verify = (await (
    await handleRequest(authedRequest("/v1/migrate/verify"), env)
  ).json()) as {
    tables: Record<string, { rows: number; payload_bytes: number }>;
  };
  assert.deepEqual(verify.tables.meta, { rows: 1, payload_bytes: 6 });
});
