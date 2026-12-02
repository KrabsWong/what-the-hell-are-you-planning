#!/usr/bin/env python3

import hashlib
import json
import sqlite3
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from migrate_remote_db import MigrationError, canonical_snapshot_hash, compact_json  # noqa: E402
from split_local_automations import (  # noqa: E402
    RemoteConfigInfo,
    apply_prune_remote,
    assert_no_id_collisions,
    build_export_selection,
    build_prune_plan,
    ensure_local_attachments,
    fetch_selected_run_bodies,
    write_local_automations_db,
)


def sample_bootstrap() -> dict:
    snap_a = {"objective": "Check A", "dir": "automations"}
    snap_b = {"objective": "Check B", "dir": "automations"}
    hash_a = canonical_snapshot_hash(snap_a)
    hash_b = canonical_snapshot_hash(snap_b)
    att_bytes = b"%PDF-auto-material"
    att_sha = hashlib.sha256(att_bytes).hexdigest()

    return {
        "server_rev": 7,
        "meta": [
            {"key": "next_id", "payload": "20000"},
            {"key": "run_id_floor", "payload": "20000"},
            {"key": "automation_schema_version", "payload": "1"},
            {"key": "max_concurrent_automations", "payload": "3"},
            {"key": "request_plan:50:1", "payload": "500"},
            {"key": "request_plan:10050:1", "payload": "10500"},
            {"key": "request_plan:1:1", "payload": "90"},
            {
                "key": "notification_jobs",
                "payload": compact_json(
                    [
                        {"id": "job-r", "topic": 1, "occurrence": None},
                        {"id": "job-a", "topic": 20, "occurrence": 300},
                        {"id": "job-b", "topic": 10020, "occurrence": 10300},
                    ]
                ),
            },
        ],
        "projects": [
            {
                "position": 0,
                "id": 2,
                "kind": "user",
                "payload": compact_json({"id": 2, "name": "Research", "kind": "user"}),
            },
            {
                "position": 1,
                "id": 5,
                "kind": "automation",
                "payload": compact_json({"id": 5, "name": "Automations", "kind": "automation"}),
            },
        ],
        "topics": [
            {
                "position": 0,
                "id": 1,
                "project_id": 2,
                "payload": compact_json({"id": 1, "project_id": 2, "name": "Ordinary"}),
            },
            {
                "position": 1,
                "id": 20,
                "project_id": 5,
                "payload": compact_json(
                    {"id": 20, "project_id": 5, "name": "Auto A", "automation_id": 10}
                ),
            },
            {
                "position": 2,
                "id": 10020,
                "project_id": 5,
                "payload": compact_json(
                    {"id": 10020, "project_id": 5, "name": "Auto B", "automation_id": 10010}
                ),
            },
        ],
        "research_requests": [
            {
                "position": 0,
                "id": 1,
                "owner_key": "project:2",
                "payload": compact_json(
                    {"id": 1, "project_id": 2, "topic_id": 1, "planning_run_id": 90}
                ),
            },
            {
                "position": 1,
                "id": 50,
                "owner_key": "project:5",
                "payload": compact_json(
                    {
                        "id": 50,
                        "project_id": 5,
                        "topic_id": None,
                        "automation_id": 10,
                        "planning_run_id": 500,
                        "goal_ids": [],
                    }
                ),
            },
            {
                "position": 2,
                "id": 10050,
                "owner_key": "project:5",
                "payload": compact_json(
                    {
                        "id": 10050,
                        "project_id": 5,
                        "topic_id": None,
                        "automation_id": 10010,
                        "planning_run_id": 10500,
                        "goal_ids": [],
                    }
                ),
            },
        ],
        "tasks": [
            {
                "position": 0,
                "id": 3,
                "project_id": 2,
                "topic_id": 1,
                "stage": "Done",
                "archived": 0,
                "automation_id": None,
                "payload": compact_json({"id": 3, "project_id": 2, "topic_id": 1}),
            },
            {
                "position": 1,
                "id": 300,
                "project_id": 5,
                "topic_id": 20,
                "stage": "Done",
                "archived": 0,
                "automation_id": 10,
                "payload": compact_json(
                    {
                        "id": 300,
                        "project_id": 5,
                        "topic_id": 20,
                        "automation_id": 10,
                        "attachments": [
                            {
                                "name": "brief.pdf",
                                "relative_path": "attachments/brief.pdf",
                                "media_type": "application/pdf",
                                "size": len(att_bytes),
                                "content_sha256": att_sha,
                            }
                        ],
                    }
                ),
            },
            {
                "position": 2,
                "id": 10300,
                "project_id": 5,
                "topic_id": 10020,
                "stage": "Done",
                "archived": 0,
                "automation_id": 10010,
                "payload": compact_json(
                    {"id": 10300, "project_id": 5, "topic_id": 10020, "automation_id": 10010}
                ),
            },
        ],
        "policies": [],
        "automations": [
            {
                "position": 0,
                "id": 10,
                "project_id": 5,
                "status": "Enabled",
                "updated_at": 100,
                "payload": compact_json(
                    {
                        "id": 10,
                        "project_id": 5,
                        "name": "Mac 1 Task",
                        "status": "enabled",
                        "plan_binding": {"project_id": 5, "request_id": 50, "revision": 1},
                    }
                ),
            },
            {
                "position": 1,
                "id": 10010,
                "project_id": 5,
                "status": "Enabled",
                "updated_at": 200,
                "payload": compact_json(
                    {
                        "id": 10010,
                        "project_id": 5,
                        "name": "Mac 2 Task",
                        "status": "enabled",
                        "plan_binding": {"project_id": 5, "request_id": 10050, "revision": 1},
                    }
                ),
            },
        ],
        "occurrence_snapshots": [
            {"hash": hash_a, "payload": compact_json(snap_a), "refs": 1},
            {"hash": hash_b, "payload": compact_json(snap_b), "refs": 1},
        ],
        "automation_occurrences": [
            {
                "position": 0,
                "id": 300,
                "automation_id": 10,
                "status": "Succeeded",
                "unread": 0,
                "activity_utc": 100,
                "activity_rank": 1,
                "activity_seq": 1,
                "reference_time": 100,
                "trigger_key": "scheduled:10:100",
                "snapshot_hash": hash_a,
                "payload": compact_json(
                    {
                        "id": 300,
                        "automation_id": 10,
                        "status": "Succeeded",
                        "reference_time": 100,
                        "trigger_key": "scheduled:10:100",
                        "research_goal_id": 300,
                        "research_goal_ids": [300],
                        "research_topic_id": 20,
                        "run_ids": [501],
                        "final_run_id": 501,
                    }
                ),
            },
            {
                "position": 1,
                "id": 10300,
                "automation_id": 10010,
                "status": "Succeeded",
                "unread": 0,
                "activity_utc": 200,
                "activity_rank": 1,
                "activity_seq": 2,
                "reference_time": 200,
                "trigger_key": "scheduled:10010:200",
                "snapshot_hash": hash_b,
                "payload": compact_json(
                    {
                        "id": 10300,
                        "automation_id": 10010,
                        "status": "Succeeded",
                        "reference_time": 200,
                        "trigger_key": "scheduled:10010:200",
                        "research_goal_id": 10300,
                        "research_goal_ids": [10300],
                        "research_topic_id": 10020,
                        "run_ids": [10501],
                        "final_run_id": 10501,
                    }
                ),
            },
        ],
        "runs": [
            {
                "position": 0,
                "id": 90,
                "task_id": 0,
                "occurrence_id": None,
                "status": "Succeeded",
                "has_body": 1,
                "payload": compact_json({"id": 90, "task_id": 0, "project_plan": 2}),
            },
            {
                "position": 1,
                "id": 500,
                "task_id": 0,
                "occurrence_id": None,
                "status": "Succeeded",
                "has_body": 0,
                "payload": compact_json(
                    {
                        "id": 500,
                        "task_id": 0,
                        "project_plan": 5,
                        "planning_owner": {"request_id": 50, "revision": 1, "automation_id": 10},
                    }
                ),
            },
            {
                "position": 2,
                "id": 501,
                "task_id": 300,
                "occurrence_id": 300,
                "status": "Succeeded",
                "has_body": 1,
                "payload": compact_json(
                    {"id": 501, "task_id": 300, "automation_occurrence_id": 300}
                ),
            },
            {
                "position": 3,
                "id": 10500,
                "task_id": 0,
                "occurrence_id": None,
                "status": "Succeeded",
                "has_body": 0,
                "payload": compact_json(
                    {
                        "id": 10500,
                        "task_id": 0,
                        "project_plan": 5,
                        "planning_owner": {
                            "request_id": 10050,
                            "revision": 1,
                            "automation_id": 10010,
                        },
                    }
                ),
            },
            {
                "position": 4,
                "id": 10501,
                "task_id": 10300,
                "occurrence_id": 10300,
                "status": "Succeeded",
                "has_body": 1,
                "payload": compact_json(
                    {"id": 10501, "task_id": 10300, "automation_occurrence_id": 10300}
                ),
            },
        ],
        "publications": [
            {
                "position": 0,
                "id": "pub-r",
                "payload": compact_json({"id": "pub-r", "topic": 1}),
            },
            {
                "position": 1,
                "id": "pub-a",
                "payload": compact_json({"id": "pub-a", "topic": 20}),
            },
            {
                "position": 2,
                "id": "pub-b",
                "payload": compact_json({"id": "pub-b", "topic": 10020}),
            },
        ],
    }


