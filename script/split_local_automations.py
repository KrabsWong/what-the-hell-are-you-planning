#!/usr/bin/env python3
"""Export remote automations into device-local SQLite and prune remote D1."""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import sqlite3
import sys
import time
import urllib.parse
from concurrent.futures import ThreadPoolExecutor, as_completed
from dataclasses import dataclass
from pathlib import Path
from typing import Any

SCRIPT_DIR = Path(__file__).resolve().parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

from migrate_remote_db import (  # noqa: E402
    DEFAULT_CONFIG,
    MAX_VERIFY_WORKERS,
    MigrationError,
    RemoteClient,
    canonical_snapshot_hash,
    compact_json,
    occurrence_activity,
    workspace_lock,
)

SCHEMA_VERSION = 4
PRUNE_BATCH_SIZE = 25

LOCAL_SCHEMA_SQL = """
CREATE TABLE database_identity (
    id INTEGER PRIMARY KEY CHECK(id=1),
    incarnation INTEGER NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE TABLE meta (
    key TEXT PRIMARY KEY,
    payload TEXT NOT NULL
);
CREATE TABLE commits (
    generation INTEGER PRIMARY KEY,
    workspace INTEGER NOT NULL,
    base INTEGER NOT NULL,
    intent_hash TEXT NOT NULL,
    effects TEXT NOT NULL,
    committed_at INTEGER NOT NULL
);
CREATE TABLE tasks (
    position INTEGER PRIMARY KEY,
    id INTEGER NOT NULL UNIQUE,
    project_id INTEGER NOT NULL,
    topic_id INTEGER,
    stage TEXT NOT NULL,
    archived INTEGER NOT NULL,
    automation_id INTEGER,
    payload TEXT NOT NULL
);
CREATE INDEX idx_tasks_project ON tasks(project_id, stage, archived);
CREATE TABLE projects (
    position INTEGER PRIMARY KEY,
    id INTEGER NOT NULL UNIQUE,
    kind TEXT NOT NULL,
    payload TEXT NOT NULL
);
CREATE TABLE policies (
    position INTEGER PRIMARY KEY,
    stage INTEGER NOT NULL UNIQUE,
    payload TEXT NOT NULL
);
CREATE TABLE automations (
    position INTEGER PRIMARY KEY,
    id INTEGER NOT NULL UNIQUE,
    project_id INTEGER NOT NULL,
    status TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    payload TEXT NOT NULL
);
CREATE TABLE runs (
    position INTEGER PRIMARY KEY,
    id INTEGER NOT NULL UNIQUE,
    task_id INTEGER NOT NULL,
    occurrence_id INTEGER,
    status TEXT NOT NULL,
    research_kind TEXT,
    has_body INTEGER NOT NULL,
    body_bytes INTEGER NOT NULL,
    payload TEXT NOT NULL
);
CREATE INDEX idx_runs_task ON runs(task_id, status);
CREATE INDEX idx_runs_occurrence ON runs(occurrence_id);
CREATE TABLE run_bodies (
    run_id INTEGER PRIMARY KEY,
    body TEXT NOT NULL
);
CREATE TABLE occurrence_snapshots (
    hash TEXT PRIMARY KEY,
    payload TEXT NOT NULL,
    refs INTEGER NOT NULL
);
CREATE TABLE automation_occurrences (
    position INTEGER PRIMARY KEY,
    id INTEGER NOT NULL UNIQUE,
    automation_id INTEGER NOT NULL,
    status TEXT NOT NULL,
    unread INTEGER NOT NULL,
    activity_utc INTEGER NOT NULL,
    activity_rank INTEGER NOT NULL,
    activity_seq INTEGER NOT NULL,
    reference_time INTEGER NOT NULL,
    trigger_key TEXT NOT NULL,
    snapshot_hash TEXT NOT NULL,
    payload TEXT NOT NULL
);
CREATE UNIQUE INDEX idx_occ_trigger ON automation_occurrences(automation_id, trigger_key);
CREATE INDEX idx_occ_activity ON automation_occurrences(activity_utc DESC, activity_rank DESC, id DESC);
CREATE INDEX idx_occ_auto_activity ON automation_occurrences(automation_id, activity_utc DESC, activity_rank DESC, id DESC);
CREATE INDEX idx_occ_auto_unread ON automation_occurrences(automation_id) WHERE unread = 1;
CREATE INDEX idx_occ_unread ON automation_occurrences(unread) WHERE unread = 1;
"""

DEFAULT_RESEARCH_CONFIG = {
    "default_agent": "OpenCode",
    "fallback_agent": "OpenCode",
    "fallback_model": "",
    "codex_path": "",
    "agents": [None, None, None, None],
    "models": ["", "", "", ""],
    "ego_path": "",
    "ego_lite_enabled": False,
    "output_language": "auto",
}

DEFAULT_PUBLISHING_CONFIG = {
    "repository": "",
    "branch": "main",
    "base_url": "",
    "automatic": False,
}

DEFAULT_NOTIFICATION_CONFIG = {
    "enabled": False,
    "destination": "",
}

DEFAULT_SCALAR_META: dict[str, Any] = {
    "opencode_path": "",
    "default_model": "",
    "model_profiles": [],
    "active_model_profile": None,
    "max_concurrent_runs": 2,
    "max_concurrent_automations": 2,
    "research_config": DEFAULT_RESEARCH_CONFIG,
    "appearance": "light",
    "liquid_glass": False,
    "interface_language": "english",
    "last_active_project": None,
    "automation_schema_version": 1,
    "report_publishing": DEFAULT_PUBLISHING_CONFIG,
    "notification_config": DEFAULT_NOTIFICATION_CONFIG,
    "recovery_snapshot": "",
}


