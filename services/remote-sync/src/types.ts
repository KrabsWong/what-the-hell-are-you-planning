export interface D1PreparedStatementLike {
  bind(...values: unknown[]): D1PreparedStatementLike;
  first<T = Record<string, unknown>>(colName?: string): Promise<T | null>;
  all<T = Record<string, unknown>>(): Promise<{ results: T[] }>;
  run(): Promise<{ success: boolean; meta?: Record<string, unknown> }>;
}

export interface D1DatabaseLike {
  prepare(query: string): D1PreparedStatementLike;
  batch<T = Record<string, unknown>>(
    statements: D1PreparedStatementLike[],
  ): Promise<Array<{ results: T[]; success: boolean }>>;
}

export interface R2ObjectLike {
  body: ReadableStream | null;
  size: number;
  httpEtag?: string;
  httpMetadata?: {
    contentType?: string;
  };
}

export interface R2PutOptionsLike {
  httpMetadata?: {
    contentType?: string;
  };
  customMetadata?: Record<string, string>;
}

export interface R2BucketLike {
  get(key: string): Promise<R2ObjectLike | null>;
  head(key: string): Promise<R2ObjectLike | null>;
  put(
    key: string,
    value: ArrayBuffer | ArrayBufferView | ReadableStream | string | null,
    options?: R2PutOptionsLike,
  ): Promise<R2ObjectLike | null>;
}

export interface Env {
  DB: D1DatabaseLike;
  ATTACHMENTS: R2BucketLike;
  API_TOKEN: string;
}

export type SyncTable =
  | "meta"
  | "projects"
  | "topics"
  | "research_requests"
  | "tasks"
  | "policies"
  | "automations"
  | "occurrence_snapshots"
  | "automation_occurrences"
  | "runs"
  | "run_bodies"
  | "publications";

export interface CommitEntityChange {
  table: SyncTable;
  row: Record<string, unknown>;
}

export interface CommitDeletion {
  table: SyncTable;
  key: string | number;
}

export interface CommitRequest {
  device_id: number;
  client_gen: number;
  expected_rev: number;
  changes?: CommitEntityChange[];
  deletions?: CommitDeletion[];
  metadata?: Array<{ key: string; payload: string }>;
}

export interface MigrateBatchRequest {
  table: SyncTable;
  rows: Array<Record<string, unknown>>;
  bump_rev?: boolean;
}

export interface LeaseAcquireRequest {
  automation_id: number;
  trigger_key: string;
  device_id: number;
  ttl_sec?: number;
}

export interface LeaseControlRequest {
  automation_id: number;
  trigger_key: string;
  device_id: number;
  ttl_sec?: number;
}
