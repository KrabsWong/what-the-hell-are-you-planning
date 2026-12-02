#!/usr/bin/env python3

import fcntl
import json
import sqlite3
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from migrate_remote_db import (
    MigrationError,
    build_plan,
    canonical_snapshot_hash,
    compact_json,
    retains_run_prompt,
    slim_logs,
    split_batches,
    upload_attachments,
    verify_remote,
)


SCHEMA = """
CREATE TABLE database_identity (id INTEGER PRIMARY KEY, incarnation INTEGER, created_at INTEGER);
CREATE TABLE meta (key TEXT PRIMARY KEY, payload TEXT NOT NULL);
CREATE TABLE projects (position INTEGER PRIMARY KEY, id INTEGER, kind TEXT, payload TEXT NOT NULL);
CREATE TABLE tasks (
    position INTEGER PRIMARY KEY, id INTEGER, project_id INTEGER, topic_id INTEGER,
    stage TEXT, archived INTEGER, automation_id INTEGER, payload TEXT NOT NULL
);
CREATE TABLE policies (position INTEGER PRIMARY KEY, stage INTEGER, payload TEXT NOT NULL);
CREATE TABLE automations (
    position INTEGER PRIMARY KEY, id INTEGER, project_id INTEGER, status TEXT,
    updated_at INTEGER, payload TEXT NOT NULL
);
CREATE TABLE runs (
    position INTEGER PRIMARY KEY, id INTEGER, task_id INTEGER, occurrence_id INTEGER,
    status TEXT, research_kind TEXT, has_body INTEGER, body_bytes INTEGER,
    payload TEXT NOT NULL
);
CREATE TABLE run_bodies (run_id INTEGER PRIMARY KEY, body TEXT NOT NULL);
CREATE TABLE occurrence_snapshots (
    hash TEXT PRIMARY KEY, payload TEXT NOT NULL, refs INTEGER NOT NULL
);
CREATE TABLE automation_occurrences (
    position INTEGER PRIMARY KEY, id INTEGER, automation_id INTEGER, status TEXT,
    unread INTEGER, activity_utc INTEGER, activity_rank INTEGER, activity_seq INTEGER,
    reference_time INTEGER, trigger_key TEXT, snapshot_hash TEXT, payload TEXT NOT NULL
);
"""


def write_v4(path: Path, root: Path) -> None:
    connection = sqlite3.connect(path)
    connection.executescript(SCHEMA)
    connection.execute("PRAGMA user_version=4")
    meta = {
        "next_id": 9,
        "opencode_path": "/Users/example/bin/opencode",
        "appearance": "dark",
        "topics": [{"id": 1, "project_id": 4, "name": "Topic", "archived": False}],
        "research_requests": [
            {
                "id": 2,
                "project_id": 4,
                "topic_id": 1,
                "input": "Question",
                "submitted_at": "2026-11-30T10:00:00+08:00",
                "planning_run_id": None,
                "goal_ids": [],
                "brief": None,
            }
        ],
        "publications": [],
        "research_config": {
            "default_agent": "OpenCode",
            "codex_path": "/opt/homebrew/bin/codex",
            "agents": [None, None, None, None],
            "models": ["", "", "", ""],
            "ego_path": "/Users/example/bin/ego-browser",
        },
    }
    connection.executemany(
        "INSERT INTO meta(key, payload) VALUES (?, ?)",
        [(key, compact_json(value)) for key, value in meta.items()],
    )
    connection.execute(
        "INSERT INTO projects(position,id,kind,payload) VALUES (?,?,?,?)",
        (
            0,
            4,
            "user",
            compact_json(
                {
                    "id": 4,
                    "name": "Workspace",
                    "key": "TASK",
                    "directory": str(root / "projects/project-4"),
                    "kind": "user",
                }
            ),
        ),
    )
    connection.execute(
        "INSERT INTO tasks(position,id,project_id,topic_id,stage,archived,automation_id,payload) "
        "VALUES (?,?,?,?,?,?,?,?)",
        (
            0,
            3,
            4,
            1,
            "Done",
            0,
            None,
            compact_json(
                {
                    "id": 3,
                    "title": "Goal",
                    "project_id": 4,
                    "topic_id": 1,
                    "stage": "Done",
                    "archived": False,
                    "attachments": [
                        {
                            "name": "paper.pdf",
                            "relative_path": "attachments/paper.pdf",
                            "media_type": "application/pdf",
                            "size": 5,
                            "content_sha256": "old",
                        }
                    ],
                }
            ),
        ),
    )
    logs = [
        "[tool] noisy",
        "[reasoning] noisy",
        "[error] visible",
        *[f"[retry] line {index}" for index in range(20)],
    ]
    connection.execute(
        "INSERT INTO runs(position,id,task_id,occurrence_id,status,research_kind,has_body,body_bytes,payload) "
        "VALUES (?,?,?,?,?,?,?,?,?)",
        (
            0,
            5,
            3,
            None,
            "Succeeded",
            None,
            1,
            4,
            compact_json(
                {
                    "id": 5,
                    "task_id": 3,
                    "status": "Succeeded",
                    "logs": logs,
                    "directory": str(root / "projects/project-4"),
                }
            ),
        ),
    )
    connection.execute(
        "INSERT INTO run_bodies(run_id,body) VALUES (?,?)", (5, "Body")
    )
    connection.commit()
    connection.close()