@dataclass(frozen=True)
class RemoteConfigInfo:
    api_base_url: str
    auth_token: str
    device_id: int
    data_dir: Path | None


def load_remote_config_info(path: Path) -> RemoteConfigInfo:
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
    device_id = int(config.get("device_id") or 1)
    if device_id < 1:
        device_id = 1
    local_dir = config.get("local_workspace_dir")
    data_dir = (
        Path(local_dir.strip()) / "workspace"
        if isinstance(local_dir, str) and local_dir.strip()
        else None
    )
    return RemoteConfigInfo(
        api_base_url=base_url,
        auth_token=token,
        device_id=device_id,
        data_dir=data_dir,
    )


def id_bucket(entity_id: int) -> str:
    if entity_id < 10_000:
        return "<10000"
    if entity_id < 1_048_576:
        return "10000..1048575"
    return ">=2^20 (remote)"


def parse_meta_map(bootstrap: dict[str, Any]) -> dict[str, Any]:
    meta: dict[str, Any] = {}
    for row in bootstrap.get("meta") or []:
        key = row.get("key")
        if not isinstance(key, str):
            continue
        raw = row.get("payload", "null")
        try:
            meta[key] = json.loads(raw)
        except json.JSONDecodeError:
            meta[key] = raw
    return meta


def parse_table_payloads(
    bootstrap: dict[str, Any], table: str
) -> list[tuple[dict[str, Any], dict[str, Any]]]:
    rows = list(bootstrap.get(table) or [])
    rows.sort(key=lambda item: (int(item.get("position") or 0), str(item.get("id") or "")))
    result: list[tuple[dict[str, Any], dict[str, Any]]] = []
    for row in rows:
        raw = row.get("payload")
        payload = json.loads(raw) if isinstance(raw, str) else dict(row)
        result.append((row, payload))
    return result


def collect_attachments(value: Any, found: dict[str, dict[str, Any]]) -> None:
    if isinstance(value, list):
        for item in value:
            collect_attachments(item, found)
        return
    if not isinstance(value, dict):
        return
    relative = value.get("relative_path")
    sha = value.get("content_sha256")
    if (
        isinstance(relative, str)
        and isinstance(sha, str)
        and len(sha) == 64
        and all(field in value for field in ("relative_path", "name", "media_type", "size"))
    ):
        found[relative] = value
    for nested in value.values():
        collect_attachments(nested, found)


def select_automation_ids(
    automations: list[tuple[dict[str, Any], dict[str, Any]]],
    *,
    explicit_ids: list[int] | None,
    min_id: int | None,
    max_id: int | None,
    include_all: bool,
) -> set[int]:
    available = {int(payload["id"]) for _, payload in automations}
    if include_all:
        return available
    if explicit_ids is not None:
        missing = sorted(set(explicit_ids) - available)
        if missing:
            raise MigrationError(
                f"Requested automation IDs not found in remote workspace: {missing}"
            )
        return set(explicit_ids)
    if min_id is not None or max_id is not None:
        selected = set()
        for aid in available:
            if min_id is not None and aid < min_id:
                continue
            if max_id is not None and aid > max_id:
                continue
            selected.add(aid)
        return selected
    return set()


@dataclass
class ExportSelection:
    automations: list[tuple[dict[str, Any], dict[str, Any]]]
    occurrences: list[tuple[dict[str, Any], dict[str, Any]]]
    snapshots: list[dict[str, Any]]
    projects: list[tuple[dict[str, Any], dict[str, Any]]]
    topics: list[dict[str, Any]]
    requests: list[dict[str, Any]]
    tasks: list[tuple[dict[str, Any], dict[str, Any]]]
    runs: list[tuple[dict[str, Any], dict[str, Any]]]
    publications: list[dict[str, Any]]
    notification_jobs: list[dict[str, Any]]
    plan_mappings: dict[str, Any]
    meta_map: dict[str, Any]
    non_auto_ids: dict[str, set[Any]]


