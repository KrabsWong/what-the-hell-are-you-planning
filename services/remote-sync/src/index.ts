import { authorizeRequest, jsonResponse } from "./auth.ts";
import type {
  CommitDeletion,
  CommitEntityChange,
  CommitRequest,
  D1DatabaseLike,
  D1PreparedStatementLike,
  Env,
  MigrateBatchRequest,
  SyncTable,
} from "./types.ts";

const ID_EPOCH_MS = 1767225600000; // 2026-01-01T00:00:00Z
const MAX_ATTACHMENT_BYTES = 25 * 1024 * 1024;
const MAX_MIGRATE_BATCH_ROWS = 50;
const MAX_MIGRATE_BATCH_BYTES = 409600;
const SHA256_RE = /^[0-9a-f]{64}$/;

const PRIMARY_KEY_BY_TABLE: Record<SyncTable, string> = {
  meta: "key",
  projects: "id",
  topics: "id",
  research_requests: "id",
  tasks: "id",
  policies: "stage",
  runs: "id",
  run_bodies: "run_id",
  publications: "id",
};

const VERIFY_TABLES: SyncTable[] = [
  "meta",
  "projects",
  "topics",
  "research_requests",
  "tasks",
  "policies",
  "runs",
  "run_bodies",
  "publications",
];

function isSyncTable(value: unknown): value is SyncTable {
  return (
    typeof value === "string" && Object.hasOwn(PRIMARY_KEY_BY_TABLE, value)
  );
}

function nowSec(): number {
  return Math.floor(Date.now() / 1000);
}

function sanitizeExt(raw: string | null): string {
  const cleaned = (raw ?? "")
    .trim()
    .toLowerCase()
    .replace(/^\./, "")
    .replace(/[^a-z0-9]/g, "");
  return cleaned.length > 0 && cleaned.length <= 10 ? cleaned : "bin";
}

function extFromContentType(contentType: string | null): string {
  const mime = (contentType ?? "").split(";")[0].trim().toLowerCase();
  switch (mime) {
    case "application/pdf":
      return "pdf";
    case "image/png":
      return "png";
    case "image/jpeg":
      return "jpg";
    case "image/webp":
      return "webp";
    default:
      return "bin";
  }
}

async function sha256Hex(buffer: ArrayBuffer): Promise<string> {
  const digest = await crypto.subtle.digest("SHA-256", buffer);
  return Array.from(new Uint8Array(digest))
    .map((b) => b.toString(16).padStart(2, "0"))
    .join("");
}

async function readServerMeta(
  db: D1DatabaseLike,
): Promise<{ server_rev: number; next_device_id: number }> {
  const row = await db
    .prepare("SELECT server_rev, next_device_id FROM server_meta WHERE id = 1")
    .first<{ server_rev: number; next_device_id: number }>();
  if (!row) {
    return { server_rev: 0, next_device_id: 1 };
  }
  return {
    server_rev: Number(row.server_rev ?? 0),
    next_device_id: Number(row.next_device_id ?? 1),
  };
}

