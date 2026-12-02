#!/usr/bin/env python3
"""Build and upload a verified copy of a local workspace to the remote Worker."""

from __future__ import annotations

import argparse
import fcntl
import hashlib
import json
import mimetypes
import os
import sqlite3
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from concurrent.futures import ThreadPoolExecutor, as_completed
from contextlib import contextmanager
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Iterable


DEFAULT_CONFIG = (
    Path.home()
    / "Library/Application Support/What the hell are you planning/remote-config.json"
)
TABLES = (
    "meta",
    "projects",
    "topics",
    "research_requests",
    "tasks",
    "policies",
    "automations",
    "occurrence_snapshots",
    "automation_occurrences",
    "runs",
    "run_bodies",
    "publications",
)
# Keep in sync with src/retries.rs::MAX_AUTO_RETRIES.
MAX_AUTO_RETRIES = 3
PRIMARY_KEYS = {
    "meta": "key",
    "projects": "id",
    "topics": "id",
    "research_requests": "id",
    "tasks": "id",
    "policies": "stage",
    "automations": "id",
    "occurrence_snapshots": "hash",
    "automation_occurrences": "id",
    "runs": "id",
    "run_bodies": "run_id",
    "publications": "id",
}
LOCAL_META_KEYS = {
    "appearance",
    "automation_schema_version",
    "interface_language",
    "last_active_project",
    "liquid_glass",
    "max_concurrent_automations",
    "opencode_path",
    "recovery_snapshot",
}
COLLECTION_META_KEYS = {"topics", "research_requests", "publications"}
RUN_LOG_PREFIXES = (
    "[error]",
    "[stream error]",
    "[stderr]",
    "[retry]",
    "[fallback]",
    "[browser]",
    "[browser-handoff]",
    "[research]",
    "[automation]",
    "[process]",
    "[interrupted]",
    "[recovery]",
    "[workspace]",
    "[run]",
)
MAX_RUN_LOGS = 16
MAX_LOG_CHARS = 500
MAX_BATCH_ROWS = 50
MAX_BATCH_BYTES = 400 * 1024
MAX_ROW_BYTES = 900 * 1024
MAX_ATTACHMENT_BYTES = 25 * 1024 * 1024
MAX_VERIFY_WORKERS = 12
BROWSER_HANDOFF_LOG = (
    "[browser-handoff] Browser control remains with the user; "
    "continue research without browser access."
)
STAGE_ORDINALS = {
    "backlog": 0,
    "inprogress": 1,
    "planned": 1,
    "todo": 1,
    "review": 2,
    "inreview": 2,
    "done": 3,
    "cancelled": 4,
    "canceled": 4,
}


class MigrationError(RuntimeError):
    """A migration input, transport, or verification failure."""


@dataclass(frozen=True)
class AttachmentFile:
    relative_path: str
    source: Path
    sha256: str
    size: int
    media_type: str
    extension: str


@dataclass
class MigrationPlan:
    schema_version: int
    tables: dict[str, list[dict[str, Any]]]
    attachments: list[AttachmentFile]

    def table_bytes(self, table: str) -> int:
        payload_key = "body" if table == "run_bodies" else "payload"
        return sum(
            len(str(row[payload_key]).encode("utf-8"))
            for row in self.tables[table]
        )

    def summary(self) -> dict[str, Any]:
        return {
            "schema_version": self.schema_version,
            "tables": {
                table: {
                    "rows": len(self.tables[table]),
                    "payload_bytes": self.table_bytes(table),
                }
                for table in TABLES
            },
            "attachments": {
                "rows": len(self.attachments),
                "bytes": sum(item.size for item in self.attachments),
            },
        }


def compact_json(value: Any) -> str:
    return json.dumps(value, ensure_ascii=False, separators=(",", ":"))


def normalize_relative(value: str) -> str:
    value = value.replace("\\", "/")
    while value.startswith("./"):
        value = value[2:]
    return value


def hash_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        while chunk := source.read(1024 * 1024):
            digest.update(chunk)
    return digest.hexdigest()


def discover_attachments(workspace_root: Path) -> list[AttachmentFile]:
    directory = workspace_root / "attachments"
    if not directory.exists():
        return []
    files: list[AttachmentFile] = []
    for source in sorted(directory.rglob("*")):
        if not source.is_file():
            continue
        size = source.stat().st_size
        if size > MAX_ATTACHMENT_BYTES:
            raise MigrationError(
                f"Attachment exceeds the 25 MiB limit: {source.name}"
            )
        relative = normalize_relative(source.relative_to(workspace_root).as_posix())
        media_type = mimetypes.guess_type(source.name)[0] or "application/octet-stream"
        extension = source.suffix.lower().lstrip(".") or "bin"
        files.append(
            AttachmentFile(
                relative_path=relative,
                source=source,
                sha256=hash_file(source),
                size=size,
                media_type=media_type,
                extension=extension,
            )
        )
    return files