def build_export_selection(
    bootstrap: dict[str, Any],
    *,
    explicit_ids: list[int] | None,
    min_id: int | None,
    max_id: int | None,
    include_all: bool,
) -> ExportSelection:
    meta_map = parse_meta_map(bootstrap)
    projects = parse_table_payloads(bootstrap, "projects")
    topics = parse_table_payloads(bootstrap, "topics")
    requests = parse_table_payloads(bootstrap, "research_requests")
    tasks = parse_table_payloads(bootstrap, "tasks")
    automations = parse_table_payloads(bootstrap, "automations")
    occurrences = parse_table_payloads(bootstrap, "automation_occurrences")
    runs = parse_table_payloads(bootstrap, "runs")
    publications = parse_table_payloads(bootstrap, "publications")
    raw_snapshots = {
        str(row["hash"]): dict(row)
        for row in (bootstrap.get("occurrence_snapshots") or [])
        if isinstance(row.get("hash"), str)
    }

    auto_project_ids = {
        int(payload["id"])
        for row, payload in projects
        if str(row.get("kind") or payload.get("kind") or "").lower() == "automation"
    }
    selected_auto_ids = select_automation_ids(
        automations,
        explicit_ids=explicit_ids,
        min_id=min_id,
        max_id=max_id,
        include_all=include_all,
    )

    selected_automations = [
        item for item in automations if int(item[1]["id"]) in selected_auto_ids
    ]
    selected_occurrences = [
        item
        for item in occurrences
        if int(item[1].get("automation_id") or item[0].get("automation_id") or 0)
        in selected_auto_ids
    ]
    selected_occ_ids = {int(payload["id"]) for _, payload in selected_occurrences}

    selected_request_ids: set[int] = set()
    for _, auto_payload in selected_automations:
        binding = auto_payload.get("plan_binding")
        if isinstance(binding, dict) and binding.get("request_id") is not None:
            selected_request_ids.add(int(binding["request_id"]))
        approval = auto_payload.get("approval")
        if isinstance(approval, dict) and approval.get("plan_request_id") is not None:
            selected_request_ids.add(int(approval["plan_request_id"]))
    for _, req_payload in requests:
        req_id = int(req_payload["id"])
        if req_payload.get("automation_id") in selected_auto_ids or (
            include_all and int(req_payload.get("project_id") or 0) in auto_project_ids
        ):
            selected_request_ids.add(req_id)

    selected_topic_ids: set[int] = set()
    for _, occ_payload in selected_occurrences:
        if occ_payload.get("research_topic_id") is not None:
            selected_topic_ids.add(int(occ_payload["research_topic_id"]))
    for _, topic_payload in topics:
        tid = int(topic_payload["id"])
        if topic_payload.get("automation_id") in selected_auto_ids or (
            include_all and int(topic_payload.get("project_id") or 0) in auto_project_ids
        ):
            selected_topic_ids.add(tid)

    selected_task_ids: set[int] = set()
    for _, occ_payload in selected_occurrences:
        if occ_payload.get("research_goal_id") is not None:
            selected_task_ids.add(int(occ_payload["research_goal_id"]))
        for gid in occ_payload.get("research_goal_ids") or []:
            selected_task_ids.add(int(gid))
    for _, req_payload in requests:
        if int(req_payload["id"]) in selected_request_ids:
            if req_payload.get("topic_id") is not None:
                selected_topic_ids.add(int(req_payload["topic_id"]))
            for gid in req_payload.get("goal_ids") or []:
                selected_task_ids.add(int(gid))
    for _, task_payload in tasks:
        tid = int(task_payload["id"])
        if (
            task_payload.get("automation_id") in selected_auto_ids
            or task_payload.get("topic_id") in selected_topic_ids
            or (
                include_all
                and int(task_payload.get("project_id") or 0) in auto_project_ids
            )
        ):
            selected_task_ids.add(tid)

    # Propagate goal/parent closure inside automation projects.
    changed = True
    while changed:
        changed = False
        for _, task_payload in tasks:
            tid = int(task_payload["id"])
            if tid in selected_task_ids:
                continue
            if int(task_payload.get("project_id") or 0) not in auto_project_ids:
                continue
            parent_id = task_payload.get("parent_id")
            research = task_payload.get("research")
            goal_id = research.get("goal_id") if isinstance(research, dict) else None
            if (parent_id is not None and int(parent_id) in selected_task_ids) or (
                goal_id is not None and int(goal_id) in selected_task_ids
            ):
                selected_task_ids.add(tid)
                changed = True

    selected_project_ids: set[int] = set(auto_project_ids) if include_all else set()
    for _, auto_payload in selected_automations:
        if auto_payload.get("project_id") is not None:
            selected_project_ids.add(int(auto_payload["project_id"]))
    for _, task_payload in tasks:
        if int(task_payload["id"]) in selected_task_ids:
            pid = int(task_payload.get("project_id") or 0)
            if pid in auto_project_ids:
                selected_project_ids.add(pid)
    for _, topic_payload in topics:
        if int(topic_payload["id"]) in selected_topic_ids:
            pid = int(topic_payload.get("project_id") or 0)
            if pid in auto_project_ids:
                selected_project_ids.add(pid)
    for _, req_payload in requests:
        if int(req_payload["id"]) in selected_request_ids:
            pid = int(req_payload.get("project_id") or 0)
            if pid in auto_project_ids:
                selected_project_ids.add(pid)

    selected_run_ids: set[int] = set()
    for _, occ_payload in selected_occurrences:
        for rid in occ_payload.get("run_ids") or []:
            selected_run_ids.add(int(rid))
        if occ_payload.get("final_run_id") is not None:
            selected_run_ids.add(int(occ_payload["final_run_id"]))
    for _, req_payload in requests:
        if (
            int(req_payload["id"]) in selected_request_ids
            and req_payload.get("planning_run_id") is not None
        ):
            selected_run_ids.add(int(req_payload["planning_run_id"]))
    for _, run_payload in runs:
        rid = int(run_payload["id"])
        owner = run_payload.get("planning_owner")
        if (
            run_payload.get("automation_occurrence_id") in selected_occ_ids
            or (
                isinstance(owner, dict)
                and (
                    owner.get("automation_id") in selected_auto_ids
                    or owner.get("request_id") in selected_request_ids
                )
            )
            or (
                run_payload.get("project_plan") is not None
                and int(run_payload["project_plan"]) in selected_project_ids
                and (
                    include_all
                    or (
                        isinstance(owner, dict)
                        and (
                            owner.get("automation_id") in selected_auto_ids
                            or owner.get("request_id") in selected_request_ids
                        )
                    )
                )
            )
            or (
                run_payload.get("project_plan") is None
                and int(run_payload.get("task_id") or 0) in selected_task_ids
            )
        ):
            selected_run_ids.add(rid)

    snapshot_refs: dict[str, int] = {}
    for row, occ_payload in selected_occurrences:
        snap_hash = str(row.get("snapshot_hash") or "")
        if not snap_hash and isinstance(occ_payload.get("snapshot"), dict):
            snap_hash = canonical_snapshot_hash(occ_payload["snapshot"])
        if snap_hash:
            snapshot_refs[snap_hash] = snapshot_refs.get(snap_hash, 0) + 1
    selected_snapshots: list[dict[str, Any]] = []
    for snap_hash, refs in sorted(snapshot_refs.items()):
        snap_row = raw_snapshots.get(snap_hash)
        if snap_row is None:
            raise MigrationError(
                f"Remote workspace is missing occurrence_snapshots row {snap_hash}"
            )
        selected_snapshots.append(
            {
                "hash": snap_hash,
                "payload": str(snap_row["payload"]),
                "refs": refs,
            }
        )

    selected_projects = [
        item for item in projects if int(item[1]["id"]) in selected_project_ids
    ]
    selected_topics = [
        payload for _, payload in topics if int(payload["id"]) in selected_topic_ids
    ]
    selected_requests = [
        payload for _, payload in requests if int(payload["id"]) in selected_request_ids
    ]
    selected_tasks = [item for item in tasks if int(item[1]["id"]) in selected_task_ids]
    selected_runs = [item for item in runs if int(item[1]["id"]) in selected_run_ids]
    selected_publications = [
        payload
        for _, payload in publications
        if payload.get("topic") in selected_topic_ids
    ]
    raw_jobs = meta_map.get("notification_jobs")
    selected_jobs = (
        [
            job
            for job in raw_jobs
            if job.get("occurrence") in selected_occ_ids
            or job.get("topic") in selected_topic_ids
        ]
        if isinstance(raw_jobs, list)
        else []
    )
    plan_mappings = {
        key: value
        for key, value in meta_map.items()
        if key.startswith("request_plan:")
        and len(key.split(":")) == 3
        and key.split(":")[1].isdigit()
        and int(key.split(":")[1]) in selected_request_ids
    }

    # Compute remaining non-automation IDs in D1 so we can catch ID collisions before writing.
    all_auto_topics = {
        int(p["id"])
        for _, p in topics
        if p.get("automation_id") is not None or int(p.get("project_id") or 0) in auto_project_ids
    }
    all_auto_requests = {
        int(p["id"])
        for _, p in requests
        if p.get("automation_id") is not None
        or int(p.get("project_id") or 0) in auto_project_ids
        or p.get("topic_id") in all_auto_topics
    }
    all_auto_tasks = {
        int(p["id"])
        for _, p in tasks
        if p.get("automation_id") is not None
        or int(p.get("project_id") or 0) in auto_project_ids
        or p.get("topic_id") in all_auto_topics
    }
    all_auto_planning_runs = {
        int(p["planning_run_id"])
        for _, p in requests
        if int(p["id"]) in all_auto_requests and p.get("planning_run_id") is not None
    }

    def is_any_auto_run(p: dict[str, Any]) -> bool:
        if p.get("automation_occurrence_id") is not None:
            return True
        owner = p.get("planning_owner")
        if isinstance(owner, dict) and (
            owner.get("automation_id") is not None
            or owner.get("request_id") in all_auto_requests
        ):
            return True
        if p.get("project_plan") in auto_project_ids:
            return True
        if p.get("project_plan") is None and int(p.get("task_id") or 0) in all_auto_tasks:
            return True
        return int(p.get("id") or 0) in all_auto_planning_runs

    def is_auto_project_row(row: dict[str, Any], payload: dict[str, Any]) -> bool:
        return str(row.get("kind") or payload.get("kind") or "").lower() == "automation"

    def is_auto_topic_row(payload: dict[str, Any]) -> bool:
        return (
            payload.get("automation_id") is not None
            or int(payload.get("project_id") or 0) in auto_project_ids
        )

    def is_auto_request_row(payload: dict[str, Any]) -> bool:
        return (
            payload.get("automation_id") is not None
            or int(payload.get("project_id") or 0) in auto_project_ids
            or payload.get("topic_id") in all_auto_topics
        )

    def is_auto_task_row(payload: dict[str, Any]) -> bool:
        return (
            payload.get("automation_id") is not None
            or int(payload.get("project_id") or 0) in auto_project_ids
            or payload.get("topic_id") in all_auto_topics
        )

    non_auto_ids = {
        "project": {
            int(p["id"]) for r, p in projects if not is_auto_project_row(r, p)
        },
        "topic": {int(p["id"]) for _, p in topics if not is_auto_topic_row(p)},
        "request": {
            int(p["id"]) for _, p in requests if not is_auto_request_row(p)
        },
        "task": {int(p["id"]) for _, p in tasks if not is_auto_task_row(p)},
        "run": {int(p["id"]) for _, p in runs if not is_any_auto_run(p)},
        "publication": {
            str(p["id"])
            for _, p in publications
            if p.get("topic") not in all_auto_topics
        },
        "notification": {
            str(j["id"])
            for j in (raw_jobs if isinstance(raw_jobs, list) else [])
            if j.get("occurrence") is None and j.get("topic") not in all_auto_topics
        },
    }

    return ExportSelection(
        automations=selected_automations,
        occurrences=selected_occurrences,
        snapshots=selected_snapshots,
        projects=selected_projects,
        topics=selected_topics,
        requests=selected_requests,
        tasks=selected_tasks,
        runs=selected_runs,
        publications=selected_publications,
        notification_jobs=selected_jobs,
        plan_mappings=plan_mappings,
        meta_map=meta_map,
        non_auto_ids=non_auto_ids,
    )


