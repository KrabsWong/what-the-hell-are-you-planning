# Hybrid Automations One-Time Cutover and Cleanup Runbook

**Related:** [SOLUTION_REMOTE_DB.md](../docs/SOLUTION_REMOTE_DB.md), [RELEASING.md](RELEASING.md)

## Scope: One-Time Transition Work

The migration and split CLIs introduced for the remote D1 rollout and the hybrid local-automations split are **one-time cutover tools**, not permanent runtime dependencies:

- `script/split_local_automations.py` (with `script/test_split_local_automations.py`) exists solely to export each device's existing Automations out of Cloudflare D1 into `<data_dir>/automations.sqlite3` and then prune automation rows from D1.
- `script/migrate_remote_db.py` (with `script/test_migrate_remote_db.py`) exists for one-time seeding/verification of a legacy local `workspace.sqlite3` (schema v3 or v4) into an empty remote D1 + R2 workspace.
- Once every Mac runs the hybrid build (`storage_mode: "remote"`) and D1 has been pruned, new automations are created and persisted directly in each device's local `<data_dir>/automations.sqlite3` without any migration script.

## Current Cutover Status (2026-12-02)

As of this commit:

- **Primary Mac (`device_id: 1`, ID bucket `< 10000`)**: Completed. `automations.sqlite3` (`id=1..4`) has been exported locally, live remote bootstrap/refresh hydration passed, and `/Applications/Planning.app` is running the signed hybrid release binary.
- **Secondary Mac (`device_id: 2`, ID bucket `>= 10000`)**: Pending cutover (`id=10001..10004`).
- **Remote D1 (`wthayp-prod`)**: Automation rows are still retained in D1 until the secondary Mac finishes exporting and verifying its local `automations.sqlite3`.

## Step 1: Cut Over the Secondary Mac

On the secondary Mac, confirm `~/Library/Application Support/What the hell are you planning/remote-config.json` (mode `0600`) has `"storage_mode": "remote"` and `local_workspace_dir` set, then pull and build:

```bash
git pull --ff-only
cargo build --release
```

Quit the running `Planning` app so it releases `workspace.lock` and stops polling D1:

```bash
osascript -e 'tell application "Planning" to quit'
pgrep -fl '/Applications/Planning.app/Contents/MacOS/what-the-hell-are-you-planning' || echo "EXITED"
```

Preview and export the secondary device's automation bucket (`id >= 10000`) to `<local_workspace_dir>/workspace/automations.sqlite3`:

```bash
python3 script/split_local_automations.py export-remote --min-id 10000
python3 script/split_local_automations.py export-remote --min-id 10000 --apply
```

Install, ad-hoc sign, verify, and launch the updated app bundle:

```bash
cp target/release/what-the-hell-are-you-planning /Applications/Planning.app/Contents/MacOS/what-the-hell-are-you-planning
/usr/bin/codesign --force --sign - /Applications/Planning.app
/usr/bin/codesign --verify --deep --strict /Applications/Planning.app
/usr/bin/open -a /Applications/Planning.app
```

Verify in the running app on **both** Macs that:

1. Ordinary Research projects, topics, tasks, reports, and attachments sync via D1 + R2 as expected.
2. Each Mac shows only its own local Automations (`id=1..4` on the primary Mac, `id=10001..10004` on the secondary Mac) and creates/runs occurrences locally.

> [!NOTE]
> Leave each machine's legacy `<local_workspace_dir>/workspace/workspace.sqlite3` untouched as a read-only backup during verification. The hybrid build intentionally never auto-imports legacy `workspace.sqlite3` files into `automations.sqlite3` to avoid ID collisions.

## Step 2: Prune Automations from Remote D1 (Once)

Only after **all** devices are running the hybrid build and have verified their local `automations.sqlite3`, run `prune-remote` once from any machine with `remote-config.json`:

```bash
python3 script/split_local_automations.py prune-remote
python3 script/split_local_automations.py prune-remote --apply
```

This deletes all automation-owned rows (`automations`, `automation_occurrences`, `occurrence_snapshots`, `ProjectKind::Automation` projects, and automation-owned topics, research requests, tasks, runs, run bodies, publications, notification jobs, and automation metadata keys) from D1 while keeping ordinary Research data intact.

Optionally clear stale rows from the legacy `automation_leases` table:

```bash
npx wrangler d1 execute wthayp-prod --remote --command "DELETE FROM automation_leases;"
```

## Step 3: Post-Cutover Cleanup Checklist

Once Step 1 and Step 2 are complete and verified, clean up the one-time artifacts in order:

### 1. Remove temporary cutover scripts (repository)

Verify no code or CI references remain (`rg -n "split_local_automations|migrate_remote_db"`), then delete the temporary scripts and their unit tests:

```bash
git rm script/split_local_automations.py script/test_split_local_automations.py
```

If you no longer need to seed a fresh empty D1 from a pre-remote `workspace.sqlite3`, you can remove the initial migration script as well (note that `script/split_local_automations.py` imports helpers from `script/migrate_remote_db.py`, so never delete `migrate_remote_db.py` before removing `split_local_automations.py`):

```bash
git rm script/migrate_remote_db.py script/test_migrate_remote_db.py
```

Update `docs/SOLUTION_REMOTE_DB.md` (append a dated entry to `Update log`) and archive or remove this runbook if no longer needed.

### 2. Optional Worker & D1 cleanup (`services/remote-sync/`)

Do **not** do this until every device is running the hybrid build and Step 2 (`prune-remote --apply`) has completed:

- In `services/remote-sync/src/index.ts` (and `services/remote-sync/test/worker.test.ts`), remove the deprecated lease and automation-activity endpoints no longer called by hybrid clients:
  - `POST /v1/leases/acquire`
  - `POST /v1/leases/renew`
  - `POST /v1/leases/release`
  - `GET /v1/automations/:id/activity`
  - (Optionally `POST /v1/migrate/batch` and `GET /v1/migrate/verify` once `migrate_remote_db.py` is retired.)
- Run Worker tests and redeploy:
  ```bash
  node --test services/remote-sync/test/worker.test.ts
  cd services/remote-sync && npx wrangler deploy
  ```
- Existing empty automation tables in D1 (`automations`, `automation_occurrences`, `occurrence_snapshots`, `automation_leases`) may be left empty or dropped later via a dedicated D1 migration (`DROP TABLE IF EXISTS ...`) after the Worker no longer queries them.

### 3. Optional local backup cleanup (per Mac)

After confirming stability over several days, you may archive or delete pre-migration local files under `<local_workspace_dir>/workspace/` (such as `workspace.sqlite3`, `before-schema-v4-*.sqlite3`, and `workspace.before-path-upgrade-*.sqlite3`) to reclaim disk space. Do **not** delete `automations.sqlite3`, `cache/`, `report-publishing/`, or `attachments/`.
