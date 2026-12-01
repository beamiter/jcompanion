#!/usr/bin/env python3
"""Run the coordinator and real session host together with local provider fixtures."""
import argparse
import copy
import hashlib
import json
import os
from pathlib import Path
import shlex
import socket
import subprocess
import time
import unittest
import uuid

import delegation_contracts as delegation
import ipc_contracts as ipc


WORKSPACE_BINARY = None
APPLICATION = "fixture"
OBSERVATIONS = []


class Recovery(delegation.DelegationContracts):
    def setUp(self):
        self.provider_baseline = None
        self.expected_task_starts = 0
        self.checkpoints = []
        super().setUp()

    def handed_off(self, *args, **kwargs):
        if not args and "name" not in kwargs and APPLICATION != "fixture":
            kwargs["name"] = f"{APPLICATION}-fixture-origin"
        result = super().handed_off(*args, **kwargs)
        self.provider_baseline = len(self.requests())
        self.assertEqual(self.provider_baseline, 1, "one synthetic proposal request")
        return result

    def tearDown(self):
        if self.provider_baseline is not None:
            provider_requests = len(self.requests())
            trace = self.root / "claude/invocations"
            task_starts = len(trace.read_text().splitlines()) if trace.exists() else 0
            OBSERVATIONS.append({
                "test": self._testMethodName,
                "app": APPLICATION, "namespace": self.namespace,
                "draft_command": self.draft_command,
                "provider_requests_before_recovery": self.provider_baseline,
                "provider_requests_after_recovery": provider_requests,
                "task_provider_starts": task_starts,
                "expected_task_provider_starts": self.expected_task_starts,
                "checkpoints": self.checkpoints,
            })
            self.assertEqual(provider_requests, self.provider_baseline,
                             "recovery/replay made an extra simulated provider request")
            self.assertEqual(task_starts, self.expected_task_starts,
                             "recovery/replay started a task provider")

    def start(self):
        self.workspace = self.root / "workspace"
        self.namespace = (
            "aether:workspace-native" if APPLICATION == "aether" else
            "eva:fixture" if APPLICATION == "fixture" else
            f"{APPLICATION}:{self.root / 'config' / APPLICATION / 'config.toml'}"
        )
        self.draft_command = "SaveNativeDraft" if APPLICATION == "aether" else "SaveEvaDraft"
        self.env["JTERM_WORKSPACE_STATE_DIR"] = str(self.workspace)
        # Keep the daemon's default path lookup inside the fixture as well.
        # No GUI or compositor is launched by this component test.
        self.env.update(HOME=str(self.root), XDG_STATE_HOME=str(self.root / "state"),
                        XDG_CONFIG_HOME=str(self.root / "config"),
                        XDG_CACHE_HOME=str(self.root / "cache"))
        super().start()

    def crash_coordinator(self):
        self.process.kill()
        self.process.wait(timeout=5)
        for peer in self.peers:
            peer.close()
        self.peers.clear()

    def disconnect_host(self, host):
        host.close()
        self.peers.remove(host)

    def start_workspace(self):
        process = subprocess.Popen(
            [str(WORKSPACE_BINARY), "--jterm-session-host"],
            env={"HOME": str(self.root), "PATH": os.defpath,
                 "JTERM_WORKSPACE_STATE_DIR": str(self.workspace)},
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        self.addCleanup(self.stop_workspace, process)
        deadline = time.monotonic() + 5
        while True:
            try:
                self.workspace_command("Refresh")
                return process
            except OSError:
                self.assertLess(time.monotonic(), deadline, "the real workspace host did not listen")
                time.sleep(.02)

    @staticmethod
    def stop_workspace(process):
        if process.poll() is None:
            process.kill()
            process.wait(timeout=5)

    def workspace_command(self, command, *, expect_error=False):
        packet = {"Command": {"version": 2, "command": command}}
        with socket.socket(socket.AF_UNIX) as client:
            client.settimeout(5)
            client.connect(str(self.workspace / "run/host.sock"))
            client.sendall(json.dumps(packet).encode() + b"\n")
            with client.makefile("rb") as reader:
                reply = json.loads(reader.readline(4 * 1024 * 1024))
        if expect_error:
            self.assertIn("Err", reply["Reply"], reply)
            return reply["Reply"]["Err"]
        self.assertIn("Ok", reply["Reply"], reply)
        return reply["Reply"]["Ok"]

    def launch_fixture(self, handoff, *, correct_revision, validation=None,
                       save_without_launch=False, prepare_only=False):
        repo, worktree, profile, bin_dir = (
            self.root / part for part in ("repository", "managed/isolated", "claude", "bin")
        )
        for directory in (repo, worktree.parent, profile, bin_dir):
            directory.mkdir(mode=0o700)

        def git(*args):
            return subprocess.check_output(["git", "-C", str(repo), *args], stderr=subprocess.STDOUT).decode().strip()

        git("init", "--quiet")
        (repo / "fixture").write_text("local fixture\n")
        git("add", "fixture")
        git("-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
            "-c", "commit.gpgsign=false", "commit", "--quiet", "-m", "fixture")
        base = git("rev-parse", "HEAD")
        git("worktree", "add", "--quiet", "-b", "eva-review", str(worktree), base)
        fake = bin_dir / "claude"
        fake.write_text("""#!/usr/bin/python3
import json, os, pathlib, sys, time
root = pathlib.Path(os.environ['CLAUDE_CONFIG_DIR'])
agent_id = sys.argv[sys.argv.index('--session-id') + 1]
with (root / 'invocations').open('a') as output: output.write(agent_id + '\\n')
print(json.dumps({'type':'system', 'subtype':'init', 'session_id':agent_id}), flush=True)
print(json.dumps({'type':'assistant','message':{'content':[{'type':'text','text':'Fixture diagnosis'}]}}), flush=True)
deadline = time.monotonic() + 30
while not (root / 'release').exists() and time.monotonic() < deadline: time.sleep(.02)
print(json.dumps({'type':'result','subtype':'success','is_error':False,'result':'Fixture review'}), flush=True)
""")
        fake.chmod(0o700)
        self.addCleanup(lambda: (profile / "release").touch())
        now = int(time.time() * 1000)
        context = handoff["context"]
        task_id = str(uuid.uuid4())
        task = {
            "id": task_id,
            "title": "Inspect an isolated fixture",
            "provider": "claude",
            "status": "created",
            "repo_root": str(repo), "worktree_path": str(worktree),
            "branch": "eva-review", "base_commit": base,
            "source": None, "source_context": None,
            "brief": {"goal": "Inspect the fixture without modifying it", "validation": validation},
            "eva_handoff": {
                "operation_id": handoff["operation_id"],
                "origin_host_id": context["host_id"],
                "project_id": context["project_id"],
                "origin_revision": context["revision"] + int(not correct_revision),
            },
            "created_at_ms": now, "updated_at_ms": now,
        }
        self.fixture_draft = {
            "namespace": self.namespace, "task": task, "source_profile": str(profile),
        }
        if prepare_only:
            return task_id, profile, None, None
        if save_without_launch:
            saved = self.workspace_command({self.draft_command: {
                "draft": self.fixture_draft,
            }})["Native"]
            self.assertIsNone(saved["control"])
            self.assertEqual(saved["snapshot"]["task"]["status"], "created")
            self.assertEqual(saved["snapshot"]["saved_draft"], APPLICATION == "aether")
            return task_id, profile, saved["snapshot"]["id"], None
        self.expected_task_starts = 1
        launched = self.workspace_command({"StartNative": {"launch": {
            "namespace": self.namespace, "task": task, "view": "test-origin",
            "policy": {"share_command_context": True, "redact_secrets": True},
            "context": {"search_path": f"{bin_dir}:{os.defpath}", "codex_home": str(self.root / "codex"),
                        "claude_home": str(profile), "environment": []},
        }}})["Native"]
        session = launched["snapshot"]["id"]
        deadline = time.monotonic() + 10
        while True:
            snapshot = self.workspace_command({"InspectNative": {"id": session}})["Native"]["snapshot"]
            if snapshot["live"] and (profile / "invocations").is_file():
                return task_id, profile, session, launched["control"]
            self.assertLess(time.monotonic(), deadline, snapshot)
            time.sleep(.02)

    def await_native(self, session, condition):
        deadline = time.monotonic() + 10
        while True:
            snapshot = self.workspace_command({"InspectNative": {"id": session}})["Native"]["snapshot"]
            if condition(snapshot):
                return snapshot
            self.assertLess(time.monotonic(), deadline, snapshot)
            time.sleep(.02)

    def act(self, control, action):
        return self.workspace_command({"ControlNative": {
            "control": control, "operation": str(uuid.uuid4()), "action": action,
        }})

    def assert_draft(self, operation, task_id, session):
        row = self.wait_op(operation, "running")
        self.assertEqual(row["binding"]["created"], task_id)
        self.assertIsNone(row["op"]["receipt"], "a recovered draft is not successful work")
        snapshot = self.await_native(session, lambda value: not value["ownership_locked"])
        self.assertEqual(snapshot["task"]["id"], task_id)
        self.assertEqual(snapshot["task"]["status"], "created")
        self.assertEqual(snapshot["saved_draft"], APPLICATION == "aether")
        self.assertFalse(snapshot["live"] or snapshot["preparing"] or snapshot["interrupted"])
        self.checkpoints.append({
            "operation_state": row["op"]["state"], "reports": row["binding"]["reports"],
            "receipt": row["op"]["receipt"], "task_id": task_id,
            "incarnation": snapshot["incarnation"], "sequence": snapshot["sequence"],
            "task_state": snapshot["task"]["status"],
        })
        return row, snapshot

    def test_exact_workspace_evidence_survives_gui_loss_until_workspace_crashes(self):
        workspace = self.start_workspace()
        host, _, handoff = self.handed_off(body=False)
        op = handoff["operation_id"]
        task_id, profile, _, _ = self.launch_fixture(handoff, correct_revision=True)
        self.receipt(host, op, {"outcome": "task_created", "agent_task_id": task_id})
        created = self.wait_op(op, "running")["binding"]["reports"]
        host.close()
        self.peers.remove(host)
        deadline = time.monotonic() + 5
        while True:
            row = self.wait_op(op, "running")
            if row["binding"]["reports"] >= created + 2:
                break
            self.assertLess(time.monotonic(), deadline, row)
            time.sleep(.02)
        self.stop()
        self.start()
        self.host("recovered-observer")
        recovered = self.wait_op(op, "running")
        self.assertGreater(recovered["binding"]["reports"], row["binding"]["reports"])
        self.stop_workspace(workspace)
        self.wait_op(op, "unknown")
        self.start_workspace()
        context = handoff["context"]
        proof = self.workspace_command({"InspectEvaHandoff": {
            "id": None, "task_id": task_id,
            "binding": {"operation_id": op, "origin_host_id": context["host_id"],
                        "project_id": context["project_id"], "origin_revision": context["revision"]},
        }})["EvaHandoff"]["evidence"]
        self.assertIsNone(proof["status"], "a crashed execution cannot become a proved failure or success")
        self.assertIsNone(proof["validation"])
        self.wait_op(op, "unknown")
        (profile / "release").touch()
        self.assertEqual(len((profile / "invocations").read_text().splitlines()), 1)

    def test_wrong_origin_revision_keeps_the_task_unknown(self):
        self.start_workspace()
        host, _, handoff = self.handed_off(body=False)
        op = handoff["operation_id"]
        task_id, profile, _, _ = self.launch_fixture(handoff, correct_revision=False)
        self.receipt(host, op, {"outcome": "task_created", "agent_task_id": task_id})
        self.wait_op(op, "running")
        host.close()
        self.peers.remove(host)
        lost = self.wait_op(op, "unknown")
        time.sleep(1.2)
        self.assertEqual(self.wait_op(op, "unknown")["binding"], lost["binding"])
        (profile / "release").touch()
        self.assertEqual(len((profile / "invocations").read_text().splitlines()), 1)

    def test_draft_recovers_when_gui_and_daemon_exit_before_created_receipt(self):
        workspace = self.start_workspace()
        host, _, handoff = self.handed_off(body=False)
        op = handoff["operation_id"]
        self.receipt(host, op, {"outcome": "composer_opened"})
        task_id, profile, session, _ = self.launch_fixture(
            handoff, correct_revision=True, save_without_launch=True,
        )
        self.assertIsNone(self.wait_op(op, "dispatched")["binding"]["created"])
        self.stop_workspace(workspace)
        self.stop()
        self.start()
        self.wait_op(op, "unknown")
        self.start_workspace()
        attached = self.wait_op(op, "running")
        self.assertEqual(attached["binding"]["created"], task_id)
        self.assertIsNone(attached["op"]["receipt"])
        self.assertEqual(self.await_native(session, lambda row: not row["ownership_locked"])["task"]["status"], "created")
        self.assertFalse((profile / "invocations").exists())

    def test_worktree_without_persisted_draft_stays_unknown_after_crash(self):
        self.start_workspace()
        host, _, handoff = self.handed_off(body=False)
        op = handoff["operation_id"]
        self.receipt(host, op, {"outcome": "composer_opened"})
        _, profile, _, _ = self.launch_fixture(
            handoff, correct_revision=True, prepare_only=True,
        )
        self.assertTrue(Path(self.fixture_draft["task"]["worktree_path"]).is_dir())
        # This is the real worktree-created / workspace-not-written boundary.
        # Neither a reconnect nor a coordinator restart may resubmit the draft.
        self.crash_coordinator()
        self.start()
        unknown = self.wait_op(op, "unknown")
        self.assertIsNone(unknown["binding"]["created"])
        self.assertIsNone(unknown["op"]["receipt"])
        self.assertEqual(self.workspace_command({"NativeCatalog": {
            "after": None, "limit": 128,
        }})["NativeCatalog"]["entries"], [])
        self.assertEqual(self.workspace_command("Refresh")["Catalog"]["rows"], [])
        proof = self.workspace_command({"InspectEvaHandoffByOperation": {
            "binding": self.fixture_draft["task"]["eva_handoff"],
        }})["EvaHandoff"]["evidence"]
        self.assertIsNone(proof)
        time.sleep(1.2)  # Two read-only recovery probe intervals.
        self.assertEqual(self.wait_op(op, "unknown"), unknown)
        self.assertFalse((profile / "invocations").exists())

    def test_created_draft_recovers_after_host_loss_and_coordinator_restart(self):
        workspace = self.start_workspace()
        host, _, handoff = self.handed_off(body=False)
        op = handoff["operation_id"]
        task_id, _, session, _ = self.launch_fixture(
            handoff, correct_revision=True, save_without_launch=True,
        )
        self.receipt(host, op, {"outcome": "task_created", "agent_task_id": task_id})
        original, saved = self.assert_draft(op, task_id, session)
        self.disconnect_host(host)
        deadline = time.monotonic() + 5
        while True:
            recovered, _ = self.assert_draft(op, task_id, session)
            if recovered["binding"]["reports"] > original["binding"]["reports"]:
                break
            self.assertLess(time.monotonic(), deadline, recovered)
            time.sleep(.02)
        self.crash_coordinator()
        self.start()
        # The listener is bound before Log::open recovers the persisted ledger.
        # A connectable socket can still expose the previous running record.
        deadline = time.monotonic() + 5
        while True:
            restarted, _ = self.assert_draft(op, task_id, session)
            if restarted["binding"]["reports"] > recovered["binding"]["reports"]:
                break
            self.assertLess(time.monotonic(), deadline, restarted)
            time.sleep(.02)
        self.assertGreater(restarted["binding"]["reports"], recovered["binding"]["reports"])
        # Restarting both services also preserves the one persisted association.
        self.stop_workspace(workspace)
        self.wait_op(op, "unknown")
        self.start_workspace()
        final, restored = self.assert_draft(op, task_id, session)
        self.assertNotEqual(restored["incarnation"], saved["incarnation"])
        self.assertGreater(restored["sequence"], saved["sequence"])
        time.sleep(1.2)
        self.assertEqual(self.wait_op(op, "running"), final,
                         "repeated exact evidence must not keep advancing reports")

    def test_duplicate_operation_rolls_back_registration_and_replays_read_only(self):
        workspace = self.start_workspace()
        host, _, handoff = self.handed_off(body=False)
        op = handoff["operation_id"]
        task_id, _, session, _ = self.launch_fixture(
            handoff, correct_revision=True, save_without_launch=True,
        )
        original = self.workspace_command({"InspectNative": {"id": session}})["Native"]
        catalog = self.workspace_command({"NativeCatalog": {"after": None, "limit": 128}})
        rows = self.workspace_command("Refresh")
        self.assertEqual(len(catalog["NativeCatalog"]["entries"]), 1)
        for project in ("alpha", "beta", None):
            with self.subTest(replayed_project=project):
                collision = copy.deepcopy(self.fixture_draft)
                collision["namespace"] = "eva:other-window"
                collision["task"]["id"] = str(uuid.uuid4())
                collision["task"]["eva_handoff"]["project_id"] = project
                error = self.workspace_command({self.draft_command: {"draft": collision}},
                                               expect_error=True)
                self.assertIn("native_jobs_eva_operation", error)
                # Both tables participate in the same transaction: rejected
                # registration cannot leave an orphan row in the task catalogue.
                self.assertEqual(self.workspace_command("Refresh"), rows)
                self.assertEqual(self.workspace_command({"NativeCatalog": {
                    "after": None, "limit": 128,
                }}), catalog)
        replay = self.workspace_command({self.draft_command: {"draft": self.fixture_draft}})["Native"]
        self.assertEqual(replay, original)
        self.receipt(host, op, {"outcome": "task_created", "agent_task_id": task_id})
        before = self.wait_op(op, "running")
        for _ in range(3):
            self.receipt(host, op, {"outcome": "task_created", "agent_task_id": task_id})
        self.receipt(host, op, {"outcome": "task_created", "agent_task_id": str(uuid.uuid4())})
        self.assertEqual(host.until("operation_error")["reason"], "handoff_task_mismatch")
        self.assertEqual(self.wait_op(op, "running"), before)
        self.assertIsNone(before["op"]["receipt"])
        self.crash_coordinator()
        self.stop_workspace(workspace)
        self.start()
        self.wait_op(op, "unknown")
        self.start_workspace()
        recovered, snapshot = self.assert_draft(op, task_id, session)
        # Replay the original pre-crash operation and task, without minting
        # a new identity or reusing a controller lease from the dead process.
        old_replay = self.workspace_command({self.draft_command: {
            "draft": self.fixture_draft,
        }})["Native"]
        self.assertIsNone(old_replay["control"])
        self.assertEqual(old_replay["snapshot"], snapshot)
        again = self.host(handoff["context"]["host_id"])
        self.receipt(again, op, {"outcome": "task_created", "agent_task_id": task_id})
        self.receipt(again, op, {"outcome": "task_created", "agent_task_id": str(uuid.uuid4())})
        self.assertEqual(again.until("operation_error")["reason"], "handoff_task_mismatch")
        self.assertEqual(self.wait_op(op, "running"), recovered)
        entries = self.workspace_command({"NativeCatalog": {"after": None, "limit": 128}})
        self.assertEqual(len(entries["NativeCatalog"]["entries"]), 1)

    def test_draft_queries_reject_other_project_origin_revision_and_operation(self):
        self.start_workspace()
        host, _, handoff = self.handed_off(body=False)
        task_id, _, session, _ = self.launch_fixture(
            handoff, correct_revision=True, save_without_launch=True,
        )
        binding = self.fixture_draft["task"]["eva_handoff"]
        correct = self.workspace_command({"InspectEvaHandoffByOperation": {
            "binding": binding,
        }})["EvaHandoff"]["evidence"]
        self.assertEqual(correct["task_id"], task_id)
        variants = [
            {"project_id": "beta"}, {"project_id": None},
            {"origin_host_id": "other-window"},
            {"origin_revision": binding["origin_revision"] + 1},
            {"operation_id": "op-22222222222222222222222222222222"},
        ]
        for changed in variants:
            with self.subTest(changed=changed):
                wrong = {**binding, **changed}
                for command in (
                    {"InspectEvaHandoffByOperation": {"binding": wrong}},
                    {"InspectEvaHandoff": {"id": session, "task_id": task_id, "binding": wrong}},
                ):
                    self.assertIsNone(self.workspace_command(command)["EvaHandoff"]["evidence"])
        # Reconnecting another project cannot adopt or finish the old operation.
        other = self.host("other-window")
        other.context("unrelated-task", "beta")
        self.receipt(other, handoff["operation_id"], {
            "outcome": "task_created", "agent_task_id": task_id,
        })
        self.assertEqual(other.until("operation_error")["reason"], "handoff_unknown_operation")
        self.assertIsNone(self.wait_op(handoff["operation_id"], "dispatched")["binding"]["created"])
        self.assertEqual(self.workspace_command({"InspectEvaHandoffByOperation": {
            "binding": binding,
        }})["EvaHandoff"]["evidence"], correct)

    def test_real_validation_settles_the_same_handoff_after_review(self):
        self.start_workspace()
        host, _, handoff = self.handed_off(body=False)
        op = handoff["operation_id"]
        marker = self.root / "validation-runs"
        recipe = {"shell": "/bin/sh", "command": (
            "test -f fixture && printf 'validated\\n' >> " + shlex.quote(str(marker))
        )}
        task_id, profile, session, control = self.launch_fixture(
            handoff, correct_revision=True, validation=recipe,
        )
        self.assertIsNotNone(control)
        self.receipt(host, op, {"outcome": "task_created", "agent_task_id": task_id})
        self.wait_op(op, "running")
        host.close()
        self.peers.remove(host)

        (profile / "release").touch()
        ended = self.await_native(session, lambda s: s["can_prompt"] or not s["ownership_locked"])
        if ended["ownership_locked"]:
            self.act(control, "Finish")
        ready = self.await_native(session, lambda s: s["can_start_validation"] and not s["ownership_locked"])
        self.assertFalse(marker.exists())
        self.act(control, {"Validate": {"expected_sequence": ready["sequence"]}})
        validated = self.await_native(session, lambda s: (
            s["task"]["validation"]["status"] == "passed" and not s["ownership_locked"]
        ))
        self.assertEqual(validated["task"]["id"], task_id)
        self.assertEqual(validated["task"]["status"], "ready_for_review")
        self.assertEqual(marker.read_text().splitlines(), ["validated"])
        self.assertTrue(validated["validation"]["evidence"]["unchanged_after_run"])
        before_restart = self.wait_op(op, "running")
        self.assertIsNone(before_restart["op"]["receipt"])

        self.stop()
        self.start()
        self.host("verified-workspace-observer")
        deadline = time.monotonic() + 5
        while True:
            recovered = self.wait_op(op, "running")
            if recovered["binding"]["reports"] > before_restart["binding"]["reports"]:
                break
            self.assertLess(time.monotonic(), deadline, recovered)
            time.sleep(.02)
        self.assertIsNone(recovered["op"]["receipt"])
        inspection = self.workspace_command({"InspectResult": {"id": session}})["Result"]["report"]
        self.assertTrue(inspection["validation_current"])
        self.act(control, {"MutateTask": {
            "expected_sequence": validated["sequence"], "mutation": "Complete",
        }})
        receipt = self.wait_op(op, "succeeded")["op"]["receipt"]
        self.assertEqual(receipt["reference"], task_id)
        self.assertTrue(receipt["verified"])
        self.assertEqual(marker.read_text().splitlines(), ["validated"])
        self.assertEqual(len((profile / "invocations").read_text().splitlines()), 1)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--workspace-binary", type=Path, required=True)
    parser.add_argument("--report", type=Path, required=True)
    parser.add_argument("--app", choices=("fixture", "anvil", "forge", "ember", "frost", "aether"),
                        default="fixture", help="Select the real host's namespace and draft command contract; no GUI is launched")
    args = parser.parse_args()
    if os.environ.get("XDG_SESSION_ID") != ipc.SESSION:
        parser.error(f"launch with XDG_SESSION_ID={ipc.SESSION}")
    ipc.BINARY = args.binary.resolve(strict=True)
    global WORKSPACE_BINARY, APPLICATION
    WORKSPACE_BINARY = args.workspace_binary.resolve(strict=True)
    APPLICATION = args.app
    names = sorted(name for name in Recovery.__dict__ if name.startswith("test_"))
    suite = unittest.TestSuite(Recovery(name) for name in names)
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    args.report.write_text(json.dumps({
        "schema": 1, "scope": __doc__, "passed": result.wasSuccessful(), "tests": result.testsRun,
        "app": APPLICATION, "acceptance_layer": "shared_workspace_coordinator_contract",
        "draft_command": "SaveNativeDraft" if APPLICATION == "aether" else "SaveEvaDraft",
        "test_cases": names,
        "failures": [{"test": str(test), "traceback": trace}
                     for test, trace in result.failures + result.errors],
        "observations": OBSERVATIONS,
        "gui_processes": False, "real_provider_requests": False,
        "daemon_sha256": hashlib.sha256(ipc.BINARY.read_bytes()).hexdigest(),
        "workspace_sha256": hashlib.sha256(WORKSPACE_BINARY.read_bytes()).hexdigest(),
    }, indent=2) + "\n")
    return int(not result.wasSuccessful())


if __name__ == "__main__":
    raise SystemExit(main())