def assert_no_id_collisions(selection: ExportSelection) -> None:
    checks = (
        ("project", [int(p["id"]) for _, p in selection.projects]),
        ("topic", [int(t["id"]) for t in selection.topics]),
        ("request", [int(r["id"]) for r in selection.requests]),
        ("task", [int(t["id"]) for _, t in selection.tasks]),
        ("run", [int(r["id"]) for _, r in selection.runs]),
        ("publication", [str(p["id"]) for p in selection.publications]),
        ("notification", [str(j["id"]) for j in selection.notification_jobs]),
    )
    for kind, ids in checks:
        overlap = sorted(set(ids) & selection.non_auto_ids[kind])
        if overlap:
            raise MigrationError(
                f"Exported automation {kind} IDs collide with remote research {kind} IDs: {overlap}"
            )


def fetch_selected_run_bodies(
    client: RemoteClient,
    runs: list[tuple[dict[str, Any], dict[str, Any]]],
) -> dict[int, str]:
    body_run_ids = [
        int(payload["id"])
        for row, payload in runs
        if bool(row.get("has_body"))
    ]
    bodies: dict[int, str] = {}
    if not body_run_ids:
        return bodies
    with ThreadPoolExecutor(max_workers=MAX_VERIFY_WORKERS) as pool:
        futures = {
            pool.submit(client.json, "GET", f"/v1/runs/{run_id}/body"): run_id
            for run_id in body_run_ids
        }
        for future in as_completed(futures):
            run_id = futures[future]
            response = future.result()
            body = response.get("body") if isinstance(response, dict) else None
            if not isinstance(body, str):
                raise MigrationError(f"Remote body missing for run {run_id}")
            bodies[run_id] = body
    return bodies