class SplitLocalAutomationsTests(unittest.TestCase):
    def test_export_filter_selects_one_device_slice_and_writes_valid_v4(self) -> None:
        bootstrap = sample_bootstrap()
        selection = build_export_selection(
            bootstrap,
            explicit_ids=None,
            min_id=None,
            max_id=9999,
            include_all=False,
        )
        assert_no_id_collisions(selection)
        self.assertEqual([int(p["id"]) for _, p in selection.automations], [10])
        self.assertEqual([int(p["id"]) for _, p in selection.occurrences], [300])
        self.assertEqual([int(p["id"]) for _, p in selection.tasks], [300])
        self.assertEqual([int(p["id"]) for _, p in selection.runs], [500, 501])
        self.assertEqual([int(p["id"]) for p in selection.topics], [20])
        self.assertEqual([int(p["id"]) for p in selection.requests], [50])
        self.assertEqual([str(p["id"]) for p in selection.publications], ["pub-a"])
        self.assertEqual([str(j["id"]) for j in selection.notification_jobs], ["job-a"])
        self.assertEqual(set(selection.plan_mappings.keys()), {"request_plan:50:1"})

        att_bytes = b"%PDF-auto-material"
        att_sha = hashlib.sha256(att_bytes).hexdigest()

        class FakeClient:
            def json(self, method: str, path: str, value=None):
                if path == "/v1/runs/501/body":
                    return {"run_id": 501, "body": "Report A"}
                raise AssertionError(f"Unexpected {method} {path}")

            def get_attachment(self, sha: str) -> bytes:
                self.assert_sha = sha
                return att_bytes

        client = FakeClient()
        bodies = fetch_selected_run_bodies(client, selection.runs)
        self.assertEqual(bodies, {501: "Report A"})

        with tempfile.TemporaryDirectory() as directory:
            data_dir = Path(directory)
            downloaded = ensure_local_attachments(client, selection, data_dir)
            self.assertEqual(downloaded, 1)
            self.assertEqual(client.assert_sha, att_sha)
            self.assertEqual(
                (data_dir / "attachments/brief.pdf").read_bytes(), att_bytes
            )
            out = data_dir / "automations.sqlite3"
            write_local_automations_db(out, selection, bodies, force=False)
            with self.assertRaises(MigrationError):
                write_local_automations_db(out, selection, bodies, force=False)

            conn = sqlite3.connect(out)
            self.assertEqual(conn.execute("PRAGMA user_version").fetchone()[0], 4)
            self.assertEqual(conn.execute("SELECT COUNT(*) FROM automations").fetchone()[0], 1)
            self.assertEqual(conn.execute("SELECT COUNT(*) FROM runs").fetchone()[0], 2)
            self.assertEqual(
                conn.execute("SELECT body FROM run_bodies WHERE run_id=501").fetchone()[0],
                "Report A",
            )
            self.assertEqual(
                json.loads(
                    conn.execute("SELECT payload FROM meta WHERE key='appearance'").fetchone()[0]
                ),
                "light",
            )
            self.assertEqual(
                json.loads(
                    conn.execute(
                        "SELECT payload FROM meta WHERE key='interface_language'"
                    ).fetchone()[0]
                ),
                "english",
            )
            self.assertEqual(
                json.loads(
                    conn.execute(
                        "SELECT payload FROM meta WHERE key='research_config'"
                    ).fetchone()[0]
                )["output_language"],
                "auto",
            )
            conn.close()

    def test_collision_check_rejects_overlapping_ids(self) -> None:
        bootstrap = sample_bootstrap()
        bootstrap["tasks"].append(
            {
                "position": 9,
                "id": 300,
                "project_id": 2,
                "topic_id": 1,
                "stage": "Done",
                "archived": 0,
                "automation_id": None,
                "payload": compact_json({"id": 300, "project_id": 2, "topic_id": 1}),
            }
        )
        selection = build_export_selection(
            bootstrap,
            explicit_ids=[10],
            min_id=None,
            max_id=None,
            include_all=False,
        )
        with self.assertRaises(MigrationError) as captured:
            assert_no_id_collisions(selection)
        self.assertIn("task IDs collide", str(captured.exception))

    def test_prune_remote_deletes_only_automation_data(self) -> None:
        bootstrap = sample_bootstrap()
        deletions, metadata_updates, counts = build_prune_plan(bootstrap)
        self.assertEqual(counts["automations"], 2)
        self.assertEqual(counts["automation_occurrences"], 2)
        self.assertEqual(counts["projects"], 1)
        self.assertEqual(counts["topics"], 2)
        self.assertEqual(counts["research_requests"], 2)
        self.assertEqual(counts["tasks"], 2)
        self.assertEqual(counts["runs"], 4)
        self.assertEqual(counts["run_bodies"], 2)
        self.assertEqual(counts["publications"], 2)
        self.assertEqual(counts["notification_jobs"], 2)
        self.assertEqual(len(metadata_updates), 1)
        self.assertEqual(json.loads(metadata_updates[0]["payload"]), [{"id": "job-r", "topic": 1, "occurrence": None}])

        class FakePruneClient:
            def __init__(self, state: dict) -> None:
                self.state = state
                self.commits: list[dict] = []

            def json(self, method: str, path: str, value=None):
                if method == "GET" and path == "/v1/bootstrap":
                    return json.loads(json.dumps(self.state))
                if method == "POST" and path == "/v1/commit":
                    self.commits.append(value)
                    assert value["expected_rev"] == self.state["server_rev"]
                    self.state["server_rev"] += 1
                    for upd in value.get("metadata") or []:
                        for row in self.state["meta"]:
                            if row["key"] == upd["key"]:
                                row["payload"] = upd["payload"]
                    for deletion in value.get("deletions") or []:
                        table = deletion["table"]
                        key = deletion["key"]
                        if table == "meta":
                            self.state["meta"] = [
                                r for r in self.state["meta"] if r["key"] != key
                            ]
                        elif table == "occurrence_snapshots":
                            self.state[table] = [
                                r for r in self.state[table] if r["hash"] != key
                            ]
                        elif table == "run_bodies":
                            continue
                        else:
                            self.state[table] = [
                                r for r in self.state[table] if r["id"] != key
                            ]
                    return {"server_rev": self.state["server_rev"], "already_durable": False}
                raise AssertionError(f"Unexpected {method} {path}")

        client = FakePruneClient(bootstrap)
        result = apply_prune_remote(
            client,
            RemoteConfigInfo(
                api_base_url="https://sync.example.com",
                auth_token="tok",
                device_id=2,
                data_dir=None,
            ),
        )
        self.assertEqual(result["commits"], 1)
        self.assertEqual([r["id"] for r in client.state["projects"]], [2])
        self.assertEqual([r["id"] for r in client.state["tasks"]], [3])
        self.assertEqual([r["id"] for r in client.state["runs"]], [90])
        self.assertEqual([r["id"] for r in client.state["publications"]], ["pub-r"])
        self.assertEqual(client.state["automations"], [])
        self.assertEqual(client.state["automation_occurrences"], [])


if __name__ == "__main__":
    unittest.main()