def sanitize_value(
    value: Any,
    roots: tuple[Path, ...],
    attachments: dict[str, AttachmentFile],
    referenced: set[str],
) -> Any:
    if isinstance(value, str):
        for root in roots:
            root_text = str(root)
            if value == root_text:
                return "."
            prefix = root_text + os.sep
            if value.startswith(prefix):
                return value[len(prefix) :]
        return value
    if isinstance(value, list):
        return [
            sanitize_value(item, roots, attachments, referenced) for item in value
        ]
    if not isinstance(value, dict):
        return value

    result = {
        key: sanitize_value(item, roots, attachments, referenced)
        for key, item in value.items()
    }
    relative = result.get("relative_path")
    if isinstance(relative, str) and all(
        field in result for field in ("relative_path", "name", "media_type", "size")
    ):
        normalized = normalize_relative(relative)
        referenced.add(normalized)
        attachment = attachments.get(normalized)
        if attachment is None:
            raise MigrationError(
                f"Referenced attachment is missing from the workspace: {normalized}"
            )
        result["relative_path"] = normalized
        result["content_sha256"] = attachment.sha256
        result["size"] = attachment.size
        if not result.get("media_type"):
            result["media_type"] = attachment.media_type
    return result


MODEL_UNAVAILABLE_TERMS = (
    "provider.free-limit",
    "freeusagelimiterror",
    "free usage limit",
    "insufficient_quota",
    "insufficient credit",
    "insufficient balance",
    "quota exceeded",
    "billing limit",
    "rate limit",
    "rate_limit",
    "too many requests",
    "timeout",
    "timed out",
    "connection refused",
    "connection reset",
    "network",
    "dns",
    "failed to fetch",
    "error sending request",
    "overloaded",
    "service unavailable",
    "model not found",
    "unknown model",
    "invalid model",
    "model unavailable",
    "model is not available",
)


def _status_code_from_json(value: Any) -> int | None:
    if isinstance(value, dict):
        for key in ("status", "statusCode", "status_code"):
            raw = value.get(key)
            if isinstance(raw, int) and not isinstance(raw, bool):
                return raw
        for nested in value.values():
            found = _status_code_from_json(nested)
            if found is not None:
                return found
    elif isinstance(value, list):
        for item in value:
            found = _status_code_from_json(item)
            if found is not None:
                return found
    return None


def is_model_unavailable_log(line: str) -> bool:
    if line.startswith("[error] [validation] "):
        return False
    lowered = line.lower()
    if any(term in lowered for term in MODEL_UNAVAILABLE_TERMS):
        return True
    payload = line
    for prefix in ("[error]", "[stream error]"):
        if payload.startswith(prefix):
            payload = payload[len(prefix) :]
            break
    payload = payload.strip()
    try:
        parsed = json.loads(payload)
    except Exception:
        return False
    code = _status_code_from_json(parsed)
    return code in (404, 408, 429, 504) or (code is not None and 500 <= code < 600)


def is_protected_log(line: str) -> bool:
    return (
        line == BROWSER_HANDOFF_LOG
        or line.startswith("[research] Regenerating report from run #")
        or line.startswith("[error] [validation] ")
        or is_model_unavailable_log(line)
    )


def slim_logs(lines: Any) -> list[str]:
    if not isinstance(lines, list):
        return []
    result: list[str] = []
    for raw in lines:
        if not isinstance(raw, str):
            continue
        line = raw.strip()
        if not line.startswith(RUN_LOG_PREFIXES):
            continue
        result.append(line[:MAX_LOG_CHARS])
        while len(result) > MAX_RUN_LOGS:
            evict = next(
                (index for index, item in enumerate(result) if not is_protected_log(item)),
                0,
            )
            result.pop(evict)
    return result


def retains_run_prompt(
    payload: dict[str, Any], latest_run_id: int | None = None
) -> bool:
    """Match AgentRun::retains_prompt: keep only prompts still needed at runtime."""
    status = str(payload.get("status") or "")
    if status == "Succeeded":
        kind = payload.get("research_kind")
        if isinstance(kind, dict):
            kind = next(iter(kind), None)
        return str(kind or "").lower() == "advise"
    if status == "Failed":
        if payload.get("project_plan") is not None:
            return False
        attempt = payload.get("auto_retry_attempt")
        attempt = attempt if isinstance(attempt, int) else 0
        return attempt < MAX_AUTO_RETRIES and payload.get("id") == latest_run_id
    return status not in {"Cancelled", "Stale", "Blocked", "Simulated"}


def canonical_snapshot_hash(snapshot: Any) -> str:
    payload = json.dumps(
        snapshot,
        ensure_ascii=False,
        separators=(",", ":"),
        sort_keys=True,
    )
    return hashlib.sha256(payload.encode("utf-8")).hexdigest()