def ensure_local_attachments(
    client: RemoteClient,
    selection: ExportSelection,
    data_dir: Path,
) -> int:
    found: dict[str, dict[str, Any]] = {}
    for _, payload in selection.tasks:
        collect_attachments(payload, found)
    for _, payload in selection.runs:
        collect_attachments(payload, found)
    for payload in selection.requests:
        collect_attachments(payload, found)
    for row in selection.snapshots:
        try:
            parsed = json.loads(row["payload"])
        except json.JSONDecodeError:
            parsed = None
        if parsed is not None:
            collect_attachments(parsed, found)
    downloaded = 0
    attachments_dir = data_dir / "attachments"
    for relative, meta in sorted(found.items()):
        destination = data_dir / relative
        sha = str(meta["content_sha256"])
        size = int(meta["size"])
        if destination.is_file() and destination.stat().st_size == size:
            existing_sha = hashlib.sha256(destination.read_bytes()).hexdigest()
            if existing_sha == sha:
                continue
        raw = client.get_attachment(sha)
        actual_sha = hashlib.sha256(raw).hexdigest()
        if actual_sha != sha or len(raw) != size:
            raise MigrationError(
                f"Downloaded attachment {relative} failed verification ({actual_sha} != {sha})"
            )
        attachments_dir.mkdir(parents=True, exist_ok=True)
        destination.parent.mkdir(parents=True, exist_ok=True)
        tmp = destination.with_name(f".{destination.name}.tmp.{os.getpid()}")
        tmp.write_bytes(raw)
        os.chmod(tmp, 0o600)
        tmp.replace(destination)
        downloaded += 1
    return downloaded