function buildUpsertStatement(
  db: D1DatabaseLike,
  table: SyncTable,
  row: Record<string, unknown>,
  rev: number,
): D1PreparedStatementLike {
  switch (table) {
    case "meta":
      return db
        .prepare(
          "INSERT OR REPLACE INTO meta (key, payload, rev) VALUES (?1, ?2, ?3)",
        )
        .bind(String(row.key), String(row.payload), rev);
    case "projects":
      return db
        .prepare(
          "INSERT OR REPLACE INTO projects (position, id, kind, payload, rev) VALUES (?1, ?2, ?3, ?4, ?5)",
        )
        .bind(
          Number(row.position ?? 0),
          Number(row.id),
          String(row.kind ?? "Personal"),
          String(row.payload),
          rev,
        );
    case "topics":
      return db
        .prepare(
          "INSERT OR REPLACE INTO topics (position, id, project_id, payload, rev) VALUES (?1, ?2, ?3, ?4, ?5)",
        )
        .bind(
          Number(row.position ?? 0),
          Number(row.id),
          Number(row.project_id ?? 0),
          String(row.payload),
          rev,
        );
    case "research_requests":
      return db
        .prepare(
          "INSERT OR REPLACE INTO research_requests (position, id, owner_key, payload, rev) VALUES (?1, ?2, ?3, ?4, ?5)",
        )
        .bind(
          Number(row.position ?? 0),
          Number(row.id),
          String(row.owner_key ?? ""),
          String(row.payload),
          rev,
        );
    case "tasks":
      return db
        .prepare(
          "INSERT OR REPLACE INTO tasks (position, id, project_id, topic_id, stage, archived, payload, rev) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        )
        .bind(
          Number(row.position ?? 0),
          Number(row.id),
          Number(row.project_id ?? 0),
          row.topic_id === null || row.topic_id === undefined
            ? null
            : Number(row.topic_id),
          String(row.stage ?? "Backlog"),
          Number(row.archived ?? 0),
          String(row.payload),
          rev,
        );
    case "policies":
      return db
        .prepare(
          "INSERT OR REPLACE INTO policies (position, stage, payload, rev) VALUES (?1, ?2, ?3, ?4)",
        )
        .bind(
          Number(row.position ?? 0),
          Number(row.stage),
          String(row.payload),
          rev,
        );
    case "runs":
      return db
        .prepare(
          "INSERT OR REPLACE INTO runs (position, id, task_id, status, research_kind, has_body, body_bytes, payload, rev) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        )
        .bind(
          Number(row.position ?? 0),
          Number(row.id),
          Number(row.task_id),
          String(row.status ?? "Queued"),
          row.research_kind === null || row.research_kind === undefined
            ? null
            : String(row.research_kind),
          Number(row.has_body ?? 0),
          Number(row.body_bytes ?? 0),
          String(row.payload),
          rev,
        );
    case "run_bodies":
      return db
        .prepare(
          "INSERT OR REPLACE INTO run_bodies (run_id, body, rev) VALUES (?1, ?2, ?3)",
        )
        .bind(Number(row.run_id), String(row.body ?? ""), rev);
    case "publications":
      return db
        .prepare(
          "INSERT OR REPLACE INTO publications (position, id, payload, rev) VALUES (?1, ?2, ?3, ?4)",
        )
        .bind(
          Number(row.position ?? 0),
          String(row.id),
          String(row.payload),
          rev,
        );
  }
}

function buildDeleteStatement(
  db: D1DatabaseLike,
  table: SyncTable,
  key: string | number,
): D1PreparedStatementLike {
  const pk = PRIMARY_KEY_BY_TABLE[table];
  return db.prepare(`DELETE FROM ${table} WHERE ${pk} = ?1`).bind(key);
}

async function handleHealth(env: Env): Promise<Response> {
  const meta = await readServerMeta(env.DB);
  return jsonResponse({ ok: true, server_rev: meta.server_rev });
}

async function handleDeviceRegister(
  request: Request,
  env: Env,
): Promise<Response> {
  let body: { name?: unknown; platform?: unknown };
  try {
    body = (await request.json()) as { name?: unknown; platform?: unknown };
  } catch {
    return jsonResponse({ error: "Invalid JSON body" }, 400);
  }
  const name =
    typeof body.name === "string" && body.name.trim().length > 0
      ? body.name.trim().slice(0, 128)
      : "Desktop";
  const platform =
    typeof body.platform === "string" && body.platform.trim().length > 0
      ? body.platform.trim().slice(0, 64)
      : "macos";

  const ts = nowSec();
  const allocated = await env.DB.prepare(
    "UPDATE server_meta SET next_device_id = next_device_id + 1, updated_at = ?1 WHERE id = 1 AND next_device_id <= 1023 RETURNING next_device_id - 1 AS device_id",
  )
    .bind(ts)
    .first<{ device_id: number }>();
  if (!allocated) {
    return jsonResponse({ error: "Device slot limit (1023) reached" }, 409);
  }
  const deviceId = Number(allocated.device_id);
  await env.DB.prepare(
    "INSERT INTO devices (device_id, name, platform, last_seen_at) VALUES (?1, ?2, ?3, ?4)",
  )
    .bind(deviceId, name, platform, ts)
    .run();

  return jsonResponse({
    device_id: deviceId,
    id_epoch_ms: ID_EPOCH_MS,
  });
}

async function handleBootstrap(env: Env): Promise<Response> {
  const [
    metaMeta,
    metaRows,
    projects,
    topics,
    researchRequests,
    tasks,
    policies,
    runs,
    publications,
  ] = await env.DB.batch([
    env.DB.prepare("SELECT server_rev FROM server_meta WHERE id = 1"),
    env.DB.prepare("SELECT key, payload, rev FROM meta ORDER BY key ASC"),
    env.DB.prepare(
      "SELECT position, id, kind, payload, rev FROM projects ORDER BY position ASC, id ASC",
    ),
    env.DB.prepare(
      "SELECT position, id, project_id, payload, rev FROM topics ORDER BY position ASC, id ASC",
    ),
    env.DB.prepare(
      "SELECT position, id, owner_key, payload, rev FROM research_requests ORDER BY position ASC, id ASC",
    ),
    env.DB.prepare(
      "SELECT position, id, project_id, topic_id, stage, archived, payload, rev FROM tasks ORDER BY position ASC, id ASC",
    ),
    env.DB.prepare(
      "SELECT position, stage, payload, rev FROM policies ORDER BY position ASC, stage ASC",
    ),
    env.DB.prepare(
      "SELECT position, id, task_id, status, research_kind, has_body, body_bytes, payload, rev FROM runs ORDER BY position ASC, id ASC",
    ),
    env.DB.prepare(
      "SELECT position, id, payload, rev FROM publications ORDER BY position ASC, id ASC",
    ),
  ]);

  const serverRev = Number(
    (metaMeta.results[0] as { server_rev?: number } | undefined)?.server_rev ??
      0,
  );
  return jsonResponse({
    server_rev: serverRev,
    meta: metaRows.results,
    projects: projects.results,
    topics: topics.results,
    research_requests: researchRequests.results,
    tasks: tasks.results,
    policies: policies.results,
    runs: runs.results,
    publications: publications.results,
  });
}

async function handleChanges(url: URL, env: Env): Promise<Response> {
  const rawSince = url.searchParams.get("since");
  const since = rawSince === null ? 0 : Number(rawSince);
  if (!Number.isInteger(since) || since < 0) {
    return jsonResponse({ error: "Invalid since parameter" }, 400);
  }

  const meta = await readServerMeta(env.DB);
  if (since >= meta.server_rev) {
    return jsonResponse({
      server_rev: meta.server_rev,
      commits: [],
      entities: [],
      deleted_keys: [],
      full_refresh: false,
    });
  }

  const bounds = await env.DB.prepare(
    "SELECT MIN(server_rev) AS min_rev, COUNT(*) AS cnt FROM server_commits",
  ).first<{ min_rev: number | null; cnt: number }>();

  const minRev = bounds?.min_rev ?? null;
  if (minRev === null || since + 1 < minRev) {
    return jsonResponse({
      server_rev: meta.server_rev,
      full_refresh: true,
      commits: [],
      entities: [],
      deleted_keys: [],
    });
  }

  const commitsRes = await env.DB.prepare(
    "SELECT server_rev, device_id, client_gen, changed_keys, committed_at FROM server_commits WHERE server_rev > ?1 ORDER BY server_rev ASC",
  )
    .bind(since)
    .all<{
      server_rev: number;
      device_id: number;
      client_gen: number;
      changed_keys: string;
      committed_at: number;
    }>();

  if (commitsRes.results.length === 0) {
    return jsonResponse({
      server_rev: meta.server_rev,
      full_refresh: true,
      commits: [],
      entities: [],
      deleted_keys: [],
    });
  }

  const upsertsByTable = new Map<SyncTable, Set<string | number>>();
  const deletedKeysMap = new Map<
    string,
    { table: SyncTable; key: string | number }
  >();
  const keyToken = (table: SyncTable, key: string | number): string =>
    `${table}\0${typeof key}:${String(key)}`;

  for (const commit of commitsRes.results) {
    let parsed: {
      upserts?: Array<{ table: SyncTable; key: string | number }>;
      deletions?: Array<{ table: SyncTable; key: string | number }>;
    };
    try {
      parsed = JSON.parse(commit.changed_keys);
    } catch {
      return jsonResponse({
        server_rev: meta.server_rev,
        full_refresh: true,
        commits: [],
        entities: [],
        deleted_keys: [],
      });
    }
    for (const item of parsed.upserts ?? []) {
      if (!isSyncTable(item.table)) continue;
      if (!upsertsByTable.has(item.table)) {
        upsertsByTable.set(item.table, new Set());
      }
      upsertsByTable.get(item.table)!.add(item.key);
      deletedKeysMap.delete(keyToken(item.table, item.key));
    }
    for (const del of parsed.deletions ?? []) {
      if (!isSyncTable(del.table)) continue;
      upsertsByTable.get(del.table)?.delete(del.key);
      deletedKeysMap.set(keyToken(del.table, del.key), {
        table: del.table,
        key: del.key,
      });
    }
  }

  const lookupSpecs: Array<{
    table: SyncTable;
    statement: D1PreparedStatementLike;
  }> = [];
  for (const [table, keys] of upsertsByTable.entries()) {
    const pk = PRIMARY_KEY_BY_TABLE[table];
    for (const key of keys) {
      lookupSpecs.push({
        table,
        statement: env.DB.prepare(
          `SELECT * FROM ${table} WHERE ${pk} = ?1`,
        ).bind(key),
      });
    }
  }
  const entities: Array<{ table: SyncTable; row: Record<string, unknown> }> =
    [];
  for (let offset = 0; offset < lookupSpecs.length; offset += 50) {
    const chunk = lookupSpecs.slice(offset, offset + 50);
    const batchResults = await env.DB.batch<Record<string, unknown>>(
      chunk.map((item) => item.statement),
    );
    chunk.forEach((item, index) => {
      const row = batchResults[index]?.results?.[0];
      if (row) {
        entities.push({ table: item.table, row });
      }
    });
  }

  return jsonResponse({
    server_rev: meta.server_rev,
    full_refresh: false,
    commits: commitsRes.results,
    entities,
    deleted_keys: Array.from(deletedKeysMap.values()),
  });
}

async function handleCommit(request: Request, env: Env): Promise<Response> {
  let body: CommitRequest;
  try {
    body = (await request.json()) as CommitRequest;
  } catch {
    return jsonResponse({ error: "Invalid JSON body" }, 400);
  }

  const deviceId = Number(body.device_id);
  const clientGen = Number(body.client_gen);
  const expectedRev = Number(body.expected_rev);
  if (
    !Number.isInteger(deviceId) ||
    deviceId < 1 ||
    !Number.isInteger(clientGen) ||
    clientGen < 1 ||
    !Number.isInteger(expectedRev) ||
    expectedRev < 0
  ) {
    return jsonResponse(
      { error: "device_id, client_gen, and expected_rev must be valid integers" },
      400,
    );
  }

  const existing = await env.DB.prepare(
    "SELECT server_rev FROM server_commits WHERE device_id = ?1 AND client_gen = ?2",
  )
    .bind(deviceId, clientGen)
    .first<{ server_rev: number }>();
  if (existing) {
    return jsonResponse({
      server_rev: Number(existing.server_rev),
      already_durable: true,
    });
  }

  const meta = await readServerMeta(env.DB);
  if (meta.server_rev !== expectedRev) {
    return jsonResponse(
      {
        error: "Stale expected_rev",
        server_rev: meta.server_rev,
        expected_rev: expectedRev,
      },
      409,
    );
  }

  const changes: CommitEntityChange[] = Array.isArray(body.changes)
    ? body.changes
    : [];
  const deletions: CommitDeletion[] = Array.isArray(body.deletions)
    ? body.deletions
    : [];
  const metadata = Array.isArray(body.metadata) ? body.metadata : [];

  for (const change of changes) {
    if (!isSyncTable(change.table) || !change.row || typeof change.row !== "object") {
      return jsonResponse({ error: "Invalid change entry" }, 400);
    }
  }
  for (const del of deletions) {
    if (!isSyncTable(del.table) || (typeof del.key !== "string" && typeof del.key !== "number")) {
      return jsonResponse({ error: "Invalid deletion entry" }, 400);
    }
  }

  const nextRev = meta.server_rev + 1;
  const ts = nowSec();
  const changedSummary = {
    upserts: [] as Array<{ table: SyncTable; key: string | number }>,
    deletions: [] as Array<{ table: SyncTable; key: string | number }>,
  };

  const statements: D1PreparedStatementLike[] = [];
  for (const change of changes) {
    const pk = PRIMARY_KEY_BY_TABLE[change.table];
    const keyVal = change.row[pk];
    if (typeof keyVal !== "string" && typeof keyVal !== "number") {
      return jsonResponse(
        { error: `Missing primary key ${pk} for table ${change.table}` },
        400,
      );
    }
    statements.push(buildUpsertStatement(env.DB, change.table, change.row, nextRev));
    changedSummary.upserts.push({ table: change.table, key: keyVal });
  }
  for (const entry of metadata) {
    if (typeof entry.key !== "string" || typeof entry.payload !== "string") {
      return jsonResponse({ error: "Invalid metadata entry" }, 400);
    }
    statements.push(
      buildUpsertStatement(
        env.DB,
        "meta",
        { key: entry.key, payload: entry.payload },
        nextRev,
      ),
    );
    changedSummary.upserts.push({ table: "meta", key: entry.key });
  }
  for (const del of deletions) {
    statements.push(buildDeleteStatement(env.DB, del.table, del.key));
    changedSummary.deletions.push({ table: del.table, key: del.key });
  }

  statements.push(
    env.DB.prepare(
      "UPDATE server_meta SET server_rev = ?1, updated_at = ?2 WHERE id = 1",
    ).bind(nextRev, ts),
  );
  statements.push(
    env.DB.prepare(
      "INSERT INTO server_commits (server_rev, device_id, client_gen, changed_keys, committed_at) VALUES (?1, ?2, ?3, ?4, ?5)",
    ).bind(nextRev, deviceId, clientGen, JSON.stringify(changedSummary), ts),
  );
  statements.push(
    env.DB.prepare("UPDATE devices SET last_seen_at = ?1 WHERE device_id = ?2").bind(
      ts,
      deviceId,
    ),
  );

  try {
    await env.DB.batch(statements);
  } catch (error) {
    const retryExisting = await env.DB.prepare(
      "SELECT server_rev FROM server_commits WHERE device_id = ?1 AND client_gen = ?2",
    )
      .bind(deviceId, clientGen)
      .first<{ server_rev: number }>();
    if (retryExisting) {
      return jsonResponse({
        server_rev: Number(retryExisting.server_rev),
        already_durable: true,
      });
    }
    const latestMeta = await readServerMeta(env.DB);
    if (latestMeta.server_rev !== expectedRev) {
      return jsonResponse(
        {
          error: "Stale expected_rev",
          server_rev: latestMeta.server_rev,
          expected_rev: expectedRev,
        },
        409,
      );
    }
    throw error;
  }

  return jsonResponse({
    server_rev: nextRev,
    already_durable: false,
  });
}

async function handleRunBody(runIdRaw: string, env: Env): Promise<Response> {
  const runId = Number(runIdRaw);
  if (!Number.isInteger(runId) || runId < 0) {
    return jsonResponse({ error: "Invalid run_id" }, 400);
  }
  const row = await env.DB.prepare(
    "SELECT run_id, body, rev FROM run_bodies WHERE run_id = ?1",
  )
    .bind(runId)
    .first<{ run_id: number; body: string; rev: number }>();
  if (!row) {
    return jsonResponse({ error: "Run body not found" }, 404);
  }
  return jsonResponse({
    run_id: Number(row.run_id),
    body: row.body,
    rev: Number(row.rev),
  });
}

async function handleAttachmentHead(
  sha256: string,
  env: Env,
): Promise<Response> {
  if (!SHA256_RE.test(sha256)) {
    return jsonResponse({ error: "Invalid sha256" }, 400);
  }
  const row = await env.DB.prepare(
    "SELECT r2_key, media_type, size FROM attachments_index WHERE sha256 = ?1",
  )
    .bind(sha256)
    .first<{ r2_key: string; media_type: string; size: number }>();
  if (!row) {
    return new Response(null, {
      status: 404,
      headers: { "Cache-Control": "no-store" },
    });
  }
  const obj = await env.ATTACHMENTS.head(row.r2_key);
  if (!obj) {
    return new Response(null, {
      status: 404,
      headers: { "Cache-Control": "no-store" },
    });
  }
  return new Response(null, {
    status: 200,
    headers: {
      "Cache-Control": "no-store",
      "Content-Type": row.media_type,
      "Content-Length": String(row.size),
    },
  });
}

async function handleAttachmentPut(
  sha256: string,
  request: Request,
  env: Env,
): Promise<Response> {
  if (!SHA256_RE.test(sha256)) {
    return jsonResponse({ error: "Invalid sha256" }, 400);
  }
  const contentLengthHeader = request.headers.get("Content-Length");
  if (contentLengthHeader) {
    const declared = Number(contentLengthHeader);
    if (Number.isFinite(declared) && declared > MAX_ATTACHMENT_BYTES) {
      return jsonResponse({ error: "Attachment exceeds 25 MiB limit" }, 413);
    }
  }
  const buf = await request.arrayBuffer();
  if (buf.byteLength > MAX_ATTACHMENT_BYTES) {
    return jsonResponse({ error: "Attachment exceeds 25 MiB limit" }, 413);
  }
  const actualSha = await sha256Hex(buf);
  if (actualSha !== sha256) {
    return jsonResponse(
      { error: "SHA-256 mismatch", expected: sha256, actual: actualSha },
      400,
    );
  }

  const contentType =
    request.headers.get("Content-Type")?.split(";")[0].trim() ||
    "application/octet-stream";
  const extHeader = request.headers.get("X-Attachment-Ext");
  const ext = extHeader
    ? sanitizeExt(extHeader)
    : extFromContentType(contentType);
  const r2Key = `attachments/${sha256}.${ext}`;

  await env.ATTACHMENTS.put(r2Key, buf, {
    httpMetadata: { contentType },
    customMetadata: { sha256 },
  });

  await env.DB.prepare(
    "INSERT OR REPLACE INTO attachments_index (sha256, r2_key, media_type, size, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
  )
    .bind(sha256, r2Key, contentType, buf.byteLength, nowSec())
    .run();

  return jsonResponse({
    sha256,
    r2_key: r2Key,
    size: buf.byteLength,
    media_type: contentType,
  });
}

async function handleAttachmentGet(
  sha256: string,
  env: Env,
): Promise<Response> {
  if (!SHA256_RE.test(sha256)) {
    return jsonResponse({ error: "Invalid sha256" }, 400);
  }
  const row = await env.DB.prepare(
    "SELECT r2_key, media_type, size FROM attachments_index WHERE sha256 = ?1",
  )
    .bind(sha256)
    .first<{ r2_key: string; media_type: string; size: number }>();
  if (!row) {
    return jsonResponse({ error: "Attachment not found" }, 404);
  }
  const obj = await env.ATTACHMENTS.get(row.r2_key);
  if (!obj || !obj.body) {
    return jsonResponse({ error: "Attachment object missing in R2" }, 404);
  }
  const headers: Record<string, string> = {
    "Content-Type": obj.httpMetadata?.contentType || row.media_type,
    "Content-Length": String(obj.size ?? row.size),
    "Cache-Control": "private, max-age=31536000, immutable",
  };
  if (obj.httpEtag) {
    headers.ETag = obj.httpEtag;
  }
  return new Response(obj.body, { status: 200, headers });
}

async function handleMigrateBatch(
  request: Request,
  env: Env,
): Promise<Response> {
  const rawBody = await request.arrayBuffer();
  if (rawBody.byteLength > MAX_MIGRATE_BATCH_BYTES) {
    return jsonResponse(
      { error: `Batch payload exceeds ${MAX_MIGRATE_BATCH_BYTES} bytes` },
      413,
    );
  }
  let body: MigrateBatchRequest;
  try {
    body = JSON.parse(new TextDecoder().decode(rawBody)) as MigrateBatchRequest;
  } catch {
    return jsonResponse({ error: "Invalid JSON body" }, 400);
  }
  if (!isSyncTable(body.table) || !Array.isArray(body.rows)) {
    return jsonResponse({ error: "Invalid table or rows" }, 400);
  }
  if (body.rows.length > MAX_MIGRATE_BATCH_ROWS) {
    return jsonResponse(
      { error: `Batch exceeds ${MAX_MIGRATE_BATCH_ROWS} rows` },
      400,
    );
  }

  const meta = await readServerMeta(env.DB);
  const targetRev = body.bump_rev ? meta.server_rev + 1 : meta.server_rev;
  const statements: D1PreparedStatementLike[] = body.rows.map((row) =>
    buildUpsertStatement(env.DB, body.table, row, targetRev),
  );
  if (body.bump_rev) {
    statements.push(
      env.DB.prepare(
        "UPDATE server_meta SET server_rev = ?1, updated_at = ?2 WHERE id = 1",
      ).bind(targetRev, nowSec()),
    );
  }
  if (statements.length > 0) {
    await env.DB.batch(statements);
  }
  return jsonResponse({
    ok: true,
    table: body.table,
    upserted: body.rows.length,
    server_rev: targetRev,
  });
}

async function handleMigrateVerify(env: Env): Promise<Response> {
  const meta = await readServerMeta(env.DB);
  const counts: Record<string, { rows: number; payload_bytes: number }> = {};

  const statements = VERIFY_TABLES.map((table) => {
    const col = table === "run_bodies" ? "body" : "payload";
    return env.DB.prepare(
      `SELECT COUNT(*) AS cnt, COALESCE(SUM(LENGTH(CAST(${col} AS BLOB))), 0) AS bytes FROM ${table}`,
    );
  });
  const results = await env.DB.batch<{ cnt: number; bytes: number }>(statements);
  VERIFY_TABLES.forEach((table, idx) => {
    const row = results[idx]?.results?.[0];
    counts[table] = {
      rows: Number(row?.cnt ?? 0),
      payload_bytes: Number(row?.bytes ?? 0),
    };
  });

  const attachments = await env.DB.prepare(
    "SELECT COUNT(*) AS cnt, COALESCE(SUM(size), 0) AS bytes FROM attachments_index",
  ).first<{ cnt: number; bytes: number }>();

  return jsonResponse({
    server_rev: meta.server_rev,
    tables: counts,
    attachments: {
      rows: Number(attachments?.cnt ?? 0),
      bytes: Number(attachments?.bytes ?? 0),
    },
  });
}

export async function handleRequest(
  request: Request,
  env: Env,
): Promise<Response> {
  const url = new URL(request.url);
  const path = url.pathname;
  const method = request.method.toUpperCase();

  if (method === "GET" && path === "/v1/health") {
    return handleHealth(env);
  }

  const authError = authorizeRequest(request, env);
  if (authError) {
    return authError;
  }

  if (method === "POST" && path === "/v1/devices/register") {
    return handleDeviceRegister(request, env);
  }
  if (method === "GET" && path === "/v1/bootstrap") {
    return handleBootstrap(env);
  }
  if (method === "GET" && path === "/v1/changes") {
    return handleChanges(url, env);
  }
  if (method === "POST" && path === "/v1/commit") {
    return handleCommit(request, env);
  }

  const runBodyMatch = path.match(/^\/v1\/runs\/(\d+)\/body$/);
  if (method === "GET" && runBodyMatch) {
    return handleRunBody(runBodyMatch[1], env);
  }

  const attachmentMatch = path.match(/^\/v1\/attachments\/([0-9a-f]{64})$/);
  if (attachmentMatch) {
    const sha256 = attachmentMatch[1];
    if (method === "HEAD") {
      return handleAttachmentHead(sha256, env);
    }
    if (method === "PUT") {
      return handleAttachmentPut(sha256, request, env);
    }
    if (method === "GET") {
      return handleAttachmentGet(sha256, env);
    }
  }

  if (method === "POST" && path === "/v1/migrate/batch") {
    return handleMigrateBatch(request, env);
  }
  if (method === "GET" && path === "/v1/migrate/verify") {
    return handleMigrateVerify(env);
  }

  return jsonResponse({ error: "Not found" }, 404);
}

export default {
  fetch(request: Request, env: Env): Promise<Response> {
    return handleRequest(request, env);
  },
};