def occurrence_activity(payload: dict[str, Any]) -> tuple[int, int]:
    candidates = (
        ("retry_requested_at", 4),
        ("actual_started_at", 3),
        ("requested_at", 2),
        ("scheduled_for", 1),
    )
    for key, rank in candidates:
        value = payload.get(key)
        if isinstance(value, int):
            return value, rank
    reference = payload.get("reference_time", 0)
    return (reference if isinstance(reference, int) else 0), 0


def stage_ordinal(value: Any) -> int:
    if isinstance(value, int):
        return value
    normalized = "".join(
        character
        for character in str(value).lower()
        if character.isalnum()
    )
    try:
        return STAGE_ORDINALS[normalized]
    except KeyError as error:
        raise MigrationError(f"Unknown stage value: {value}") from error


def read_json_rows(
    connection: sqlite3.Connection,
    table: str,
) -> list[dict[str, Any]]:
    rows = connection.execute(
        f"SELECT position, payload FROM {table} ORDER BY position"
    ).fetchall()
    result = []
    for position, payload in rows:
        result.append(
            {"position": int(position), "payload": json.loads(payload)}
        )
    return result


def read_v3(
    connection: sqlite3.Connection,
) -> tuple[
    dict[str, Any],
    dict[str, list[dict[str, Any]]],
    dict[int, str],
    list[dict[str, Any]],
]:
    row = connection.execute(
        "SELECT payload FROM workspace WHERE id=1"
    ).fetchone()
    if row is None:
        raise MigrationError("The v3 workspace metadata row is missing")
    metadata = json.loads(row[0])
    objects = {
        table: read_json_rows(connection, table)
        for table in (
            "projects",
            "tasks",
            "policies",
            "automations",
            "automation_occurrences",
            "runs",
        )
    }
    run_bodies: dict[int, str] = {}
    for item in objects["runs"]:
        payload = item["payload"]
        output = payload.pop("output", "")
        if isinstance(output, str) and output:
            run_bodies[int(payload["id"])] = output
    snapshots: list[dict[str, Any]] = []
    for item in objects["automation_occurrences"]:
        payload = item["payload"]
        snapshot = payload.pop("snapshot", None)
        if snapshot is not None:
            item["snapshot"] = snapshot
    return metadata, objects, run_bodies, snapshots


def read_v4(
    connection: sqlite3.Connection,
) -> tuple[
    dict[str, Any],
    dict[str, list[dict[str, Any]]],
    dict[int, str],
    list[dict[str, Any]],
]:
    metadata: dict[str, Any] = {}
    for key, payload in connection.execute("SELECT key, payload FROM meta"):
        metadata[str(key)] = json.loads(payload)
    objects: dict[str, list[dict[str, Any]]] = {}
    for table in ("projects", "tasks", "automations", "runs"):
        objects[table] = read_json_rows(connection, table)
    objects["policies"] = [
        {
            "position": int(position),
            "stage": int(stage),
            "payload": json.loads(payload),
        }
        for position, stage, payload in connection.execute(
            "SELECT position, stage, payload FROM policies ORDER BY position"
        )
    ]
    occurrences = []
    for row in connection.execute(
        "SELECT position, id, automation_id, status, unread, activity_utc, "
        "activity_rank, activity_seq, reference_time, trigger_key, "
        "snapshot_hash, payload FROM automation_occurrences ORDER BY position"
    ):
        occurrences.append(
            {
                "position": int(row[0]),
                "id": int(row[1]),
                "automation_id": int(row[2]),
                "status": row[3],
                "unread": int(row[4]),
                "activity_utc": int(row[5]),
                "activity_rank": int(row[6]),
                "activity_seq": int(row[7]),
                "reference_time": int(row[8]),
                "trigger_key": row[9],
                "snapshot_hash": row[10],
                "payload": json.loads(row[11]),
            }
        )
    objects["automation_occurrences"] = occurrences
    run_bodies = {
        int(run_id): str(body)
        for run_id, body in connection.execute(
            "SELECT run_id, body FROM run_bodies ORDER BY run_id"
        )
    }
    snapshots = [
        {"hash": str(value_hash), "payload": str(payload), "refs": int(refs)}
        for value_hash, payload, refs in connection.execute(
            "SELECT hash, payload, refs FROM occurrence_snapshots ORDER BY hash"
        )
    ]
    return metadata, objects, run_bodies, snapshots