def write_local_automations_db(
    output_path: Path,
    selection: ExportSelection,
    run_bodies: dict[int, str],
    *,
    force: bool,
) -> None:
    if output_path.exists() and not force:
        raise MigrationError(
            f"Refusing to overwrite existing {output_path}; pass --force to replace it."
        )
    output_path.parent.mkdir(parents=True, exist_ok=True)
    tmp_path = output_path.with_name(f".{output_path.name}.tmp.{os.getpid()}")
    for candidate in (tmp_path, Path(f"{tmp_path}-wal"), Path(f"{tmp_path}-shm")):
        if candidate.exists():
            candidate.unlink()

    numeric_ids = [
        *[int(p["id"]) for _, p in selection.projects],
        *[int(t["id"]) for t in selection.topics],
        *[int(r["id"]) for r in selection.requests],
        *[int(t["id"]) for _, t in selection.tasks],
        *[int(a["id"]) for _, a in selection.automations],
        *[int(o["id"]) for _, o in selection.occurrences],
        *[int(r["id"]) for _, r in selection.runs],
    ]
    max_num = max(numeric_ids, default=0)
    max_run = max((int(r["id"]) for _, r in selection.runs), default=0)
    meta_entries: dict[str, Any] = dict(DEFAULT_SCALAR_META)
    for key in DEFAULT_SCALAR_META:
        if key in selection.meta_map:
            meta_entries[key] = selection.meta_map[key]
    meta_entries["next_id"] = max(int(selection.meta_map.get("next_id") or 1), max_num + 1)
    meta_entries["run_id_floor"] = max(
        int(selection.meta_map.get("run_id_floor") or 0), max_run + 1
    )
    meta_entries["topics"] = selection.topics
    meta_entries["research_requests"] = selection.requests
    meta_entries["publications"] = selection.publications
    meta_entries["notification_jobs"] = selection.notification_jobs
    meta_entries.update(selection.plan_mappings)

    now = int(time.time())
    incarnation = (
        (time.time_ns() ^ (os.getpid() << 32) ^ 0x4C4F_4341_4C41_5554)
        & ((1 << 63) - 1)
    ) or 1

    conn = sqlite3.connect(tmp_path)
    try:
        conn.execute("PRAGMA journal_mode=WAL")
        conn.execute("PRAGMA foreign_keys=ON")
        conn.execute("PRAGMA synchronous=FULL")
        conn.executescript(LOCAL_SCHEMA_SQL)
        conn.execute(f"PRAGMA user_version={SCHEMA_VERSION}")
        conn.execute(
            "INSERT INTO database_identity(id, incarnation, created_at) VALUES (1, ?, ?)",
            (incarnation, now),
        )
        for key, value in sorted(meta_entries.items()):
            conn.execute(
                "INSERT INTO meta(key, payload) VALUES (?, ?)",
                (key, compact_json(value)),
            )
        for pos, (row, payload) in enumerate(selection.projects):
            conn.execute(
                "INSERT INTO projects(position, id, kind, payload) VALUES (?, ?, ?, ?)",
                (
                    pos,
                    int(payload["id"]),
                    str(row.get("kind") or "automation"),
                    compact_json(payload),
                ),
            )
        for pos, (_, payload) in enumerate(selection.tasks):
            conn.execute(
                "INSERT INTO tasks(position, id, project_id, topic_id, stage, archived, automation_id, payload) "
                "VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
                (
                    pos,
                    int(payload["id"]),
                    int(payload["project_id"]),
                    payload.get("topic_id"),
                    str(payload.get("stage") or "Backlog"),
                    int(bool(payload.get("archived"))),
                    payload.get("automation_id"),
                    compact_json(payload),
                ),
            )
        for pos, (_, payload) in enumerate(selection.automations):
            conn.execute(
                "INSERT INTO automations(position, id, project_id, status, updated_at, payload) "
                "VALUES (?, ?, ?, ?, ?, ?)",
                (
                    pos,
                    int(payload["id"]),
                    int(payload["project_id"]),
                    str(payload.get("status") or "draft"),
                    int(payload.get("updated_at") or 0),
                    compact_json(payload),
                ),
            )
        for row in selection.snapshots:
            conn.execute(
                "INSERT INTO occurrence_snapshots(hash, payload, refs) VALUES (?, ?, ?)",
                (row["hash"], row["payload"], int(row["refs"])),
            )
        for pos, (row, payload) in enumerate(selection.occurrences):
            activity_utc, activity_rank = occurrence_activity(payload)
            snap_hash = str(row.get("snapshot_hash") or "")
            if not snap_hash and isinstance(payload.get("snapshot"), dict):
                snap_hash = canonical_snapshot_hash(payload["snapshot"])
            conn.execute(
                "INSERT INTO automation_occurrences("
                "position, id, automation_id, status, unread, activity_utc, activity_rank, "
                "activity_seq, reference_time, trigger_key, snapshot_hash, payload"
                ") VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                (
                    pos,
                    int(payload["id"]),
                    int(payload["automation_id"]),
                    str(payload.get("status") or row.get("status") or ""),
                    int(bool(payload.get("unread", row.get("unread", 0)))),
                    int(row.get("activity_utc", activity_utc)),
                    int(row.get("activity_rank", activity_rank)),
                    0,
                    int(payload.get("reference_time") or 0),
                    str(payload.get("trigger_key") or ""),
                    snap_hash,
                    compact_json(payload),
                ),
            )
        for pos, (_, payload) in enumerate(selection.runs):
            run_id = int(payload["id"])
            body = run_bodies.get(run_id, "")
            research_kind = payload.get("research_kind")
            if isinstance(research_kind, dict):
                research_kind = next(iter(research_kind), None)
            if research_kind is not None and not isinstance(research_kind, str):
                research_kind = str(research_kind)
            payload_copy = dict(payload)
            payload_copy.pop("output", None)
            conn.execute(
                "INSERT INTO runs(position, id, task_id, occurrence_id, status, research_kind, has_body, body_bytes, payload) "
                "VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
                (
                    pos,
                    run_id,
                    int(payload_copy.get("task_id") or 0),
                    payload_copy.get("automation_occurrence_id"),
                    str(payload_copy.get("status") or "Queued"),
                    research_kind,
                    int(bool(body)),
                    len(body.encode("utf-8")),
                    compact_json(payload_copy),
                ),
            )
        for run_id, body in sorted(run_bodies.items()):
            conn.execute(
                "INSERT INTO run_bodies(run_id, body) VALUES (?, ?)",
                (run_id, body),
            )
        conn.commit()
        conn.execute("PRAGMA wal_checkpoint(TRUNCATE)").fetchall()
    finally:
        conn.close()

    os.chmod(tmp_path, 0o600)
    for sidecar in (Path(f"{tmp_path}-wal"), Path(f"{tmp_path}-shm")):
        if sidecar.exists():
            sidecar.unlink()
    for sidecar in (
        Path(f"{output_path}-wal"),
        Path(f"{output_path}-shm"),
    ):
        if sidecar.exists():
            sidecar.unlink()
    tmp_path.replace(output_path)

    verify_local_automations_db(output_path, selection, run_bodies, incarnation)


def verify_local_automations_db(
    path: Path,
    selection: ExportSelection,
    run_bodies: dict[int, str],
    expected_incarnation: int,
) -> None:
    uri = f"file:{urllib.parse.quote(str(path.resolve()))}?mode=ro&immutable=1"
    conn = sqlite3.connect(uri, uri=True)
    try:
        version = int(conn.execute("PRAGMA user_version").fetchone()[0])
        if version != SCHEMA_VERSION:
            raise MigrationError(f"Written DB has schema {version}, expected {SCHEMA_VERSION}")
        stored_inc = int(
            conn.execute("SELECT incarnation FROM database_identity WHERE id=1").fetchone()[0]
        )
        if stored_inc != expected_incarnation:
            raise MigrationError("Written DB incarnation mismatch")
        expected_counts = {
            "projects": len(selection.projects),
            "tasks": len(selection.tasks),
            "automations": len(selection.automations),
            "occurrence_snapshots": len(selection.snapshots),
            "automation_occurrences": len(selection.occurrences),
            "runs": len(selection.runs),
            "run_bodies": len(run_bodies),
        }
        for table, expected in expected_counts.items():
            actual = int(conn.execute(f"SELECT COUNT(*) FROM {table}").fetchone()[0])
            if actual != expected:
                raise MigrationError(
                    f"Written {table} count {actual} != expected {expected}"
                )
        for run_id, expected_body in run_bodies.items():
            row = conn.execute(
                "SELECT body FROM run_bodies WHERE run_id=?", (run_id,)
            ).fetchone()
            if row is None or row[0] != expected_body:
                raise MigrationError(f"Written body mismatch for run {run_id}")
    finally:
        conn.close()