def write_v3(path: Path) -> None:
    connection = sqlite3.connect(path)
    connection.executescript(
        """
        CREATE TABLE workspace (id INTEGER PRIMARY KEY, payload TEXT NOT NULL);
        CREATE TABLE projects (position INTEGER PRIMARY KEY, payload TEXT NOT NULL);
        CREATE TABLE tasks (position INTEGER PRIMARY KEY, payload TEXT NOT NULL);
        CREATE TABLE policies (position INTEGER PRIMARY KEY, payload TEXT NOT NULL);
        CREATE TABLE automations (position INTEGER PRIMARY KEY, payload TEXT NOT NULL);
        CREATE TABLE automation_occurrences (position INTEGER PRIMARY KEY, payload TEXT NOT NULL);
        CREATE TABLE runs (position INTEGER PRIMARY KEY, payload TEXT NOT NULL);
        """
    )
    connection.execute("PRAGMA user_version=3")
    metadata = {
        "next_id": 7,
        "opencode_path": "/Users/example/bin/opencode",
        "topics": [{"id": 1, "project_id": 1, "name": "Topic", "archived": False}],
        "research_requests": [
            {
                "id": 2,
                "project_id": 1,
                "topic_id": 1,
                "input": "Question",
                "submitted_at": "2026-11-30T10:00:00+08:00",
                "planning_run_id": 3,
                "goal_ids": [4],
                "brief": None,
            }
        ],
        "publications": [],
    }
    connection.execute(
        "INSERT INTO workspace(id,payload) VALUES (1,?)",
        (compact_json(metadata),),
    )
    connection.execute(
        "INSERT INTO projects(position,payload) VALUES (0,?)",
        (
            compact_json(
                {
                    "id": 1,
                    "name": "Workspace",
                    "key": "TASK",
                    "directory": "/Users/example/workspace/projects/project-1",
                    "kind": "user",
                }
            ),
        ),
    )
    connection.execute(
        "INSERT INTO runs(position,payload) VALUES (0,?)",
        (
            compact_json(
                {
                    "id": 3,
                    "task_id": 0,
                    "status": "Succeeded",
                    "logs": ["[tool] hidden", "[error] kept"],
                    "output": "Legacy output",
                }
            ),
        ),
    )
    connection.executemany(
        "INSERT INTO policies(position,payload) VALUES (?,?)",
        [
            (0, compact_json({"stage": "Backlog", "prompt": "backlog"})),
            (1, compact_json({"stage": "Planned", "prompt": "legacy"})),
            (2, compact_json({"stage": "InProgress", "prompt": "current"})),
        ],
    )
    connection.commit()
    connection.close()


