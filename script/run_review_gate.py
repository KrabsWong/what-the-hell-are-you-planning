#!/usr/bin/env python3
"""Run all standalone offline QA modes from a frozen candidate.

Crash-parent integration tests and native interaction/performance acceptance
remain separate required gates; exit zero here covers only this ledger.

The ledger enumerates every QA entrypoint compiled into ``src/main.rs`` so the
reviewed candidate is exercised end to end. Entries that disappear from the
source fail the historical coverage check closed, and a non-zero exit from any
entry fails the ledger. Separate crash-child entrypoints are listed for the
parent crash tests instead of being executed directly here.
"""
import argparse, hashlib, json, os, pathlib, re, shutil, subprocess, time

GUARD_ARGUMENT = '--qa-independent-invalid-guard'
CRASH_CHILDREN = {'--qa-dispatch-crash': 'dispatch_admission_crash'}


def gate_failures(results):
    """Every non-passed entry fails the ledger."""
    return [result['entry'] for result in results if result.get('status') != 'passed']


def gate_summary(results):
    failures = gate_failures(results)
    return {
        'overall': 'failed' if failures else 'passed',
        'required_entries': len(results),
        'required_passed': sum(1 for result in results if result.get('status') == 'passed'),
        'gating_failures': failures,
    }


def self_test():
    passed = {'entry': '--qa-example', 'status': 'passed'}
    failed = {'entry': '--qa-broken', 'status': 'failed'}
    timed_out = {'entry': '--qa-slow', 'status': 'timeout'}
    assert gate_failures([]) == []
    assert gate_failures([passed]) == []
    assert gate_failures([passed, failed]) == ['--qa-broken']
    assert gate_failures([timed_out]) == ['--qa-slow']
    assert gate_summary([]) == {
        'overall': 'passed',
        'required_entries': 0,
        'required_passed': 0,
        'gating_failures': [],
    }
    summary = gate_summary([passed, failed, timed_out])
    assert summary['overall'] == 'failed'
    assert summary['required_entries'] == 3 and summary['required_passed'] == 1
    assert summary['gating_failures'] == ['--qa-broken', '--qa-slow']
    assert gate_summary([passed])['overall'] == 'passed'
    print('RUNNER_SELF_TEST status=ok cases=4')


parser = argparse.ArgumentParser()
parser.add_argument('--self-test', action='store_true', help='Run in-memory classification checks only')
parser.add_argument('--output')
parser.add_argument('--source-root', help='Frozen source used to build the reviewed candidate')
parser.add_argument('--binary', help='Reviewed immutable QA-enabled candidate')
parser.add_argument('--expected-sha256', help='SHA-256 from the reviewed candidate build manifest')
args = parser.parse_args()
if args.self_test:
    self_test()
    raise SystemExit(0)
if not all((args.output, args.source_root, args.binary, args.expected_sha256)):
    parser.error('--output, --source-root, --binary and --expected-sha256 are required')
root = pathlib.Path.cwd()
out = pathlib.Path(args.output).resolve()
out.mkdir(parents=True, exist_ok=False)
built_binary = pathlib.Path(args.binary).resolve()
expected_hash = args.expected_sha256.lower()
if len(expected_hash) != 64 or any(c not in '0123456789abcdef' for c in expected_hash):
    raise SystemExit('Invalid expected SHA-256')
if hashlib.sha256(built_binary.read_bytes()).hexdigest() != expected_hash:
    raise SystemExit('Candidate hash does not match the reviewed build; no command executed')
binary = out / 'qa-candidate'
shutil.copy2(built_binary, binary)
if hashlib.sha256(binary.read_bytes()).hexdigest() != expected_hash:
    raise SystemExit('Candidate changed while copying; no command executed')
# The reviewed source must implement this fail-closed guard before startup.
guard = subprocess.run([str(binary), GUARD_ARGUMENT], capture_output=True, text=True, timeout=15)
(out / 'qa-guard.log').write_text(guard.stdout + guard.stderr)
if guard.returncode != 2 or 'No workspace was opened.' not in guard.stderr:
    raise SystemExit('Candidate failed the startup guard; release gate aborted')
source_root = pathlib.Path(args.source_root).resolve()
main_source = (source_root/'src/main.rs').read_text()
flags = set(re.findall(r'arg == "(--qa[^" ]*)"', main_source))
historical = json.loads((root/'docs/qa/qa-entrypoint-index.json').read_text())
assert {entry['entry'] for entry in historical} <= flags, 'Historical coverage disappeared; review explicitly'
assert set(CRASH_CHILDREN) <= flags, 'Required crash-child entrypoints are missing'
entries = [{'entry': flag, 'argv': [flag]} for flag in sorted(flags - set(CRASH_CHILDREN))]

manifest = {
    'binary_sha256': hashlib.sha256(binary.read_bytes()).hexdigest(),
    'guard_exit': guard.returncode,
    'source_hash_note': 'Frozen-source inventory; reviewed build manifest is still required to prove binary/source provenance.',
    'frozen_source_sha256': {str(p.relative_to(source_root)): hashlib.sha256(p.read_bytes()).hexdigest() for p in sorted((source_root/'src').glob('*.rs'))},
    'source_root': str(source_root),
    'required_separate_crash_tests': CRASH_CHILDREN,
    'scope': 'All standalone offline QA modes; parent crash tests and native matrix require separate evidence.',
    'results': [],
}
env = dict(os.environ)
env['PATH'] = '/opt/homebrew/opt/node@24/bin:' + env.get('PATH', '')
for entry in entries:
    flag = entry['entry']
    log = out/(flag.lstrip('-')+'.log')
    started = time.time()
    print('START', flag, flush=True)
    with log.open('w') as stream:
        try:
            result = subprocess.run([str(binary), *entry['argv']], env=dict(env), stdout=stream, stderr=subprocess.STDOUT, timeout=1200)
            code = result.returncode
            status = 'passed' if code == 0 else 'failed'
        except subprocess.TimeoutExpired:
            code, status = None, 'timeout'
            stream.write('\n[timeout] Independent gate exceeded 1200 seconds. Diagnose before changing bounds.\n')
    manifest['results'].append({
        'entry': flag,
        'status': status,
        'exit_code': code,
        'elapsed_seconds': round(time.time()-started, 2),
        'log': log.name,
        'alias_note': entry.get('note', ''),
    })
    (out/'index.json').write_text(json.dumps(manifest, indent=2)+'\n')
    print('END', flag, status, code, flush=True)

summary = gate_summary(manifest['results'])
failures = summary['gating_failures']
manifest['summary'] = summary
(out/'index.json').write_text(json.dumps(manifest, indent=2)+'\n')
print(
    'GATE_SUMMARY overall={} required_passed={}/{} gating_failures={}'.format(
        manifest['summary']['overall'],
        manifest['summary']['required_passed'],
        manifest['summary']['required_entries'],
        failures or 'none',
    ),
    flush=True,
)
raise SystemExit(1 if failures else 0)