def build_prune_plan(bootstrap: dict[str, Any]) -> tuple[list[dict[str, Any]], list[dict[str, str]], dict[str, int]]:
    selection = build_export_selection(
        bootstrap,
        explicit_ids=None,
        min_id=None,
        max_id=None,
        include_all=True,
    )
    meta_map = selection.meta_map
    deletions: list[dict[str, Any]] = []
    counts: dict[str, int] = {}

    # Delete occurrences first so the Worker decrements snapshot refs cleanly,
    # then delete any snapshots that may remain.
    occ_ids = [int(p["id"]) for _, p in selection.occurrences]
    if occ_ids:
        counts["automation_occurrences"] = len(occ_ids)
        deletions.extend({"table": "automation_occurrences", "key": oid} for oid in occ_ids)

    snap_hashes = sorted(
        {
            *(row["hash"] for row in selection.snapshots),
            *(
                str(row["hash"])
                for row in (bootstrap.get("occurrence_snapshots") or [])
                if isinstance(row.get("hash"), str)
            ),
        }
    )
    if snap_hashes:
        counts["occurrence_snapshots"] = len(snap_hashes)
        deletions.extend(
            {"table": "occurrence_snapshots", "key": snap_hash}
            for snap_hash in snap_hashes
        )

    table_pairs: list[tuple[str, list[Any]]] = [
        ("automations", [int(p["id"]) for _, p in selection.automations]),
        (
            "run_bodies",
            [int(p["id"]) for row, p in selection.runs if bool(row.get("has_body"))],
        ),
        ("runs", [int(p["id"]) for _, p in selection.runs]),
        ("tasks", [int(p["id"]) for _, p in selection.tasks]),
        ("research_requests", [int(p["id"]) for p in selection.requests]),
        ("topics", [int(p["id"]) for p in selection.topics]),
        ("publications", [str(p["id"]) for p in selection.publications]),
        ("projects", [int(p["id"]) for _, p in selection.projects]),
    ]
    for table, keys in table_pairs:
        if keys:
            counts[table] = len(keys)
            deletions.extend({"table": table, "key": key} for key in keys)

    meta_delete_keys = sorted(
        {
            *selection.plan_mappings.keys(),
            *(
                key
                for key in ("automation_schema_version", "max_concurrent_automations")
                if key in meta_map
            ),
        }
    )
    if meta_delete_keys:
        counts["meta_keys"] = len(meta_delete_keys)
        deletions.extend({"table": "meta", "key": key} for key in meta_delete_keys)

    metadata_updates: list[dict[str, str]] = []
    if selection.notification_jobs:
        counts["notification_jobs"] = len(selection.notification_jobs)
        drop_ids = {str(job["id"]) for job in selection.notification_jobs}
        raw_jobs = meta_map.get("notification_jobs") or []
        kept_jobs = [job for job in raw_jobs if str(job.get("id")) not in drop_ids]
        metadata_updates.append(
            {"key": "notification_jobs", "payload": compact_json(kept_jobs)}
        )

    return deletions, metadata_updates, counts


def apply_prune_remote(
    client: RemoteClient,
    config: RemoteConfigInfo,
) -> dict[str, Any]:
    bootstrap = client.json("GET", "/v1/bootstrap")
    server_rev = int(bootstrap["server_rev"])
    deletions, metadata_updates, counts = build_prune_plan(bootstrap)
    if not deletions and not metadata_updates:
        return {"commits": 0, "counts": counts, "server_rev": server_rev}

    base_gen = int(time.time() * 1000)
    commits = 0
    chunks = [
        deletions[index : index + PRUNE_BATCH_SIZE]
        for index in range(0, len(deletions), PRUNE_BATCH_SIZE)
    ]
    if not chunks:
        chunks = [[]]
    for idx, chunk in enumerate(chunks):
        payload = {
            "device_id": config.device_id,
            "client_gen": base_gen + idx,
            "expected_rev": server_rev,
            "changes": [],
            "deletions": chunk,
            "metadata": metadata_updates if idx == 0 else [],
        }
        response = client.json("POST", "/v1/commit", payload)
        server_rev = int(response["server_rev"])
        commits += 1

    verify = client.json("GET", "/v1/bootstrap")
    _, _, remaining = build_prune_plan(verify)
    if remaining:
        raise MigrationError(f"Remote D1 still contains automation rows: {remaining}")
    return {"commits": commits, "counts": counts, "server_rev": server_rev}