class MigrationPlanTests(unittest.TestCase):
    def test_running_app_lock_is_refused(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "attachments").mkdir()
            db = root / "workspace.sqlite3"
            write_v4(db, root)
            handle = db.with_name("workspace.lock").open("a+")
            try:
                fcntl.flock(handle.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
                with self.assertRaises(MigrationError) as captured:
                    build_plan(db, root)
                self.assertIn("running app", str(captured.exception))
            finally:
                handle.close()

    def test_v4_plan_splits_collections_and_verifies_attachment(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "attachments").mkdir()
            attachment = root / "attachments/paper.pdf"
            attachment.write_bytes(b"%PDF-")
            db = root / "workspace.sqlite3"
            write_v4(db, root)
            plan = build_plan(db, root)

            self.assertEqual(plan.schema_version, 4)
            self.assertEqual(len(plan.tables["projects"]), 1)
            self.assertEqual(len(plan.tables["topics"]), 1)
            self.assertEqual(len(plan.tables["research_requests"]), 1)
            self.assertEqual(
                plan.tables["research_requests"][0]["owner_key"], "project:4"
            )
            self.assertEqual(plan.tables["run_bodies"][0]["body"], "Body")
            self.assertEqual(len(plan.attachments), 1)
            meta_keys = {row["key"] for row in plan.tables["meta"]}
            self.assertNotIn("opencode_path", meta_keys)
            self.assertNotIn("appearance", meta_keys)
            self.assertNotIn("topics", meta_keys)
            task = json.loads(plan.tables["tasks"][0]["payload"])
            self.assertEqual(
                task["attachments"][0]["content_sha256"],
                plan.attachments[0].sha256,
            )
            project = json.loads(plan.tables["projects"][0]["payload"])
            self.assertEqual(project["directory"], "projects/project-4")
            run = json.loads(plan.tables["runs"][0]["payload"])
            self.assertLessEqual(len(run["logs"]), 16)
            self.assertTrue(
                all(line.startswith(("[error]", "[retry]")) for line in run["logs"])
            )
            self.assertNotIn("output", run)

    def test_v3_plan_move_output_to_body(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            db = root / "workspace.sqlite3"
            write_v3(db)
            plan = build_plan(db, root)

            self.assertEqual(plan.schema_version, 3)
            self.assertEqual(len(plan.tables["run_bodies"]), 1)
            self.assertEqual(plan.tables["run_bodies"][0]["body"], "Legacy output")
            run = json.loads(plan.tables["runs"][0]["payload"])
            self.assertEqual(run["logs"], ["[error] kept"])
            self.assertEqual(plan.tables["runs"][0]["has_body"], 1)
            self.assertEqual(len(plan.tables["policies"]), 2)
            policy = json.loads(plan.tables["policies"][1]["payload"])
            self.assertEqual(policy["prompt"], "current")

    def test_missing_referenced_attachment_is_rejected(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            db = root / "workspace.sqlite3"
            write_v4(db, root)
            with self.assertRaises(MigrationError):
                build_plan(db, root)

    def test_log_slimming_keeps_protected_signal(self) -> None:
        lines = ["[tool] hidden", "[error] visible"]
        lines.extend(f"[retry] {index}" for index in range(20))
        lines.append("[error] [validation] protected")
        result = slim_logs(lines)
        self.assertEqual(len(result), 16)
        self.assertIn("[error] [validation] protected", result)
        self.assertNotIn("[tool] hidden", result)

    def test_browser_handoff_signal_is_protected(self) -> None:
        lines = [
            "[browser-handoff] Browser control remains with the user; "
            "continue research without browser access."
        ]
        lines.extend(f"[retry] {index}" for index in range(20))
        result = slim_logs(lines)
        self.assertIn(lines[0], result)

    def test_run_prompt_retention_policy_matches_runtime_needs(self) -> None:
        cases = [
            ({"id": 1, "status": "Succeeded", "research_kind": "analyze"}, 1, False),
            ({"id": 1, "status": "Succeeded", "research_kind": "collect"}, 1, False),
            ({"id": 1, "status": "Succeeded", "research_kind": "goal"}, 1, False),
            ({"id": 1, "status": "Succeeded", "research_kind": "advise"}, 1, True),
            ({"id": 1, "status": "Succeeded"}, 1, False),
            (
                {"id": 1, "status": "Failed", "research_kind": "analyze"},
                1,
                True,
            ),
            (
                {"id": 1, "status": "Failed", "research_kind": "analyze"},
                2,
                False,
            ),
            (
                {
                    "id": 1,
                    "status": "Failed",
                    "research_kind": "analyze",
                    "auto_retry_attempt": 3,
                },
                1,
                False,
            ),
            (
                {
                    "id": 1,
                    "status": "Failed",
                    "research_kind": "analyze",
                    "project_plan": 7,
                },
                1,
                False,
            ),
            ({"id": 1, "status": "Interrupted", "research_kind": "collect"}, 1, True),
            ({"id": 1, "status": "Queued", "research_kind": "goal"}, 1, True),
            ({"id": 1, "status": "Running", "research_kind": "advise"}, 1, True),
            ({"id": 1, "status": "Cancelled", "research_kind": "collect"}, 1, False),
            ({"id": 1, "status": "Stale", "research_kind": "analyze"}, 1, False),
            ({"id": 1, "status": "Blocked", "research_kind": "collect"}, 1, False),
            ({"id": 1, "status": "Simulated", "research_kind": "advise"}, 1, False),
            ({"id": 1, "status": "Pending", "research_kind": "analyze"}, 1, True),
        ]
        for payload, latest_run_id, expected in cases:
            with self.subTest(payload=payload):
                self.assertEqual(
                    retains_run_prompt(payload, latest_run_id), expected
                )

    def test_batches_respect_row_and_byte_limits(self) -> None:
        rows = [{"id": index, "payload": "x" * 80} for index in range(20)]
        batches = list(split_batches(rows, max_rows=7, max_bytes=500))
        self.assertEqual(sum(len(batch) for batch in batches), 20)
        self.assertTrue(all(len(batch) <= 7 for batch in batches))
        self.assertTrue(
            all(len(compact_json(batch).encode()) <= 520 for batch in batches)
        )

    def test_snapshot_hash_is_stable(self) -> None:
        snapshot = {"objective": "Track", "values": [1, 2]}
        self.assertEqual(
            canonical_snapshot_hash(snapshot),
            canonical_snapshot_hash({"values": [1, 2], "objective": "Track"}),
        )

    def test_model_unavailable_log_is_protected(self) -> None:
        lines = ["[error] {\"status\": 429, \"message\": \"rate limit\"}"]
        lines.extend(f"[stderr] line {index}" for index in range(20))
        result = slim_logs(lines)
        self.assertEqual(len(result), 16)
        self.assertIn(lines[0], result)

    def test_legacy_attachment_without_sha256_backfilled_and_unreferenced_ignored(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "attachments").mkdir()
            (root / "attachments/.DS_Store").write_bytes(b"junk")
            (root / "attachments/legacy.png").write_bytes(b"png-bytes")
            db = root / "workspace.sqlite3"
            write_v4(db, root)
            conn = sqlite3.connect(db)
            conn.execute(
                "UPDATE tasks SET payload=? WHERE id=3",
                (
                    compact_json(
                        {
                            "id": 3,
                            "title": "Goal",
                            "project_id": 4,
                            "topic_id": 1,
                            "stage": "Done",
                            "archived": False,
                            "attachments": [
                                {
                                    "name": "legacy.png",
                                    "relative_path": "./attachments/legacy.png",
                                    "media_type": "image/x-custom",
                                    "size": 999,
                                }
                            ],
                        }
                    ),
                ),
            )
            conn.commit()
            conn.close()

            plan = build_plan(db, root)
            self.assertEqual(len(plan.attachments), 1)
            self.assertEqual(plan.attachments[0].relative_path, "attachments/legacy.png")
            task = json.loads(plan.tables["tasks"][0]["payload"])
            att = task["attachments"][0]
            self.assertEqual(att["relative_path"], "attachments/legacy.png")
            self.assertEqual(att["media_type"], "image/x-custom")
            self.assertEqual(att["size"], 9)
            self.assertEqual(att["content_sha256"], plan.attachments[0].sha256)

    def test_build_plan_excludes_automations_and_automation_attachments(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "attachments").mkdir()
            (root / "attachments/research.pdf").write_bytes(b"%PDF-research")
            (root / "attachments/local-only.pdf").write_bytes(b"%PDF-auto")
            db = root / "workspace.sqlite3"
            write_v4(db, root)
            conn = sqlite3.connect(db)
            conn.execute(
                "UPDATE tasks SET payload=? WHERE id=3",
                (
                    compact_json(
                        {
                            "id": 3,
                            "title": "Goal",
                            "project_id": 4,
                            "topic_id": 1,
                            "stage": "Done",
                            "archived": False,
                            "attachments": [
                                {
                                    "name": "research.pdf",
                                    "relative_path": "attachments/research.pdf",
                                    "media_type": "application/pdf",
                                    "size": 13,
                                    "content_sha256": "old",
                                }
                            ],
                        }
                    ),
                ),
            )
            conn.execute(
                "INSERT INTO projects(position,id,kind,payload) VALUES (?,?,?,?)",
                (
                    1,
                    9,
                    "automation",
                    compact_json(
                        {
                            "id": 9,
                            "name": "Automations",
                            "key": "AUTO9",
                            "directory": str(root / "automations"),
                            "kind": "automation",
                        }
                    ),
                ),
            )
            conn.execute(
                "INSERT INTO tasks(position,id,project_id,topic_id,stage,archived,automation_id,payload) "
                "VALUES (?,?,?,?,?,?,?,?)",
                (
                    1,
                    30,
                    9,
                    20,
                    "Done",
                    0,
                    10,
                    compact_json(
                        {
                            "id": 30,
                            "title": "Auto task",
                            "project_id": 9,
                            "topic_id": 20,
                            "stage": "Done",
                            "archived": False,
                            "automation_id": 10,
                            "attachments": [
                                {
                                    "name": "local-only.pdf",
                                    "relative_path": "attachments/local-only.pdf",
                                    "media_type": "application/pdf",
                                    "size": 9,
                                    "content_sha256": "auto",
                                }
                            ],
                        }
                    ),
                ),
            )
            conn.execute(
                "INSERT INTO automations(position,id,project_id,status,updated_at,payload) "
                "VALUES (?,?,?,?,?,?)",
                (0, 10, 9, "enabled", 100, compact_json({"id": 10, "project_id": 9})),
            )
            snap = {"prompt": "Check", "dir": f"{root}/automations"}
            snap_hash = canonical_snapshot_hash(snap)
            conn.execute(
                "INSERT INTO occurrence_snapshots(hash,payload,refs) VALUES (?,?,?)",
                (snap_hash, compact_json(snap), 1),
            )
            conn.execute(
                "INSERT INTO automation_occurrences("
                "position,id,automation_id,status,unread,activity_utc,activity_rank,"
                "activity_seq,reference_time,trigger_key,snapshot_hash,payload"
                ") VALUES (?,?,?,?,?,?,?,?,?,?,?,?)",
                (
                    0,
                    1,
                    10,
                    "Succeeded",
                    0,
                    100,
                    1,
                    1,
                    100,
                    "10:100",
                    snap_hash,
                    compact_json({"id": 1, "automation_id": 10, "reference_time": 100}),
                ),
            )
            conn.execute(
                "INSERT INTO runs(position,id,task_id,occurrence_id,status,research_kind,has_body,body_bytes,payload) "
                "VALUES (?,?,?,?,?,?,?,?,?)",
                (
                    1,
                    50,
                    30,
                    1,
                    "Succeeded",
                    "Collect",
                    1,
                    9,
                    compact_json(
                        {
                            "id": 50,
                            "task_id": 30,
                            "automation_occurrence_id": 1,
                            "status": "Succeeded",
                        }
                    ),
                ),
            )
            conn.execute(
                "INSERT INTO run_bodies(run_id,body) VALUES (?,?)",
                (50, "Auto body"),
            )
            conn.execute(
                "INSERT OR REPLACE INTO meta(key,payload) VALUES (?,?)",
                (
                    "topics",
                    compact_json(
                        [
                            {"id": 1, "project_id": 4, "name": "Topic", "archived": False},
                            {
                                "id": 20,
                                "project_id": 9,
                                "name": "Auto Topic",
                                "archived": False,
                                "automation_id": 10,
                            },
                        ]
                    ),
                ),
            )
            conn.execute(
                "INSERT OR REPLACE INTO meta(key,payload) VALUES (?,?)",
                (
                    "publications",
                    compact_json(
                        [
                            {"id": "pub-r", "topic": 1},
                            {"id": "pub-a", "topic": 20},
                        ]
                    ),
                ),
            )
            conn.execute(
                "INSERT OR REPLACE INTO meta(key,payload) VALUES (?,?)",
                (
                    "notification_jobs",
                    compact_json(
                        [
                            {"id": "job-r", "topic": 1, "occurrence": None},
                            {"id": "job-a", "topic": 20, "occurrence": 1},
                        ]
                    ),
                ),
            )
            conn.execute(
                "INSERT OR REPLACE INTO meta(key,payload) VALUES (?,?)",
                ("automation_schema_version", "1"),
            )
            conn.execute(
                "INSERT OR REPLACE INTO meta(key,payload) VALUES (?,?)",
                ("max_concurrent_automations", "2"),
            )
            conn.commit()
            conn.close()

            plan = build_plan(db, root)
            self.assertEqual([row["id"] for row in plan.tables["projects"]], [4])
            self.assertEqual([row["id"] for row in plan.tables["topics"]], [1])
            self.assertEqual([row["id"] for row in plan.tables["tasks"]], [3])
            self.assertEqual([row["id"] for row in plan.tables["runs"]], [5])
            self.assertEqual([row["run_id"] for row in plan.tables["run_bodies"]], [5])
            self.assertEqual([row["id"] for row in plan.tables["publications"]], ["pub-r"])
            self.assertEqual(plan.tables["automations"], [])
            self.assertEqual(plan.tables["occurrence_snapshots"], [])
            self.assertEqual(plan.tables["automation_occurrences"], [])
            self.assertEqual(
                [item.relative_path for item in plan.attachments],
                ["attachments/research.pdf"],
            )
            meta_map = {row["key"]: json.loads(row["payload"]) for row in plan.tables["meta"]}
            self.assertNotIn("automation_schema_version", meta_map)
            self.assertNotIn("max_concurrent_automations", meta_map)
            self.assertEqual(
                [job["id"] for job in meta_map["notification_jobs"]],
                ["job-r"],
            )

    def test_verify_remote_checks_attachment_bytes_and_deduplicates_hashes(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "attachments").mkdir()
            payload = b"%PDF-shared"
            (root / "attachments/paper.pdf").write_bytes(payload)
            (root / "attachments/copy.pdf").write_bytes(payload)
            db = root / "workspace.sqlite3"
            write_v4(db, root)
            conn = sqlite3.connect(db)
            conn.execute(
                "UPDATE tasks SET payload=? WHERE id=3",
                (
                    compact_json(
                        {
                            "id": 3,
                            "title": "Goal",
                            "project_id": 4,
                            "topic_id": 1,
                            "stage": "Done",
                            "archived": False,
                            "attachments": [
                                {
                                    "name": "paper.pdf",
                                    "relative_path": "attachments/paper.pdf",
                                    "media_type": "application/pdf",
                                    "size": len(payload),
                                },
                                {
                                    "name": "copy.pdf",
                                    "relative_path": "attachments/copy.pdf",
                                    "media_type": "application/pdf",
                                    "size": len(payload),
                                },
                            ],
                        }
                    ),
                ),
            )
            conn.commit()
            conn.close()

            plan = build_plan(db, root)
            self.assertEqual(len(plan.attachments), 2)

            class FakeClient:
                def __init__(self, corrupted: bool = False) -> None:
                    self.r2: dict[str, bytes] = {}
                    self.corrupted = corrupted

                def head_attachment(self, sha: str) -> bool:
                    return sha in self.r2

                def put_attachment(self, attachment) -> None:
                    self.r2[attachment.sha256] = attachment.source.read_bytes()

                def get_attachment(self, sha: str) -> bytes:
                    return b"corrupt" if self.corrupted else self.r2[sha]

                def json(self, method: str, path: str, value=None):
                    if path == "/v1/bootstrap":
                        return {
                            table: rows
                            for table, rows in plan.tables.items()
                            if table != "run_bodies"
                        }
                    if path == "/v1/migrate/verify":
                        return {
                            "server_rev": 1,
                            "tables": {"run_bodies": {"rows": len(plan.tables["run_bodies"])}},
                            "attachments": {"rows": len(self.r2)},
                        }
                    if path.startswith("/v1/runs/") and path.endswith("/body"):
                        run_id = int(path.split("/")[3])
                        for row in plan.tables["run_bodies"]:
                            if row["run_id"] == run_id:
                                return {"run_id": run_id, "body": row["body"]}
                    raise AssertionError(f"Unexpected {method} {path}")

            client = FakeClient()
            upload_attachments(client, plan.attachments)
            self.assertEqual(len(client.r2), 1)
            verify_remote(client, plan)

            corrupt_client = FakeClient(corrupted=True)
            corrupt_client.r2 = dict(client.r2)
            with self.assertRaises(MigrationError) as captured:
                verify_remote(corrupt_client, plan)
            self.assertIn("byte mismatch", str(captured.exception))


if __name__ == "__main__":
    unittest.main()