@contextmanager
def workspace_lock(db_path: Path, *, create: bool = False):
    """Refuse to migrate while the desktop app holds the workspace lock."""

    lock_path = db_path.with_name("workspace.lock")
    if not lock_path.is_file() and not create:
        yield
        return
    handle = lock_path.open("a+")
    try:
        fcntl.flock(handle.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError as error:
        handle.close()
        raise MigrationError(
            f"Workspace is open in a running app ({lock_path}); quit the app before migrating."
        ) from error
    try:
        yield
    finally:
        fcntl.flock(handle.fileno(), fcntl.LOCK_UN)
        handle.close()


def build_plan(
    db_path: Path, workspace_root: Path, *, check_lock: bool = True
) -> MigrationPlan:
    if check_lock:
        with workspace_lock(db_path, create=False):
            return build_plan(db_path, workspace_root, check_lock=False)
    if not db_path.is_file():
        raise MigrationError(f"Workspace database does not exist: {db_path}")
    roots = []
    for candidate in (workspace_root, workspace_root.resolve()):
        if candidate.is_absolute() and candidate not in roots:
            roots.append(candidate)
    workspace_root = workspace_root.resolve()
    root_tuple = tuple(roots)
    uri = f"file:{urllib.parse.quote(str(db_path.resolve()))}?mode=ro"
    connection = sqlite3.connect(uri, uri=True)
    connection.row_factory = sqlite3.Row
    connection.execute("PRAGMA query_only=ON")
    try:
        version = int(connection.execute("PRAGMA user_version").fetchone()[0])
        if version not in (3, 4):
            raise MigrationError(
                f"Unsupported workspace schema version {version}; expected 3 or 4"
            )
        if version == 3:
            metadata, objects, run_bodies, snapshots = read_v3(connection)
        else:
            metadata, objects, run_bodies, snapshots = read_v4(connection)
    finally:
        connection.close()

    # Automations remain device-local in local SQLite; strip all automation
    # data before resolving referenced attachments or building remote rows.
    auto_project_ids = {
        int(item["payload"]["id"])
        for item in objects["projects"]
        if str(item["payload"].get("kind") or "").lower() == "automation"
    }
    raw_topics = metadata.get("topics")
    if isinstance(raw_topics, list):
        auto_topic_ids = {
            int(item["id"])
            for item in raw_topics
            if item.get("automation_id") is not None
            or int(item.get("project_id") or 0) in auto_project_ids
        }
        metadata["topics"] = [
            item for item in raw_topics if int(item["id"]) not in auto_topic_ids
        ]
    else:
        auto_topic_ids = set()

    raw_requests = metadata.get("research_requests")
    if isinstance(raw_requests, list):
        auto_request_ids = {
            int(item["id"])
            for item in raw_requests
            if item.get("automation_id") is not None
            or int(item.get("project_id") or 0) in auto_project_ids
            or item.get("topic_id") in auto_topic_ids
        }
        auto_planning_run_ids = {
            int(item["planning_run_id"])
            for item in raw_requests
            if int(item["id"]) in auto_request_ids
            and item.get("planning_run_id") is not None
        }
        metadata["research_requests"] = [
            item
            for item in raw_requests
            if int(item["id"]) not in auto_request_ids
        ]
    else:
        auto_request_ids = set()
        auto_planning_run_ids = set()

    auto_task_ids = {
        int(item["payload"]["id"])
        for item in objects["tasks"]
        if item["payload"].get("automation_id") is not None
        or int(item["payload"].get("project_id") or 0) in auto_project_ids
        or item["payload"].get("topic_id") in auto_topic_ids
    }

    def is_automation_run(payload: dict[str, Any]) -> bool:
        if payload.get("automation_occurrence_id") is not None:
            return True
        owner = payload.get("planning_owner")
        if isinstance(owner, dict) and (
            owner.get("automation_id") is not None
            or owner.get("request_id") in auto_request_ids
        ):
            return True
        if payload.get("project_plan") in auto_project_ids:
            return True
        if (
            payload.get("project_plan") is None
            and int(payload.get("task_id") or 0) in auto_task_ids
        ):
            return True
        return int(payload.get("id") or 0) in auto_planning_run_ids

    objects["projects"] = [
        item
        for item in objects["projects"]
        if int(item["payload"]["id"]) not in auto_project_ids
    ]
    objects["tasks"] = [
        item
        for item in objects["tasks"]
        if int(item["payload"]["id"]) not in auto_task_ids
    ]
    objects["runs"] = [
        item for item in objects["runs"] if not is_automation_run(item["payload"])
    ]
    kept_run_ids = {int(item["payload"]["id"]) for item in objects["runs"]}
    run_bodies = {
        run_id: body
        for run_id, body in run_bodies.items()
        if run_id in kept_run_ids
    }
    objects["automations"] = []
    objects["automation_occurrences"] = []
    snapshots = []

    raw_publications = metadata.get("publications")
    if isinstance(raw_publications, list):
        metadata["publications"] = [
            item
            for item in raw_publications
            if item.get("topic") not in auto_topic_ids
        ]
    raw_jobs = metadata.get("notification_jobs")
    if isinstance(raw_jobs, list):
        metadata["notification_jobs"] = [
            item
            for item in raw_jobs
            if item.get("occurrence") is None
            and item.get("topic") not in auto_topic_ids
        ]
    for key in list(metadata.keys()):
        if key.startswith("request_plan:"):
            parts = key.split(":")
            if len(parts) == 3 and parts[1].isdigit() and int(parts[1]) in auto_request_ids:
                metadata.pop(key, None)

    attachments = discover_attachments(workspace_root)
    attachment_map = {item.relative_path: item for item in attachments}
    referenced: set[str] = set()
    metadata = sanitize_value(
        metadata, root_tuple, attachment_map, referenced
    )
    objects = sanitize_value(
        objects, root_tuple, attachment_map, referenced
    )
    for row in snapshots:
        raw_payload = row.get("payload")
        if isinstance(raw_payload, str):
            try:
                parsed = json.loads(raw_payload)
            except json.JSONDecodeError:
                parsed = None
            if parsed is not None:
                sanitized_snapshot = sanitize_value(
                    parsed, root_tuple, attachment_map, referenced
                )
                row["payload"] = compact_json(sanitized_snapshot)
    referenced_attachments = [
        item for item in attachments if item.relative_path in referenced
    ]

    collections = {
        key: metadata.pop(key, [])
        for key in COLLECTION_META_KEYS
    }
    meta_rows = []
    for key, value in sorted(metadata.items()):
        if key in LOCAL_META_KEYS or key in COLLECTION_META_KEYS:
            continue
        meta_rows.append({"key": key, "payload": compact_json(value)})

    project_rows = []
    for item in objects["projects"]:
        payload = item["payload"]
        project_rows.append(
            {
                "position": item["position"],
                "id": int(payload["id"]),
                "kind": str(payload.get("kind") or "user"),
                "payload": compact_json(payload),
            }
        )

    topic_rows = []
    for position, payload in enumerate(collections["topics"]):
        topic_rows.append(
            {
                "position": position,
                "id": int(payload["id"]),
                "project_id": int(payload["project_id"]),
                "payload": compact_json(payload),
            }
        )

    request_rows = []
    for position, payload in enumerate(collections["research_requests"]):
        request_rows.append(
            {
                "position": position,
                "id": int(payload["id"]),
                "owner_key": f"project:{int(payload['project_id'])}",
                "payload": compact_json(payload),
            }
        )

    task_rows = []
    for item in objects["tasks"]:
        payload = item["payload"]
        task_rows.append(
            {
                "position": item["position"],
                "id": int(payload["id"]),
                "project_id": int(payload["project_id"]),
                "topic_id": payload.get("topic_id"),
                "stage": str(payload.get("stage") or "Backlog"),
                "archived": int(bool(payload.get("archived"))),
                "automation_id": payload.get("automation_id"),
                "payload": compact_json(payload),
            }
        )

    policy_rows = []
    policy_index_by_stage: dict[int, int] = {}
    for item in objects["policies"]:
        payload = item["payload"]
        original_stage = payload.get("stage")
        stage = (
            int(item["stage"])
            if "stage" in item
            else stage_ordinal(original_stage)
        )
        row = {
            "position": item["position"],
            "stage": stage,
            "payload": compact_json(payload),
        }
        if stage not in policy_index_by_stage:
            policy_index_by_stage[stage] = len(policy_rows)
            policy_rows.append(row)
            continue
        if str(original_stage).lower() not in ("planned", "todo"):
            policy_rows[policy_index_by_stage[stage]] = row

    automation_rows = []
    for item in objects["automations"]:
        payload = item["payload"]
        automation_rows.append(
            {
                "position": item["position"],
                "id": int(payload["id"]),
                "project_id": int(payload["project_id"]),
                "status": str(payload.get("status") or "draft"),
                "updated_at": int(payload.get("updated_at") or 0),
                "payload": compact_json(payload),
            }
        )

    occurrence_rows = []
    snapshot_by_hash = {row["hash"]: row for row in snapshots}
    for item in objects["automation_occurrences"]:
        payload = item["payload"]
        snapshot = item.get("snapshot")
        if snapshot is not None:
            snapshot_hash = canonical_snapshot_hash(snapshot)
            snapshot_by_hash.setdefault(
                snapshot_hash,
                {
                    "hash": snapshot_hash,
                    "payload": compact_json(snapshot),
                    "refs": 0,
                },
            )
            snapshot_by_hash[snapshot_hash]["refs"] += 1
        else:
            snapshot_hash = str(item.get("snapshot_hash") or "")
        activity_utc, activity_rank = occurrence_activity(payload)
        occurrence_rows.append(
            {
                "position": item["position"],
                "id": int(payload["id"]),
                "automation_id": int(payload["automation_id"]),
                "status": str(payload.get("status") or item.get("status") or ""),
                "unread": int(bool(payload.get("unread", item.get("unread", 0)))),
                "activity_utc": int(item.get("activity_utc", activity_utc)),
                "activity_rank": int(item.get("activity_rank", activity_rank)),
                "activity_seq": int(
                    item.get("activity_seq", item["position"] + 1)
                ),
                "reference_time": int(payload.get("reference_time") or 0),
                "trigger_key": str(payload.get("trigger_key") or ""),
                "snapshot_hash": snapshot_hash,
                "payload": compact_json(payload),
            }
        )

    latest_run_by_task: dict[int, tuple[int, int]] = {}
    for item in objects["runs"]:
        payload = item["payload"]
        if payload.get("project_plan") is not None:
            continue
        task_id = int(payload.get("task_id") or 0)
        candidate = (int(item["position"]), int(payload.get("id") or 0))
        if candidate > latest_run_by_task.get(task_id, (-1, -1)):
            latest_run_by_task[task_id] = candidate

    run_rows = []
    for item in objects["runs"]:
        payload = item["payload"]
        payload["logs"] = slim_logs(payload.get("logs"))
        task_id = int(payload.get("task_id") or 0)
        latest_run_id = latest_run_by_task.get(task_id, (0, 0))[1]
        if not retains_run_prompt(payload, latest_run_id):
            payload.pop("prompt", None)
        payload.pop("output", None)
        research_kind = payload.get("research_kind")
        if isinstance(research_kind, dict):
            research_kind = next(iter(research_kind), None)
        if research_kind is not None and not isinstance(research_kind, str):
            research_kind = str(research_kind)
        run_id = int(payload["id"])
        body = run_bodies.get(run_id, "")
        run_rows.append(
            {
                "position": item["position"],
                "id": run_id,
                "task_id": int(payload.get("task_id") or 0),
                "occurrence_id": payload.get("automation_occurrence_id"),
                "status": str(payload.get("status") or "Queued"),
                "research_kind": research_kind,
                "has_body": int(bool(body)),
                "body_bytes": len(body.encode("utf-8")),
                "payload": compact_json(payload),
            }
        )

    body_rows = [
        {"run_id": run_id, "body": body}
        for run_id, body in sorted(run_bodies.items())
    ]
    publication_rows = []
    for position, payload in enumerate(collections["publications"]):
        publication_rows.append(
            {
                "position": position,
                "id": str(payload["id"]),
                "payload": compact_json(payload),
            }
        )
    snapshot_rows = [
        {
            "hash": row["hash"],
            "payload": row["payload"],
            "refs": int(row.get("refs", 1)),
        }
        for row in sorted(snapshot_by_hash.values(), key=lambda item: item["hash"])
    ]

    tables = {
        "meta": meta_rows,
        "projects": project_rows,
        "topics": topic_rows,
        "research_requests": request_rows,
        "tasks": task_rows,
        "policies": policy_rows,
        "automations": automation_rows,
        "occurrence_snapshots": snapshot_rows,
        "automation_occurrences": occurrence_rows,
        "runs": run_rows,
        "run_bodies": body_rows,
        "publications": publication_rows,
    }
    for table, rows in tables.items():
        key = PRIMARY_KEYS[table]
        seen: set[str] = set()
        for row in rows:
            marker = str(row[key])
            if marker in seen:
                raise MigrationError(
                    f"Duplicate {table}.{key} value in migration input: {marker}"
                )
            seen.add(marker)
    return MigrationPlan(version, tables, referenced_attachments)


def split_batches(
    rows: Iterable[dict[str, Any]],
    max_rows: int = MAX_BATCH_ROWS,
    max_bytes: int = MAX_BATCH_BYTES,
) -> Iterable[list[dict[str, Any]]]:
    batch: list[dict[str, Any]] = []
    size = 2
    for row in rows:
        encoded_size = len(compact_json(row).encode("utf-8"))
        if encoded_size > MAX_ROW_BYTES:
            raise MigrationError(
                f"One migration row is {encoded_size} bytes; the safe limit is "
                f"{MAX_ROW_BYTES} bytes"
            )
        if batch and (
            len(batch) >= max_rows or size + encoded_size + 1 > max_bytes
        ):
            yield batch
            batch = []
            size = 2
        batch.append(row)
        size += encoded_size + (1 if len(batch) > 1 else 0)
    if batch:
        yield batch


class RemoteClient:
    def __init__(self, base_url: str, token: str, timeout: float = 30.0):
        self.base_url = base_url.rstrip("/")
        self.token = token
        self.timeout = timeout

    def request(
        self,
        method: str,
        path: str,
        body: bytes | None = None,
        headers: dict[str, str] | None = None,
        accepted: tuple[int, ...] = (200,),
    ) -> tuple[int, bytes, dict[str, str]]:
        request_headers = {
            "Authorization": f"Bearer {self.token}",
            "Cache-Control": "no-store",
            "User-Agent": "wthayp-remote-migrate/1.0",
        }
        if headers:
            request_headers.update(headers)
        request = urllib.request.Request(
            self.base_url + path,
            data=body,
            method=method,
            headers=request_headers,
        )
        for attempt in range(4):
            try:
                with urllib.request.urlopen(request, timeout=self.timeout) as response:
                    status = response.status
                    payload = response.read()
                    response_headers = {
                        key.lower(): value for key, value in response.headers.items()
                    }
                    if status not in accepted:
                        raise MigrationError(
                            f"{method} {path} returned HTTP {status}: "
                            f"{payload[:300].decode('utf-8', 'replace')}"
                        )
                    return status, payload, response_headers
            except urllib.error.HTTPError as error:
                payload = error.read()
                if (error.code in (429, 500, 502, 503, 504) or 520 <= error.code <= 526) and attempt < 3:
                    time.sleep(2**attempt)
                    continue
                if error.code in accepted:
                    return error.code, payload, {
                        key.lower(): value for key, value in error.headers.items()
                    }
                raise MigrationError(
                    f"{method} {path} returned HTTP {error.code}: "
                    f"{payload[:300].decode('utf-8', 'replace')}"
                ) from error
            except (urllib.error.URLError, TimeoutError) as error:
                if attempt < 3:
                    time.sleep(2**attempt)
                    continue
                raise MigrationError(f"{method} {path} failed: {error}") from error
        raise AssertionError("unreachable")

    def json(
        self,
        method: str,
        path: str,
        value: Any | None = None,
        accepted: tuple[int, ...] = (200,),
    ) -> Any:
        body = None
        headers = None
        if value is not None:
            body = compact_json(value).encode("utf-8")
            headers = {"Content-Type": "application/json"}
        _, payload, _ = self.request(method, path, body, headers, accepted)
        return json.loads(payload) if payload else None

    def head_attachment(self, sha256: str) -> bool:
        status, _, _ = self.request(
            "HEAD",
            f"/v1/attachments/{sha256}",
            accepted=(200, 404),
        )
        return status == 200

    def get_attachment(self, sha256: str) -> bytes:
        _, payload, _ = self.request(
            "GET",
            f"/v1/attachments/{sha256}",
            accepted=(200,),
        )
        return payload

    def put_attachment(self, attachment: AttachmentFile) -> None:
        data = attachment.source.read_bytes()
        self.request(
            "PUT",
            f"/v1/attachments/{attachment.sha256}",
            data,
            {
                "Content-Type": attachment.media_type,
                "Content-Length": str(len(data)),
                "X-Attachment-Ext": attachment.extension,
            },
        )


def load_remote_config(path: Path) -> tuple[str, str]:
    try:
        config = json.loads(path.read_text())
    except OSError as error:
        raise MigrationError(f"Cannot read remote config: {error}") from error
    except json.JSONDecodeError as error:
        raise MigrationError(f"Remote config is not valid JSON: {error}") from error
    base_url = config.get("api_base_url")
    token = config.get("auth_token")
    if not isinstance(base_url, str) or not base_url.startswith(("https://", "http://")):
        raise MigrationError("remote-config.json must contain a valid api_base_url")
    if not isinstance(token, str) or not token:
        raise MigrationError("remote-config.json must contain auth_token")
    return base_url, token


def upload_attachments(
    client: RemoteClient,
    attachments: list[AttachmentFile],
) -> None:
    uploaded_shas: set[str] = set()
    for index, attachment in enumerate(attachments, start=1):
        print(
            f"Attachment {index}/{len(attachments)}: "
            f"{attachment.relative_path} ({attachment.size} bytes)",
            flush=True,
        )
        if attachment.sha256 in uploaded_shas:
            print("  already uploaded in this run (duplicate hash)", flush=True)
            continue
        if client.head_attachment(attachment.sha256):
            print("  already present", flush=True)
            uploaded_shas.add(attachment.sha256)
            continue
        client.put_attachment(attachment)
        uploaded_shas.add(attachment.sha256)


def upload_tables(client: RemoteClient, plan: MigrationPlan) -> None:
    for table in TABLES:
        rows = plan.tables[table]
        batches = list(split_batches(rows))
        print(
            f"Table {table}: {len(rows)} rows in {len(batches)} batches",
            flush=True,
        )
        for batch in batches:
            client.json(
                "POST",
                "/v1/migrate/batch",
                {"table": table, "rows": batch, "bump_rev": False},
            )
    client.json(
        "POST",
        "/v1/migrate/batch",
        {"table": "meta", "rows": [], "bump_rev": True},
    )


def remote_counts(client: RemoteClient) -> dict[str, Any]:
    return client.json("GET", "/v1/migrate/verify")


def verify_remote(client: RemoteClient, plan: MigrationPlan) -> None:
    bootstrap = client.json("GET", "/v1/bootstrap")
    failures: list[str] = []
    for table in TABLES:
        if table == "run_bodies":
            continue
        local_rows = plan.tables[table]
        remote_rows = bootstrap.get(table)
        if not isinstance(remote_rows, list):
            failures.append(f"{table}: missing from bootstrap response")
            continue
        key = PRIMARY_KEYS[table]
        local = {str(row[key]): row for row in local_rows}
        remote = {}
        for row in remote_rows:
            if not isinstance(row, dict):
                continue
            remote[str(row.get(key))] = {
                field: value for field, value in row.items() if field != "rev"
            }
        if set(local) != set(remote):
            failures.append(
                f"{table}: local keys={len(local)} remote keys={len(remote)}"
            )
            continue
        for marker, expected in local.items():
            if expected != remote[marker]:
                failures.append(f"{table}: payload mismatch for {marker}")
                break
    summary = remote_counts(client)
    expected_bodies = len(plan.tables["run_bodies"])
    actual_bodies = int(
        summary.get("tables", {}).get("run_bodies", {}).get("rows", -1)
    )
    if expected_bodies != actual_bodies:
        failures.append(
            f"run_bodies: local rows={expected_bodies} remote rows={actual_bodies}"
        )
    bodies = plan.tables["run_bodies"]
    if bodies:
        with ThreadPoolExecutor(
            max_workers=min(MAX_VERIFY_WORKERS, len(bodies))
        ) as executor:
            futures = {
                executor.submit(
                    client.json,
                    "GET",
                    f"/v1/runs/{int(row['run_id'])}/body",
                ): row
                for row in bodies
            }
            for index, future in enumerate(as_completed(futures), start=1):
                row = futures[future]
                try:
                    remote = future.result()
                except MigrationError as error:
                    failures.append(
                        f"run_bodies: fetch failed for {row['run_id']}: {error}"
                    )
                    continue
                if remote.get("body") != row["body"]:
                    failures.append(
                        f"run_bodies: body mismatch for {row['run_id']}"
                    )
                if index % 50 == 0:
                    print(
                        f"Verified run bodies: {index}/{len(bodies)}",
                        flush=True,
                    )
    unique_attachments: dict[str, AttachmentFile] = {}
    for attachment in plan.attachments:
        unique_attachments.setdefault(attachment.sha256, attachment)
    expected_attachments = len(unique_attachments)
    actual_attachments = int(summary.get("attachments", {}).get("rows", -1))
    if expected_attachments != actual_attachments:
        failures.append(
            "attachments: "
            f"local rows={expected_attachments} remote rows={actual_attachments}"
        )
    for sha256, attachment in unique_attachments.items():
        if not client.head_attachment(sha256):
            failures.append(
                f"attachments: missing R2 object {attachment.relative_path}"
            )
            continue
        try:
            remote_bytes = client.get_attachment(sha256)
        except MigrationError as error:
            failures.append(
                f"attachments: download failed for {attachment.relative_path}: {error}"
            )
            continue
        local_bytes = attachment.source.read_bytes()
        if remote_bytes != local_bytes:
            failures.append(
                f"attachments: byte mismatch for {attachment.relative_path}"
            )
    if int(summary.get("server_rev", 0)) < 1:
        failures.append("server_rev was not advanced by the migration")
    if failures:
        raise MigrationError("Remote verification failed:\n- " + "\n- ".join(failures))
    print(
        "Remote verification passed: exact rows, payloads, bodies, and attachments",
        flush=True,
    )


def remote_is_empty(client: RemoteClient) -> bool:
    bootstrap = client.json("GET", "/v1/bootstrap")
    for table in TABLES:
        if table == "run_bodies":
            continue
        if bootstrap.get(table):
            return False
    summary = remote_counts(client)
    if int(summary.get("tables", {}).get("run_bodies", {}).get("rows", 0)):
        return False
    return int(summary.get("attachments", {}).get("rows", 0)) == 0


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description=(
            "Plan and optionally upload a local workspace to the remote Worker. "
            "The default mode is a read-only dry run."
        )
    )
    parser.add_argument("--db", type=Path, required=True)
    parser.add_argument("--workspace-root", type=Path, required=True)
    parser.add_argument("--config", type=Path, default=DEFAULT_CONFIG)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--dry-run", action="store_true")
    mode.add_argument("--apply", action="store_true")
    mode.add_argument("--verify-only", action="store_true")
    parser.add_argument(
        "--resume",
        action="store_true",
        help="allow applying into a non-empty remote workspace with upserts",
    )
    return parser.parse_args(argv)


def main(argv: list[str]) -> int:
    args = parse_args(argv)
    db_path = args.db.resolve()
    with workspace_lock(db_path, create=args.apply):
        plan = build_plan(
            db_path, args.workspace_root, check_lock=False
        )
        print(json.dumps(plan.summary(), indent=2, ensure_ascii=False))
        if not args.apply and not args.verify_only:
            print("Dry run only; no remote request was made.")
            return 0

        base_url, token = load_remote_config(args.config)
        client = RemoteClient(base_url, token)
        if args.verify_only:
            verify_remote(client, plan)
            return 0
        if not args.resume and not remote_is_empty(client):
            raise MigrationError(
                "Remote workspace is not empty; use --resume only for the same "
                "idempotent migration"
            )
        upload_attachments(client, plan.attachments)
        upload_tables(client, plan)
        verify_remote(client, plan)
        return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main(sys.argv[1:]))
    except MigrationError as error:
        print(f"error: {error}", file=sys.stderr)
        raise SystemExit(1) from error