def print_automation_inventory(bootstrap: dict[str, Any]) -> None:
    automations = parse_table_payloads(bootstrap, "automations")
    occurrences = parse_table_payloads(bootstrap, "automation_occurrences")
    occ_counts: dict[int, int] = {}
    for _, occ in occurrences:
        aid = int(occ.get("automation_id") or 0)
        occ_counts[aid] = occ_counts.get(aid, 0) + 1
    print(f"Remote automations ({len(automations)} total):")
    for _, payload in automations:
        aid = int(payload["id"])
        print(
            f"  id={aid:<16} bucket={id_bucket(aid):<16} "
            f"project_id={int(payload.get('project_id') or 0):<8} "
            f"status={str(payload.get('status') or ''):<14} "
            f"occurrences={occ_counts.get(aid, 0):<4} "
            f"name={payload.get('name', '')}"
        )


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description=(
            "Export selected automations from Cloudflare D1 into device-local "
            "automations.sqlite3 or prune automation data from D1. Dry-run by default."
        )
    )
    parser.add_argument(
        "--config",
        type=Path,
        default=DEFAULT_CONFIG,
        help="Path to remote-config.json.",
    )
    sub = parser.add_subparsers(dest="command", required=True)

    exp = sub.add_parser(
        "export-remote",
        help="Inspect remote automations or export selected automations to local SQLite.",
    )
    exp.add_argument("--automation-ids", help="Comma-separated automation IDs.")
    exp.add_argument("--min-id", type=int, help="Minimum automation ID (inclusive).")
    exp.add_argument("--max-id", type=int, help="Maximum automation ID (inclusive).")
    exp.add_argument(
        "--all",
        action="store_true",
        help="Export all automations present in remote D1.",
    )
    exp.add_argument(
        "--output",
        type=Path,
        help="Output automations.sqlite3 path (defaults to <local_workspace_dir>/workspace/automations.sqlite3).",
    )
    exp.add_argument(
        "--force",
        action="store_true",
        help="Allow overwriting an existing output automations.sqlite3 file.",
    )
    exp.add_argument(
        "--apply",
        action="store_true",
        help="Download bodies/attachments and write the local automations.sqlite3 file.",
    )

    prune = sub.add_parser(
        "prune-remote",
        help="Dry-run or delete all automation-owned rows from remote D1.",
    )
    prune.add_argument(
        "--apply",
        action="store_true",
        help="Commit deletions to remote D1 via /v1/commit.",
    )

    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    config = load_remote_config_info(args.config)
    client = RemoteClient(config.api_base_url, config.auth_token, timeout=180.0)

    if args.command == "export-remote":
        explicit_ids = (
            [int(part.strip()) for part in args.automation_ids.split(",") if part.strip()]
            if args.automation_ids
            else None
        )
        bootstrap = client.json("GET", "/v1/bootstrap")
        print_automation_inventory(bootstrap)
        has_filter = (
            args.all
            or explicit_ids is not None
            or args.min_id is not None
            or args.max_id is not None
        )
        if not has_filter:
            if args.apply:
                raise MigrationError(
                    "Specify --all, --automation-ids, --min-id, or --max-id with --apply."
                )
            print("Dry run: pass a filter and --apply to write local automations.sqlite3.")
            return 0
        selection = build_export_selection(
            bootstrap,
            explicit_ids=explicit_ids,
            min_id=args.min_id,
            max_id=args.max_id,
            include_all=args.all,
        )
        assert_no_id_collisions(selection)
        output_path = args.output
        if output_path is None:
            if config.data_dir is None:
                raise MigrationError(
                    "Specify --output or set local_workspace_dir in remote-config.json."
                )
            output_path = config.data_dir / "automations.sqlite3"
        summary = {
            "output": str(output_path),
            "automations": len(selection.automations),
            "occurrences": len(selection.occurrences),
            "occurrence_snapshots": len(selection.snapshots),
            "projects": len(selection.projects),
            "topics": len(selection.topics),
            "research_requests": len(selection.requests),
            "tasks": len(selection.tasks),
            "runs": len(selection.runs),
            "run_bodies_to_fetch": sum(
                1 for row, _ in selection.runs if bool(row.get("has_body"))
            ),
            "publications": len(selection.publications),
            "notification_jobs": len(selection.notification_jobs),
        }
        print(json.dumps(summary, indent=2, ensure_ascii=False))
        if not args.apply:
            print("Dry run complete; pass --apply to write local automations.sqlite3.")
            return 0
        data_dir = output_path.parent
        with workspace_lock(output_path, create=True):
            bodies = fetch_selected_run_bodies(client, selection.runs)
            downloaded = ensure_local_attachments(client, selection, data_dir)
            write_local_automations_db(
                output_path, selection, bodies, force=args.force
            )
        print(
            f"Exported {len(selection.automations)} automations, {len(bodies)} bodies, "
            f"and {downloaded} downloaded attachments to {output_path}."
        )
        return 0

    if args.command == "prune-remote":
        bootstrap = client.json("GET", "/v1/bootstrap")
        deletions, metadata_updates, counts = build_prune_plan(bootstrap)
        print(
            json.dumps(
                {
                    "server_rev": bootstrap.get("server_rev"),
                    "total_deletions": len(deletions),
                    "metadata_updates": [item["key"] for item in metadata_updates],
                    "counts": counts,
                },
                indent=2,
                ensure_ascii=False,
            )
        )
        if not args.apply:
            print("Dry run complete; pass --apply to prune automation rows from D1.")
            return 0
        result = apply_prune_remote(client, config)
        print(json.dumps(result, indent=2, ensure_ascii=False))
        print(
            "Optional: once all devices run the hybrid build, stale rows in "
            "automation_leases can be cleared with: "
            "npx wrangler d1 execute wthayp-prod --remote --command \"DELETE FROM automation_leases;\""
        )
        return 0

    return 1


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except MigrationError as error:
        print(f"Error: {error}", file=sys.stderr)
        raise SystemExit(1)
