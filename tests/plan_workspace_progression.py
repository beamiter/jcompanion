#!/usr/bin/env python3
"""Exercise reviewed standalone repair proposals against actual failed Workspace/jsh attempts."""

import argparse
import hashlib
import json
import os
import shlex
import shutil
import sqlite3
import subprocess
import sys
import time
import unittest
import uuid
from pathlib import Path

import delegation_contracts as delegation
import cognition_contracts as cognition
import handoff_workspace_recovery as recovery
import ipc_contracts as ipc
import plan_selection_contracts as selection
import tool_contracts
from plan_operator_contracts import OperatorPeer

args: argparse.Namespace
PROOFS = []


class ReviewedCycle(selection.SelectionContracts, recovery.Recovery):
    def host(self, name, features=None):
        requested = list(delegation.FULL if features is None else features)
        if (
            features is None
            and name == "plan-host"
            and "plan_repair_v1" not in requested
        ):
            requested.append("plan_repair_v1")
        if features is None and name == "plan-host" and self.prepared_handoffs:
            requested.append("plan_node_preparation_v1")
        if features is None and name == "plan-host" and getattr(args, "reviewed_repair_evidence", False):
            requested.append("plan_repair_evidence_v1")
        deadline = time.monotonic() + 3
        while True:
            try:
                return super().host(name, requested)
            except ipc.PeerRejected as error:
                if str(error) != "host_already_connected":
                    raise
                self.assertLess(
                    time.monotonic(),
                    deadline,
                    "prior same-host connection did not retire",
                )
                self.proof["harmless_host_handshake_rejections"] = (
                    self.proof.get("harmless_host_handshake_rejections", 0) + 1
                )
                time.sleep(0.02)

    def setUp(self):
        self.prepared_handoffs = False
        super().setUp()
        self.nodes_started = {}
        self.prepared_operations = set()
        self.output = (
            args.output / self._testMethodName
            if (
                args.repair_git_refusal
                or args.repair_resolution
                or args.repair_resolution_applied
                or args.include_legacy_route
                or args.recover_plan_control
                or args.retained_report_dialogue
                or getattr(args, "retained_report_procedure", False)
                or getattr(args, "parallel_plan_nodes", False)
            )
            else args.output
        )
        if self.output != args.output:
            self.output.mkdir(mode=0o700)
        self.proof = {"scope": __doc__, "steps": []}
        self.addCleanup(self.archive)

    def archive(self):
        for name, path in [
            ("daemon.log", self.root / "daemon.log"),
            ("operations-final.json", self.profile / "operations.json"),
            ("plans-final.json", self.profile / "plans.json"),
            (
                "provider-requests.jsonl",
                self.profile / "provider-fixture-requests.jsonl",
            ),
        ]:
            if path.is_file():
                shutil.copyfile(path, self.output / name)
        for node, row in self.nodes_started.items():
            if (row["profile"] / "invocations").exists():
                shutil.copyfile(
                    row["profile"] / "invocations",
                    self.output / (node + "-provider-starts.jsonl"),
                )
        (self.output / "progress.json").write_text(
            json.dumps(self.proof, indent=2) + "\n"
        )

    def record(self, name, value):
        self.proof["steps"].append(name)
        (self.output / (name + ".json")).write_text(json.dumps(value, indent=2) + "\n")

    def close_origin(self):
        if self.peer is not None:
            self.peer.close()
            self.peers.remove(self.peer)
            self.peer = None

    def connect_origin(self):
        self.peer = self.host("plan-host")
        if self.prepared_handoffs:
            self.context = self.peer.context(project="alpha")
        else:
            self.context = self.peer.context("build", "alpha")
            self.peer.task("build", 3, "failed")

    def plan_nodes(self, plan_id):
        self.connect_origin()
        try:
            return self.view(self.peer, self.context, plan_id)
        finally:
            self.close_origin()

    def git(self, cwd, *argv):
        return subprocess.check_output(
            ["/usr/bin/git", "-C", str(cwd), *argv],
            env=dict(self.env, GIT_CONFIG_NOSYSTEM="1"),
            stderr=subprocess.STDOUT,
            text=True,
        ).strip()

    def prepare_repo(self):
        repo = self.root / "repository"
        repo.mkdir(mode=0o700)
        self.git(repo, "init", "--quiet")
        (repo / "README").write_text("Private reviewed Build / Verify fixture\n")
        self.git(repo, "add", "README")
        self.git(
            repo,
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--quiet",
            "-m",
            "fixture baseline",
        )
        return repo, self.git(repo, "rev-parse", "HEAD")

    def launch_node(self, node, handoff, repo, base):
        prepared = handoff["operation_id"] in self.prepared_operations
        worktree = self.root / "managed" / node
        worktree.parent.mkdir(mode=0o700, exist_ok=True)
        self.git(
            repo,
            "worktree",
            "add",
            "--quiet",
            "-b",
            "plan-" + node,
            str(worktree),
            base,
        )
        profile = self.root / ("claude-" + node)
        profile.mkdir(mode=0o700)
        bin_dir = self.root / ("bin-" + node)
        bin_dir.mkdir(mode=0o700)
        fake = bin_dir / "claude"
        program = r"""#!/usr/bin/python3
import hashlib, json, os, pathlib, subprocess, sys, time

profile = pathlib.Path(os.environ["CLAUDE_CONFIG_DIR"])
cwd = pathlib.Path.cwd()
node = NODE
close_identity = CLOSE_IDENTITY
session = sys.argv[sys.argv.index("--session-id") + 1]
prepared_goal = PREPARED_GOAL


def git(*args):
    return subprocess.check_output(["/usr/bin/git", *args], text=True).strip()


if prepared_goal is not None:
    payload = next(
        line for line in sys.argv[-1].splitlines() if line.startswith('{"goal":')
    )
    if json.loads(payload)["goal"] != prepared_goal:
        raise ValueError("The Workspace launch changed the approved prepared goal")


invocation = {
    "session": session,
    "node": node,
    "cwd": str(cwd),
    "initial_head": git("rev-parse", "HEAD"),
    "initial_artifact_sha256": hashlib.sha256((cwd / "fixture-build").read_bytes()).hexdigest() if (cwd / "fixture-build").exists() else None,
}
if prepared_goal is not None:
    invocation["prepared_goal_sha256"] = hashlib.sha256(prepared_goal.encode()).hexdigest()
with (profile / "invocations").open("a") as f:
    f.write(json.dumps(invocation) + "\n")
print(
    json.dumps({"type": "system", "subtype": "init", "session_id": session}), flush=True
)
if node == "build":
    (cwd / "fixture.c").write_text(
        '#include <stdio.h>\nint main(void){puts("reviewed-build-fixture");return 0;}\n'
    )
    subprocess.run(["/usr/bin/cc", "fixture.c", "-o", "fixture-build"], check=True)
    (cwd / "expected.txt").write_text("reviewed-build-fixture\n")
    git("add", "fixture.c", "fixture-build", "expected.txt")
elif node == "verify":
    (cwd / "fixture.c").write_text('#include <stdio.h>\nint main(void){puts("broken-implementation-fixture");return 0;}\n')
    subprocess.run(["/usr/bin/cc", "fixture.c", "-o", "fixture-build"], check=True)
    git("add", "fixture.c", "fixture-build")
elif node == "close":
    artifact = dict(close_identity)
    artifact["observed_initial_head"] = git("rev-parse", "HEAD")
    artifact["observed_output"] = subprocess.check_output(["./fixture-build"], text=True).strip()
    artifact["observed_program_sha256"] = hashlib.sha256((cwd / "fixture-build").read_bytes()).hexdigest()
    (cwd / "close-artifact.json").write_text(json.dumps(artifact, sort_keys=True) + "\n")
    git("add", "close-artifact.json")
else:
    (cwd / "fixture.c").write_text('#include <stdio.h>\nint main(void){puts("reviewed-build-fixture");return 0;}\n')
    subprocess.run(["/usr/bin/cc", "fixture.c", "-o", "fixture-build"], check=True)
    git("add", "fixture.c", "fixture-build")
git(
    "-c",
    "user.name=Fixture",
    "-c",
    "user.email=fixture@example.invalid",
    "-c",
    "commit.gpgsign=false",
    "commit",
    "--quiet",
    "-m",
    "Explicit isolated " + node + " fixture output",
)
(profile / "ready.json").write_text(
    json.dumps(
        {
            "head": git("rev-parse", "HEAD"),
            "artifact_sha256": hashlib.sha256(
                (cwd / "fixture-build").read_bytes()
            ).hexdigest(),
        }
    )
)
print(
    json.dumps(
        {
            "type": "assistant",
            "message": {
                "content": [
                    {
                        "type": "text",
                        "text": "Isolated "
                        + node
                        + " provider produced its recorded worktree; waiting for explicit fixture review.",
                    }
                ]
            },
        }
    ),
    flush=True,
)
deadline = time.monotonic() + 90
while not (profile / "release").exists() and time.monotonic() < deadline:
    time.sleep(0.02)
print(
    json.dumps(
        {
            "type": "result",
            "subtype": "success",
            "is_error": False,
            "result": "Fixture ready for review",
        }
    ),
    flush=True,
)
""".replace("NODE", repr(node)).replace(
            "CLOSE_IDENTITY",
            repr(self.close_source_identity if node == "close" else None),
        ).replace(
            "PREPARED_GOAL",
            repr(handoff["goal"] if prepared else None),
        )
        fake.write_text(program)
        fake.chmod(0o700)
        self.addCleanup(lambda: (profile / "release").touch())
        marker = self.root / (node + "-validation-runs")
        recipe = {
            "shell": str(args.jsh),
            "command": "printf '"
            + node
            + "\\n' >> "
            + shlex.quote(str(marker))
            + '; test "$(./fixture-build)" = "$(cat expected.txt)"',
        }
        if node == "close":
            validator = """import hashlib,json,pathlib,subprocess,sys
root=pathlib.Path.cwd();expected=json.loads(sys.argv[1]);artifact=json.loads((root/'close-artifact.json').read_text())
assert {key:artifact[key] for key in expected}==expected
assert artifact['observed_initial_head']==expected['accepted_source_head']
assert artifact['observed_output']=='reviewed-build-fixture'
assert subprocess.check_output(['./fixture-build'],text=True).strip()==artifact['observed_output']
assert hashlib.sha256((root/'fixture-build').read_bytes()).hexdigest()==expected['program_sha256']==artifact['observed_program_sha256']
assert hashlib.sha256((root/'fixture.c').read_bytes()).hexdigest()==expected['source_sha256']
subprocess.run(['/usr/bin/git','merge-base','--is-ancestor',expected['accepted_source_head'],'HEAD'],check=True)
assert (root/'close-reviewed.sha256').read_text().strip()==hashlib.sha256((root/'close-artifact.json').read_bytes()).hexdigest()
"""
            recipe["command"] = (
                "printf 'close\\n' >> "
                + shlex.quote(str(marker))
                + "; /usr/bin/python3 -c "
                + shlex.quote("; ".join(validator.splitlines()))
                + " "
                + shlex.quote(json.dumps(self.close_source_identity, sort_keys=True))
            )
        task_id = str(uuid.uuid4())
        now = int(time.time() * 1000)
        context = handoff["context"]
        task = {
            "id": task_id,
            "title": handoff["title"] if prepared else "Reviewed plan " + node,
            "provider": "claude",
            "status": "created",
            "repo_root": str(repo),
            "worktree_path": str(worktree),
            "branch": "plan-" + node,
            "base_commit": base,
            "source": None,
            "source_context": None,
            "brief": {"goal": handoff["goal"], "validation": recipe},
            "eva_handoff": {
                "operation_id": handoff["operation_id"],
                "origin_host_id": context["host_id"],
                "project_id": context["project_id"],
                "origin_revision": context["revision"],
            },
            "created_at_ms": now,
            "updated_at_ms": now,
        }
        draft = {
            "namespace": self.namespace,
            "task": task,
            "source_profile": str(profile),
        }
        saved = self.workspace_command({"SaveEvaDraft": {"draft": draft}})["Native"]
        self.assertIsNone(saved["control"])
        self.assertFalse(saved["snapshot"]["live"])
        self.assertFalse((profile / "invocations").exists())
        if prepared:
            created = saved["snapshot"]["task"]
            self.assertEqual(created["title"], handoff["title"])
            self.assertEqual(created["brief"]["goal"], handoff["goal"])
        self.receipt(
            self.peer,
            handoff["operation_id"],
            {"outcome": "task_created", "agent_task_id": task_id},
        )
        self.wait_op(handoff["operation_id"], "running")
        attached = self.workspace_command(
            {
                "AttachNative": {
                    "id": saved["snapshot"]["id"],
                    "incarnation": saved["snapshot"]["incarnation"],
                    "view": "plan-fixture-" + node,
                }
            }
        )["Native"]
        self.assertIsNotNone(attached["control"])
        self.act(
            attached["control"],
            {
                "Resume": {
                    "policy": {"share_command_context": True, "redact_secrets": True},
                    "context": {
                        "search_path": str(bin_dir) + ":" + os.defpath,
                        "codex_home": str(self.root / "fake-codex"),
                        "claude_home": str(profile),
                        "environment": [],
                    },
                }
            },
        )
        session = attached["snapshot"]["id"]
        self.await_native(
            session, lambda s: s["live"] and (profile / "ready.json").exists()
        )
        if prepared:
            started = json.loads((profile / "invocations").read_text().splitlines()[0])
            self.assertEqual(
                started["prepared_goal_sha256"],
                hashlib.sha256(handoff["goal"].encode()).hexdigest(),
            )
            self.proof.setdefault("prepared_goal_at_launch", {})[node] = started[
                "prepared_goal_sha256"
            ]
        row = {
            "task": task_id,
            "profile": profile,
            "worktree": worktree,
            "session": session,
            "control": attached["control"],
            "marker": marker,
            "operation": handoff["operation_id"],
            "initial_base": base,
        }
        self.nodes_started[node] = row
        self.record(
            node + "-native-start",
            {
                "task_id": task_id,
                "session": session,
                "operation_id": row["operation"],
                "base": base,
                "ready": json.loads((profile / "ready.json").read_text()),
            },
        )
        self.close_origin()
        return row

    def finish_provider(self, row):
        (row["profile"] / "release").touch()
        ended = self.await_native(
            row["session"],
            lambda s: (
                s["can_prompt"] and s["task"]["status"] == "ready_for_review"
            ) or not s["ownership_locked"],
        )
        if ended["ownership_locked"]:
            self.act(row["control"], "Finish")
        return self.await_native(
            row["session"],
            lambda s: s["can_start_validation"] and not s["ownership_locked"],
        )

    def validate(self, node, row, attempt, expected):
        before = self.await_native(
            row["session"],
            lambda s: s["can_start_validation"] and not s["ownership_locked"],
        )
        self.act(
            row["control"], {"Validate": {"expected_sequence": before["sequence"]}}
        )
        result = self.await_native(
            row["session"],
            lambda s: (
                s["task"]["validation"]["attempt"] == attempt
                and s["task"]["validation"]["status"] == expected
                and not s["ownership_locked"]
            ),
        )
        self.assertTrue(result["validation"]["evidence"]["unchanged_after_run"])
        self.record(node + "-validation-" + str(attempt), result)
        binding = {
            "operation_id": row["operation"],
            "origin_host_id": self.context["host_id"],
            "project_id": self.context["project_id"],
            "origin_revision": self.context["revision"],
        }
        self.record(
            node + "-workspace-handoff-proof-" + str(attempt),
            self.workspace_command(
                {
                    "InspectEvaHandoff": {
                        "id": None,
                        "task_id": row["task"],
                        "binding": binding,
                    }
                }
            ),
        )
        deadline = time.monotonic() + 5
        while True:
            op = self.unaccepted_operation(row["operation"])
            shell = op["binding"].get("shell_validation")
            if shell and shell["validation_attempt"] == attempt:
                break
            self.assertLess(
                time.monotonic(),
                deadline,
                "actual jsh receipt not retained by coordinator",
            )
            time.sleep(0.02)
        self.assertEqual(shell["origin_operation_id"], row["operation"])
        self.assertEqual(shell["exit_code"], result["task"]["validation"]["exit_code"])
        self.assertEqual(shell["run_id"], result["validation"]["run_id"])
        self.assertEqual(shell["exit_code"] == 0, expected == "passed")
        self.record(node + "-ledger-shell-" + str(attempt), op)
        return result, op

    def prepare_node(self, node, plan_id, review):
        self.assertIsNone(self.context["task_id"])
        before = self.execution_counts()
        request = dict(
            type="plan_prepare_node",
            request_id=uuid.uuid4().hex,
            context=self.context,
            plan_id=plan_id,
            node_id=node,
            evidence_digest=review["evidence_digest"],
        )
        self.peer.send(request)
        receipt = self.peer.until(
            "plan_node_preparation_result",
            lambda reply: reply["request_id"] == request["request_id"],
        )
        for key in ("context", "plan_id", "node_id", "evidence_digest"):
            self.assertEqual(receipt[key], request[key])
        self.assertEqual(receipt["status"], "plan_node_prepared")
        self.assertEqual(self.execution_counts(), before)
        self.record(node + "-prepared-draft", receipt)
        return receipt["prepared"]

    def select_and_approve(self, node, proposal, plan_id):
        review = self.reviewed(self.peer, self.context, plan_id)
        if self.prepared_handoffs:
            self.assertIsNone(proposal)
            selected = self.prepare_node(node, plan_id, review)
        else:
            selected = self.bind(
                self.peer,
                self.typed_request(self.context, plan_id, proposal, review, node=node),
            )
            self.assertEqual(selected["status"], "plan_node_selected")
        before = len(self.ops())
        approved = self.approve_selection(
            self.peer, self.context, selected["selection_id"]
        )
        self.assertEqual(approved["status"], "handoff_sent")
        handoff = self.peer.until("agent_handoff")["handoff"]
        if self.prepared_handoffs:
            self.assertEqual(approved["proposal_id"], selected["proposal_id"])
            self.assertEqual(handoff["title"], selected["title"])
            self.assertEqual(handoff["goal"], selected["goal"])
            self.prepared_operations.add(handoff["operation_id"])
        self.assertEqual(len(self.ops()), before + 1)
        self.record(node + "-reviewed-handoff", handoff)
        return handoff

    def restart_coordinator(self, plan_id, node):
        before = len(self.requests())
        starts = {
            k: (v["profile"] / "invocations").read_bytes()
            for k, v in self.nodes_started.items()
        }
        self.crash_coordinator()
        self.start()
        self.peer = None
        self.wait_op(
            self.nodes_started["build" if node == "build-running" else "verify"][
                "operation"
            ],
            "running",
        )
        view = self.plan_nodes(plan_id)
        self.assertEqual(len(self.requests()), before)
        for k, v in self.nodes_started.items():
            self.assertEqual((v["profile"] / "invocations").read_bytes(), starts[k])
        self.record(
            node + "-coordinator-restart",
            {
                "nodes": view,
                "provider_requests": before,
                "native_provider_starts": {
                    k: len(v.splitlines()) for k, v in starts.items()
                },
            },
        )
        return view

    def unaccepted_operation(self, operation):
        rows = [row for row in self.ops() if row["op"]["operation_id"] == operation]
        self.assertEqual(len(rows), 1)
        row = rows[0]
        self.assertIn(row["op"]["state"], ["running", "unknown"])
        self.assertIsNone(row["op"]["receipt"])
        return row

    def start_workspace(self):
        process = super().start_workspace()
        self.workspace_process = process
        return process

    def workspace_schema_version(self):
        database = self.workspace / "workspace.sqlite3"
        connection = sqlite3.connect(
            database.as_uri() + "?mode=ro", uri=True, timeout=2
        )
        try:
            rows = connection.execute("SELECT version FROM schema_version").fetchall()
        finally:
            connection.close()
        self.assertEqual(len(rows), 1)
        return rows[0][0]

    def assert_unreconciled_repair_receipt(self, actual, expected):
        self.assertEqual({key: actual[key] for key in expected}, expected)
        self.assertFalse(actual.get("resolved_unapplied", False))
        self.assertIsNone(actual.get("resolution_digest"))
        self.assertTrue(
            set(actual) - set(expected) <= {"resolved_unapplied", "resolution_digest"}
        )

    def repair_resolution_review(self, target, operation):
        return self.workspace_command(
            {
                "InspectNativeRepairResolution": {
                    "target": target["session"],
                    "operation": operation,
                }
            }
        )["NativeRepairResolution"]["review"]

    def confirm_reviewed_repair_resolution(self, target, operation, review):
        resolved = self.workspace_command(
            {
                "ResolveNativeRepair": {
                    "target": target["session"],
                    "operation": operation,
                    "review_digest": review["digest"],
                }
            }
        )["NativeRepairReceipt"]["receipt"]
        return resolved, review

    def exercise_explicit_repair_resolution(
        self, target, receipt, counts, old_head, old_reflog, original, outcome
    ):
        operation = receipt["operation"]
        original_evidence = receipt["evidence"]
        checkpoint_reflog = old_reflog
        if outcome == "applied":
            # Synthesize only the verified postimage of this genuinely admitted
            # pending Git operation. This is NOT a claimed kill during a syscall.
            repair_head = original_evidence["repair_head"]
            self.git(target["worktree"], "read-tree", "--reset", "-u", repair_head)
            self.git(
                target["worktree"],
                "-c",
                "user.name=Fixture checkpoint",
                "-c",
                "user.email=fixture@example.invalid",
                "update-ref",
                "-m",
                "synthesized interrupted repair postimage checkpoint",
                "HEAD",
                repair_head,
                old_head,
            )
            self.assertEqual(
                self.git(target["worktree"], "rev-parse", "HEAD"), repair_head
            )
            self.assertEqual(self.git(target["worktree"], "status", "--porcelain"), "")
            self.assertEqual(
                (target["worktree"] / "expected.txt").read_bytes(),
                original["expected.txt"],
            )
            for name in ("fixture.c", "fixture-build"):
                self.assertEqual(
                    (target["worktree"] / name).read_bytes(),
                    (self.nodes_started["repair"]["worktree"] / name).read_bytes(),
                )
            checkpoint_reflog = self.git(
                target["worktree"], "reflog", "show", "--format=%H %gs", "HEAD"
            )
            self.assertEqual(
                self.repair_application_receipt(target, operation), receipt
            )
            self.assertEqual(self.execution_counts(), counts)
            self.record(
                "synthesized-applied-postimage",
                {
                    "synthetic_checkpoint": True,
                    "actual_process_kill_during_git": False,
                    "commands": [
                        "git read-tree --reset -u REPAIR_HEAD",
                        "git update-ref HEAD REPAIR_HEAD OLD_HEAD",
                    ],
                    "pending_receipt": receipt,
                    "before_head": old_head,
                    "observed_head": repair_head,
                    "ref_log_changed_by_fixture_only": checkpoint_reflog != old_reflog,
                },
            )
        expected_head = (
            original_evidence["repair_head"] if outcome == "applied" else old_head
        )
        review = self.repair_resolution_review(target, None)
        self.assertEqual(review["receipt"], receipt)
        self.assertEqual(review["outcome"], outcome)
        self.assertEqual(review["observed_head"], expected_head)
        self.assertTrue(review["observed_fingerprint"])
        self.assertEqual(self.repair_resolution_review(target, operation), review)
        self.assertEqual(self.execution_counts(), counts)
        self.record("explicit-resolution-reviewed", review)
        self.stop_workspace(self.workspace_process)
        self.start_workspace()
        self.assertEqual(self.repair_application_receipt(target, operation), receipt)
        stale = self.workspace_command(
            {
                "ResolveNativeRepair": {
                    "target": target["session"],
                    "operation": operation,
                    "review_digest": review["digest"],
                }
            },
            expect_error=True,
        )
        self.assertEqual(self.repair_application_receipt(target, operation), receipt)
        self.assertEqual(self.workspace_schema_version(), 7)
        self.assertEqual(
            self.git(target["worktree"], "rev-parse", "HEAD"), expected_head
        )
        self.assertEqual(
            self.git(target["worktree"], "reflog", "show", "--format=%H %gs", "HEAD"),
            checkpoint_reflog,
        )
        fresh = self.repair_resolution_review(target, operation)
        self.assertEqual(fresh["outcome"], outcome)
        self.assertNotEqual(fresh["digest"], review["digest"])
        self.record(
            "resolution-stale-after-host-restart",
            {"old_review": review, "new_review": fresh, "error": stale},
        )

        # Same-user foreign PID cannot exercise the original process's review.
        foreign_code = """import json,os,socket,sys
with socket.socket(socket.AF_UNIX) as stream:
 stream.connect(sys.argv[1]);stream.sendall(sys.stdin.buffer.read())
 with stream.makefile('rb') as reader: reply=json.loads(reader.readline(4194304))
print(json.dumps({'pid':os.getpid(),'uid':os.geteuid(),'reply':reply}))
"""
        command = {
            "ResolveNativeRepair": {
                "target": target["session"],
                "operation": operation,
                "review_digest": fresh["digest"],
            }
        }
        foreign = subprocess.run(
            [sys.executable, "-c", foreign_code, str(self.workspace / "run/host.sock")],
            input=json.dumps({"Command": {"version": 2, "command": command}}) + "\n",
            text=True,
            capture_output=True,
            check=True,
            timeout=5,
        )
        rejected = json.loads(foreign.stdout)
        self.assertNotEqual(rejected["pid"], os.getpid())
        self.assertEqual(rejected["uid"], os.geteuid())
        self.assertIn("Err", rejected["reply"]["Reply"])
        self.assertEqual(self.repair_application_receipt(target, operation), receipt)
        self.record("resolution-foreign-owner-refused", rejected)

        stable_source = (target["worktree"] / "fixture.c").read_bytes()
        dirty = stable_source + b"\n/* owned resolution stale-state negative */\n"
        (target["worktree"] / "fixture.c").write_bytes(dirty)
        try:
            mismatch = self.workspace_command(command, expect_error=True)
            self.assertEqual((target["worktree"] / "fixture.c").read_bytes(), dirty)
            self.assertEqual(
                self.git(target["worktree"], "rev-parse", "HEAD"), expected_head
            )
            self.assertEqual(
                self.repair_application_receipt(target, operation), receipt
            )
        finally:
            (target["worktree"] / "fixture.c").write_bytes(stable_source)
        self.assertEqual(self.git(target["worktree"], "status", "--porcelain"), "")
        self.record(
            "resolution-stale-worktree-refused",
            {"error": mismatch, "head": expected_head},
        )
        final_review = self.repair_resolution_review(target, operation)
        self.assertEqual(final_review["outcome"], outcome)
        self.assertEqual(final_review["observed_head"], expected_head)
        self.assertEqual(self.execution_counts(), counts)
        resolved, resolution_review = self.confirm_reviewed_repair_resolution(
            target, operation, final_review
        )
        for field in ("receipt", "outcome", "observed_head", "observed_fingerprint"):
            self.assertEqual(resolution_review[field], final_review[field])
        final_review = resolution_review
        for key in ("operation", "evidence", "digest"):
            self.assertEqual(resolved[key], receipt[key])
        self.assertEqual(resolved["applied"], outcome == "applied")
        self.assertEqual(
            resolved.get("resolved_unapplied", False), outcome == "not_applied"
        )
        self.assertEqual(resolved.get("resolution_digest"), final_review["digest"])
        self.assertEqual(self.repair_application_receipt(target, operation), resolved)
        self.assertEqual(self.workspace_schema_version(), 6)
        self.assertEqual(
            self.git(target["worktree"], "rev-parse", "HEAD"), expected_head
        )
        self.assertEqual(
            self.git(target["worktree"], "reflog", "show", "--format=%H %gs", "HEAD"),
            checkpoint_reflog,
        )
        self.assertEqual(self.execution_counts(), counts)
        self.assertEqual(
            (target["worktree"] / "expected.txt").read_bytes(), original["expected.txt"]
        )
        if outcome == "not_applied":
            for name, content in original.items():
                self.assertEqual((target["worktree"] / name).read_bytes(), content)
        snapshot = self.workspace_command({"InspectNative": {"id": target["session"]}})[
            "Native"
        ]["snapshot"]
        self.assertFalse(snapshot.get("pending_repair_operation"))
        self.assertEqual(snapshot["task"]["validation"]["attempt"], 2)
        self.assertNotEqual(snapshot["task"]["validation"]["status"], "passed")
        attached = self.workspace_command(
            {
                "AttachNative": {
                    "id": target["session"],
                    "incarnation": snapshot["incarnation"],
                    "view": "explicit-repair-resolution-witness",
                }
            }
        )["Native"]
        self.assertIsNotNone(attached["control"])
        target["control"] = attached["control"]
        self.assertEqual(self.execution_counts(), counts)
        self.record(
            "repair-explicitly-resolved",
            {
                "outcome": outcome,
                "review": final_review,
                "receipt": resolved,
                "schema_version": 6,
                "snapshot": snapshot,
                "execution_counts": self.execution_counts(),
                "resolver_did_not_change_git": True,
            },
        )
        if outcome == "applied":
            self.assertEqual(
                self.plan_nodes(self.active_plan_id)["close"]["state"], "blocked"
            )
            validated, _ = self.validate("verify", target, 3, "passed")
            self.assertEqual(
                self.plan_nodes(self.active_plan_id)["close"]["state"], "blocked"
            )
            self.act(
                target["control"],
                {
                    "MutateTask": {
                        "expected_sequence": validated["sequence"],
                        "mutation": "Complete",
                    }
                },
            )
            self.wait_op(target["operation"], "succeeded")
            self.assertEqual(
                self.plan_nodes(self.active_plan_id)["close"]["state"], "ready"
            )
        self.proof.update(
            passed=True,
            explicit_repair_resolution=outcome,
            synthetic_applied_checkpoint=outcome == "applied",
            no_implicit_apply_replay=True,
            provider_requests=2,
            native_provider_starts=3,
            original_unaccepted_until_explicit_validation=True,
            automatic_repair=False,
        )

    def repair_application_review(self, target, source):
        reply = self.workspace_command(
            {
                "InspectNativeRepair": {
                    "target": target["session"],
                    "source": source["session"],
                }
            }
        )
        return reply["NativeRepairReview"]["review"]

    def repair_application_receipt(self, target, operation):
        reply = self.workspace_command(
            {
                "InspectNativeRepairReceipt": {
                    "target": target["session"],
                    "operation": operation,
                }
            }
        )
        return reply["NativeRepairReceipt"].get("receipt")

    def apply_reviewed_repair(self, target):
        source = self.nodes_started["repair"]
        expected_before = self.execution_counts()
        parent_before = self.git(target["worktree"], "rev-parse", "HEAD")
        source_head = self.git(source["worktree"], "rev-parse", "HEAD")
        oracle = (target["worktree"] / "expected.txt").read_bytes()
        target_snapshot = self.workspace_command(
            {"InspectNative": {"id": target["session"]}}
        )["Native"]["snapshot"]
        source_snapshot = self.workspace_command(
            {"InspectNative": {"id": source["session"]}}
        )["Native"]["snapshot"]
        self.assertEqual(target_snapshot["task"]["validation"]["status"], "failed")
        self.assertEqual(target_snapshot["task"]["validation"]["attempt"], 2)
        self.assertEqual(source_snapshot["task"]["status"], "completed")
        self.assertEqual(source_snapshot["task"]["validation"]["status"], "passed")
        self.assertFalse(target_snapshot["live"] or target_snapshot["ownership_locked"])
        self.assertFalse(source_snapshot["live"] or source_snapshot["ownership_locked"])
        target_report = self.workspace_command(
            {"InspectResult": {"id": target["session"]}}
        )["Result"]["report"]
        self.assertTrue(target_report.get("can_review_repair", False))
        review = self.repair_application_review(target, source)
        evidence = review["evidence"]
        expected_evidence = {
            "target": target["session"],
            "source": source["session"],
            "target_sequence": target_snapshot["sequence"],
            "source_sequence": source_snapshot["sequence"],
            "target_incarnation": target_snapshot["incarnation"],
            "source_incarnation": source_snapshot["incarnation"],
            "target_head": parent_before,
            "repair_head": source_head,
            "target_fingerprint": target_snapshot["validation"]["evidence"][
                "fingerprint"
            ],
            "source_fingerprint": source_snapshot["validation"]["evidence"][
                "fingerprint"
            ],
            "target_validation_run_id": target_snapshot["validation"]["run_id"],
            "source_validation_run_id": source_snapshot["validation"]["run_id"],
            "target_validation_attempt": 2,
            "source_validation_attempt": 1,
        }
        self.assertEqual(evidence, expected_evidence)
        self.assertTrue(review["digest"])
        self.assertIn("fixture.c", review["diff"])
        self.assertNotIn("expected.txt", review["diff"])
        self.assertEqual(self.execution_counts(), expected_before)
        self.record("repair-application-reviewed", review)

        # Deliberately edit and restore only this fixture-owned source file.
        # A digest for the previous clean worktree cannot authorize any mutation.
        original = (target["worktree"] / "fixture.c").read_bytes()
        dirty = original + b"\n/* owned stale-review negative */\n"
        (target["worktree"] / "fixture.c").write_bytes(dirty)
        stale_request = {
            "ControlNative": {
                "control": target["control"],
                "operation": str(uuid.uuid4()),
                "action": {
                    "ApplyReviewedRepair": {
                        "source": source["session"],
                        "expected_sequence": evidence["target_sequence"],
                        "review_digest": review["digest"],
                    }
                },
            }
        }
        rejected = self.workspace_command(stale_request, expect_error=True)
        self.assertEqual(
            self.git(target["worktree"], "rev-parse", "HEAD"), parent_before
        )
        self.assertEqual((target["worktree"] / "fixture.c").read_bytes(), dirty)
        self.assertEqual(self.git(source["worktree"], "rev-parse", "HEAD"), source_head)
        (target["worktree"] / "fixture.c").write_bytes(original)
        self.assertEqual(self.git(target["worktree"], "status", "--porcelain"), "")
        self.assertEqual(self.execution_counts(), expected_before)
        self.record(
            "stale-application-review-rejected",
            {"error": rejected, "head": parent_before},
        )

        review = self.repair_application_review(target, source)
        operation = str(uuid.uuid4())
        self.assertIsNone(self.repair_application_receipt(target, operation))
        action = {
            "ApplyReviewedRepair": {
                "source": source["session"],
                "expected_sequence": review["evidence"]["target_sequence"],
                "review_digest": review["digest"],
            }
        }
        request = {
            "ControlNative": {
                "control": target["control"],
                "operation": operation,
                "action": action,
            }
        }
        receipt = self.workspace_command(request)["NativeRepairReceipt"]["receipt"]
        self.assert_unreconciled_repair_receipt(
            receipt,
            {
                "operation": operation,
                "evidence": review["evidence"],
                "digest": review["digest"],
                "applied": True,
            },
        )
        self.assertEqual(self.git(target["worktree"], "rev-parse", "HEAD"), source_head)
        self.assertEqual(
            (target["worktree"] / "fixture.c").read_bytes(),
            (source["worktree"] / "fixture.c").read_bytes(),
        )
        self.assertEqual(
            (target["worktree"] / "fixture-build").read_bytes(),
            (source["worktree"] / "fixture-build").read_bytes(),
        )
        self.assertEqual((target["worktree"] / "expected.txt").read_bytes(), oracle)
        self.assertEqual(self.execution_counts(), expected_before)
        reflog = self.git(
            target["worktree"], "reflog", "show", "--format=%H %gs", "HEAD"
        )
        replay = self.workspace_command(request)["NativeRepairReceipt"]["receipt"]
        self.assertEqual(replay, receipt)
        self.assertEqual(self.workspace_schema_version(), 6)
        self.record(
            "completed-application-schema",
            {"sqlite_schema_version": 6, "receipt_applied": True},
        )
        self.assertEqual(
            self.git(target["worktree"], "reflog", "show", "--format=%H %gs", "HEAD"),
            reflog,
        )
        collision = json.loads(json.dumps(request))
        collision["ControlNative"]["action"]["ApplyReviewedRepair"]["review_digest"] = (
            "0" * 64
        )
        error = self.workspace_command(collision, expect_error=True)
        self.assertEqual(self.git(target["worktree"], "rev-parse", "HEAD"), source_head)
        self.assertEqual(
            self.git(target["worktree"], "reflog", "show", "--format=%H %gs", "HEAD"),
            reflog,
        )
        self.assertEqual(self.execution_counts(), expected_before)
        current = self.workspace_command({"InspectNative": {"id": target["session"]}})[
            "Native"
        ]["snapshot"]
        self.assertEqual(current["task"]["status"], "ready_for_review")
        self.assertEqual(current["task"]["validation"]["status"], "inconclusive")
        self.assertEqual(current["task"]["validation"]["attempt"], 2)
        self.assertFalse(current["live"] or current["ownership_locked"])
        result = self.workspace_command({"InspectResult": {"id": target["session"]}})[
            "Result"
        ]["report"]
        self.assertFalse(result["validation_current"])
        self.assertFalse(result.get("can_review_repair", False))
        self.record(
            "repair-applied-once",
            {
                "receipt": receipt,
                "collision_error": error,
                "snapshot": current,
                "result": result,
            },
        )

        # Restart only the owned, idle Workspace host. Receipt lookup is read-only
        # and occurs before any new control attachment, validation or apply call.
        self.stop_workspace(self.workspace_process)
        self.start_workspace()
        recovered = self.repair_application_receipt(target, operation)
        self.assertEqual(recovered, receipt)
        self.workspace_applied_receipt = recovered
        self.assertEqual(self.git(target["worktree"], "rev-parse", "HEAD"), source_head)
        self.assertEqual(
            self.git(target["worktree"], "reflog", "show", "--format=%H %gs", "HEAD"),
            reflog,
        )
        self.assertEqual(self.execution_counts(), expected_before)
        restored = self.workspace_command({"InspectNative": {"id": target["session"]}})[
            "Native"
        ]["snapshot"]
        self.assertEqual(restored["task"]["status"], "ready_for_review")
        self.assertEqual(restored["task"]["validation"]["attempt"], 2)
        self.assertEqual(restored["task"]["validation"]["status"], "inconclusive")
        attached = self.workspace_command(
            {
                "AttachNative": {
                    "id": target["session"],
                    "incarnation": restored["incarnation"],
                    "view": "plan-repair-application-after-restart",
                }
            }
        )["Native"]
        self.assertIsNotNone(attached["control"])
        self.assertNotEqual(attached["control"], target["control"])
        target["control"] = attached["control"]
        self.record(
            "applied-receipt-after-host-restart",
            {
                "receipt": recovered,
                "snapshot": restored,
                "execution_counts": self.execution_counts(),
            },
        )
        return receipt

    def exercise_pending_repair_boundary(self, target):
        source = self.nodes_started["repair"]
        review = self.repair_application_review(target, source)
        self.record("pending-boundary-authorized-review", review)
        before = self.execution_counts()
        head = self.git(target["worktree"], "rev-parse", "HEAD")
        reflog = self.git(
            target["worktree"], "reflog", "show", "--format=%H %gs", "HEAD"
        )
        preserved = {
            name: (target["worktree"] / name).read_bytes()
            for name in ("fixture.c", "fixture-build", "expected.txt")
        }
        lock = Path(
            self.git(target["worktree"], "rev-parse", "--git-path", "index.lock")
        )
        if not lock.is_absolute():
            lock = target["worktree"] / lock
        lock = lock.resolve()
        common = Path(
            self.git(target["worktree"], "rev-parse", "--git-common-dir")
        ).resolve()
        self.assertTrue(lock.is_relative_to(common))
        self.assertEqual(lock.name, "index.lock")
        descriptor = os.open(lock, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        identity = os.fstat(descriptor)
        operation = str(uuid.uuid4())
        os.write(
            descriptor, ("Owned repair refusal fixture " + operation + "\n").encode()
        )
        os.fsync(descriptor)
        try:
            request = {
                "ControlNative": {
                    "control": target["control"],
                    "operation": operation,
                    "action": {
                        "ApplyReviewedRepair": {
                            "source": source["session"],
                            "expected_sequence": review["evidence"]["target_sequence"],
                            "review_digest": review["digest"],
                        }
                    },
                }
            }
            error = self.workspace_command(request, expect_error=True)
            receipt = self.repair_application_receipt(target, operation)
            self.assert_unreconciled_repair_receipt(
                receipt,
                {
                    "operation": operation,
                    "evidence": review["evidence"],
                    "digest": review["digest"],
                    "applied": False,
                },
            )
            self.assertIn("index.lock", error)
            self.assertEqual(self.workspace_schema_version(), 7)
            self.record(
                "pending-application-schema-before-restart",
                {"sqlite_schema_version": 7, "receipt_applied": False},
            )
            self.assertEqual(self.git(target["worktree"], "rev-parse", "HEAD"), head)
            self.assertEqual(
                self.git(
                    target["worktree"], "reflog", "show", "--format=%H %gs", "HEAD"
                ),
                reflog,
            )
            for name, content in preserved.items():
                self.assertEqual((target["worktree"] / name).read_bytes(), content)
            self.assertEqual(self.execution_counts(), before)
            self.record(
                "git-index-refusal-left-pending",
                {
                    "error": error,
                    "receipt": receipt,
                    "index_lock": str(lock),
                    "target_head": head,
                    "execution_counts": before,
                },
            )
        finally:
            os.close(descriptor)
            current = lock.stat()
            self.assertEqual(
                (current.st_dev, current.st_ino, current.st_uid),
                (identity.st_dev, identity.st_ino, os.geteuid()),
            )
            lock.unlink()
        self.assertFalse(lock.exists())
        # This is intentionally after a Git refusal, not a kill during the syscall.
        self.stop_workspace(self.workspace_process)
        self.start_workspace()
        recovered = self.repair_application_receipt(target, operation)
        self.assertEqual(recovered, receipt)
        self.assertFalse(recovered["applied"])
        self.assertEqual(self.workspace_schema_version(), 7)
        self.record(
            "pending-application-schema-after-restart",
            {"sqlite_schema_version": 7, "receipt_applied": False},
        )
        self.assertEqual(self.git(target["worktree"], "rev-parse", "HEAD"), head)
        self.assertEqual(
            self.git(target["worktree"], "reflog", "show", "--format=%H %gs", "HEAD"),
            reflog,
        )
        entries = self.workspace_command(
            {"NativeCatalog": {"after": None, "limit": 8}}
        )["NativeCatalog"]["entries"]
        entry = next(row for row in entries if row["id"] == target["session"])
        denied = self.workspace_command(
            {
                "AttachNative": {
                    "id": target["session"],
                    "incarnation": entry["incarnation"],
                    "view": "pending-repair-read-only-witness",
                }
            },
            expect_error=True,
        )
        self.assertIn("repair", denied.lower())
        self.assertEqual(self.repair_application_receipt(target, operation), receipt)
        for name, content in preserved.items():
            self.assertEqual((target["worktree"] / name).read_bytes(), content)
        self.assertEqual(self.execution_counts(), before)
        self.record(
            "pending-repair-after-host-restart",
            {
                "boundary": "host-restart-after-Git-refusal",
                "receipt": recovered,
                "fresh_catalog_entry": entry,
                "attach_error": denied,
                "head": head,
                "execution_counts": self.execution_counts(),
                "apply_retried": False,
            },
        )
        outcome = getattr(self, "resolution_outcome", None)
        if outcome is not None:
            pending_snapshot = self.workspace_command(
                {"InspectNative": {"id": target["session"]}}
            )["Native"]["snapshot"]
            self.assertEqual(
                pending_snapshot.get("pending_repair_operation"), operation
            )
            self.exercise_explicit_repair_resolution(
                target, receipt, before, head, reflog, preserved, outcome
            )
            return
        self.proof.update(
            passed=True,
            boundary="host-restart-after-Git-refusal",
            pending_receipt_preserved=True,
            ref_and_reflog_unchanged=True,
            oracle_and_implementation_unchanged=True,
            fresh_attach_denied=True,
            apply_retried=False,
            provider_requests=2,
            native_provider_starts=3,
            validation_runs=before["validation_runs"],
            automatic_repair=False,
        )

    def plan_cli(self, mode, plan_id=None, context=None, digest=None, retain=False):
        context = self.context if context is None else context
        context_file = self.root / "verified-report-context.json"
        context_file.write_text(json.dumps(context))
        command = [str(args.daemon), mode]
        if plan_id is not None:
            command.append(plan_id)
        command += [
            "--context",
            str(context_file),
            "--socket",
            str(self.path),
        ]
        if retain:
            command.append("--retain-report")
        if digest is not None:
            command += ["--confirm-digest", digest]
        return subprocess.run(
            command, env=self.env, text=True, capture_output=True, timeout=20
        )

    def report_catalog(self, context):
        result = self.plan_cli("--plan-report-list", context=context)
        self.assertEqual(result.returncode, 0, result.stderr)
        catalog = json.loads(result.stdout)
        self.assertEqual(catalog["context"], context)
        self.assertRegex(catalog["catalog_digest"], "^[0-9a-f]{64}$")
        self.assertIsInstance(catalog["reports"], list)
        identities = [entry["plan_id"] for entry in catalog["reports"]]
        self.assertEqual(len(identities), len(set(identities)))
        for entry in catalog["reports"]:
            self.assertRegex(entry["report_digest"], "^[0-9a-f]{64}$")
            self.assertIsInstance(entry["available"], bool)
            if entry["available"]:
                self.assertIsInstance(entry["label"], str)
                self.assertTrue(entry["label"].strip())
            else:
                self.assertIsNone(entry["label"])
        return catalog

    def retained_report_host(self, context):
        host = self.host(context["host_id"], list(delegation.FULL) + ["retained_plan_reports_v1"])
        self.observe_report_context(host, context)
        return host

    def report_retention_host(self, context):
        features = list(delegation.FULL) + ["retained_plan_reports_v1", "plan_report_retention_v1"]
        host = self.host(context["host_id"], features)
        self.observe_report_context(host, context)
        return host

    def observe_report_context(self, host, context):
        observed = host.context(context["task_id"], context["project_id"],
                                revision=context["revision"], pane=context["pane_id"])
        self.assertEqual(observed, context)

    def native_report_result(self, host, context, plan_id, offset, digest, status):
        host.send({"type": "plan_report_read", "context": context, "plan_id": plan_id,
                   "offset": offset, "report_digest": digest})
        result = host.until("plan_report_result")
        self.assertEqual(result, {"type": "plan_report_result", "context": context,
                                  "plan_id": plan_id, "offset": offset, "status": status})
        return result

    def report_change_result(self, host, context, plan_id, action, status):
        result = host.until("plan_report_change_result")
        self.assertEqual(result, {"type": "plan_report_change_result", "context": context,
                                  "plan_id": plan_id, "action": action, "status": status})
        return result

    def desktop_seal_report(self, plan_id, expected_review, stale_digest, stable):
        host = self.report_retention_host(self.context)
        self.peer = host
        review = self.reviewed(host, self.context, plan_id)
        self.assertEqual(review["evidence_digest"], expected_review["evidence_digest"])
        files = {name: (self.profile / name).read_bytes() for name in ("plans.json", "operations.json")}
        for context, digest, status in (
            (dict(self.context, revision=self.context["revision"] + 1), review["evidence_digest"], "stale_context"),
            (self.context, stale_digest, "plan_report_stale"),
        ):
            host.send({"type": "plan_report_seal", "context": context, "plan_id": plan_id,
                       "evidence_digest": digest})
            self.report_change_result(host, context, plan_id, "seal", status)
        self.assertEqual(files, {name: (self.profile / name).read_bytes() for name in files})
        absent = self.plan_cli("--plan-report-read", plan_id)
        self.assertNotEqual(absent.returncode, 0)
        host.send({"type": "plan_report_seal", "context": self.context, "plan_id": plan_id,
                   "evidence_digest": review["evidence_digest"]})
        sealed = self.report_change_result(host, self.context, plan_id, "seal", "plan_report_sealed")
        self.assertEqual(self.execution_counts(), stable)
        self.record("desktop-owner-seals-verified-report", {
            "review": review, "result": sealed, "execution_counts": stable,
        })

    def desktop_retention_preview(self, context, plan_id, report_digest, stable):
        host = self.report_retention_host(context)
        report_path = "plan-reports/" + hashlib.sha256(plan_id.encode()).hexdigest() + ".json"
        files = {name: (self.profile / name).read_bytes()
                 for name in ("plans.json", "operations.json", report_path)}

        def preview():
            review = self.reviewed(host, context, plan_id)
            host.send({"type": "plan_report_retention_preview", "context": context, "plan_id": plan_id})
            result = host.until("plan_report_retention_review")
            self.assertEqual(result["context"], context)
            self.assertEqual(result["plan_id"], plan_id)
            self.assertEqual(result["retirement_digest"], review["retirement_digest"])
            self.assertEqual(result["report_digest"], report_digest)
            self.assertRegex(result["retention_digest"], "^[0-9a-f]{64}$")
            return result

        wrong_context = dict(context, revision=context["revision"] + 1)
        host.send({"type": "plan_report_retention_preview", "context": wrong_context, "plan_id": plan_id})
        self.report_change_result(host, wrong_context, plan_id, "preview_retention", "stale_context")
        initial = preview()
        host.send({"type": "plan_retire_retaining_report", "context": context, "plan_id": plan_id,
                   "retention_digest": "0" * 64})
        self.report_change_result(host, context, plan_id, "retire_retaining", "plan_report_retention_not_prepared")
        self.assertEqual(files, {name: (self.profile / name).read_bytes() for name in files})

        third = self.report_retention_host(self.retained_third_context)
        away = self.transfer_report_control(host, context, plan_id, third, self.retained_third_context)
        self.claim_report_control(host, third, self.retained_third_context, away)
        returned = self.transfer_report_control(third, self.retained_third_context, plan_id, host, context)
        self.claim_report_control(third, host, context, returned)
        transferred_files = {name: (self.profile / name).read_bytes() for name in files}
        host.send({"type": "plan_retire_retaining_report", "context": context, "plan_id": plan_id,
                   "retention_digest": initial["retention_digest"]})
        aba = self.report_change_result(host, context, plan_id, "retire_retaining", "plan_report_retention_digest_mismatch")
        current = preview()
        self.assertNotEqual(current["retention_digest"], initial["retention_digest"])
        self.assertEqual(transferred_files, {name: (self.profile / name).read_bytes() for name in files})

        self.observe_report_context(host, dict(context, pane_id=context["pane_id"] + "-away"))
        self.observe_report_context(host, context)
        host.send({"type": "plan_retire_retaining_report", "context": context, "plan_id": plan_id,
                   "retention_digest": current["retention_digest"]})
        pane_aba = self.report_change_result(host, context, plan_id, "retire_retaining", "plan_report_retention_not_prepared")
        current = preview()

        host.send({"type": "withdraw_intent", "connection_nonce": host.nonce,
                   "intent": 1, "previous_token": None})
        host.until("withdrawal_ready", lambda result: result["intent"] == 1)
        host.send({"type": "plan_retire_retaining_report", "context": context, "plan_id": plan_id,
                   "retention_digest": current["retention_digest"]})
        admission = host.until("operation_error")
        self.assertEqual(admission["operation"], "host_admission")
        self.assertEqual(admission["reason"], "host_not_admitted")
        old_epoch = host.epoch
        host.send({"type": "resume_withdrawal", "connection_nonce": host.nonce, "intent": 1})
        host.epoch = host.until("withdrawal_resumed")["admission_epoch"]
        host.send({"type": "host_metadata", "connection_nonce": host.nonce, "admission_epoch": old_epoch,
                   "metadata": {"type": "context_observed", "context": context}})
        old_admission = host.until("operation_error")
        self.assertEqual(old_admission["reason"], "stale_host_admission")
        host.send({"type": "plan_report_retention_preview", "context": context, "plan_id": plan_id})
        self.report_change_result(host, context, plan_id, "preview_retention", "stale_context")
        self.observe_report_context(host, context)
        current = preview()
        old_nonce = host.nonce
        self.disconnect_host(host)
        host = self.report_retention_host(context)
        self.assertNotEqual(host.nonce, old_nonce)
        host.send({"type": "plan_retire_retaining_report", "context": context, "plan_id": plan_id,
                   "retention_digest": current["retention_digest"]})
        reconnect = self.report_change_result(host, context, plan_id, "retire_retaining", "plan_report_retention_not_prepared")
        current = preview()
        self.assertEqual(transferred_files, {name: (self.profile / name).read_bytes() for name in files})
        self.assertEqual(self.execution_counts(), stable)
        self.disconnect_host(third)
        self.record("desktop-retention-preview-is-explicit-and-fenced", {
            "initial_preview": initial, "fresh_preview": current, "transfer_aba": aba,
            "pane_aba_requires_new_preview": pane_aba,
            "withdrawn_commit": admission, "old_admission": old_admission,
            "reconnect_requires_new_preview": reconnect,
            "preview_and_rejections_leave_journals_unchanged": True, "execution_counts": stable,
        })
        return host, current

    def native_report_catalog(self, host, context):
        rows = []
        digest = None
        while True:
            host.send({"type": "plan_report_catalog", "context": context,
                       "offset": len(rows), "catalog_digest": digest})
            page = host.until("plan_report_catalog_page")
            self.assertEqual(page["context"], context)
            self.assertEqual(page["offset"], len(rows))
            self.assertRegex(page["catalog_digest"], "^[0-9a-f]{64}$")
            if digest is not None:
                self.assertEqual(page["catalog_digest"], digest)
            digest = page["catalog_digest"]
            self.assertLessEqual(len(page["reports"]), 8)
            rows.extend(page["reports"])
            self.assertLessEqual(len(rows), 128)
            if page["next_offset"] is None:
                return {"context": context, "catalog_digest": digest, "reports": rows}
            self.assertEqual(page["next_offset"], len(rows))

    def exercise_native_retained_report(self, context, plan_id, digest, sealed, stable):
        files = {name: (self.profile / name).read_bytes() for name in ("plans.json", "operations.json")}
        host = self.retained_report_host(context)
        catalog = self.native_report_catalog(host, context)
        entry = next(row for row in catalog["reports"] if row["plan_id"] == plan_id)
        self.assertTrue(entry["available"])
        self.assertEqual(entry["report_digest"], digest)
        self.assertTrue(entry["label"].strip())
        wrong_context = dict(context, revision=context["revision"] + 1)
        stale = self.native_report_result(host, wrong_context, plan_id, 0, digest, "stale_context")
        unpinned = self.native_report_result(host, context, plan_id, 0, None, "invalid_plan_report_cursor")

        host.send({"type": "plan_report_read", "context": context, "plan_id": plan_id,
                   "offset": 0, "report_digest": digest})
        first = host.until("plan_report_page")
        self.assertIsNotNone(first["next_offset"])
        away = dict(context, pane_id=context["pane_id"] + "-away")
        self.observe_report_context(host, away)
        self.observe_report_context(host, context)
        aba = self.native_report_result(host, context, plan_id, first["next_offset"], digest,
                                        "plan_report_cursor_stale")

        data = bytearray()
        while True:
            host.send({"type": "plan_report_read", "context": context, "plan_id": entry["plan_id"],
                       "offset": len(data), "report_digest": entry["report_digest"]})
            page = host.until("plan_report_page")
            self.assertEqual(page["plan_id"], plan_id)
            self.assertEqual(page["context"], context)
            self.assertEqual(page["digest"], digest)
            self.assertEqual(page["offset"], len(data))
            data.extend(page["data"].encode())
            self.assertLessEqual(len(data), 512 * 1024)
            if page["next_offset"] is None:
                break
            self.assertEqual(page["next_offset"], len(data))
        self.assertEqual(hashlib.sha256(data).hexdigest(), digest)
        self.assertEqual(bytes(data), sealed.stdout.rstrip("\n").encode())
        refused = []
        for denied_context in (self.context, self.retained_third_context):
            denied_host = self.retained_report_host(denied_context)
            denied_catalog = self.native_report_catalog(denied_host, denied_context)
            self.assertNotIn(plan_id, [row["plan_id"] for row in denied_catalog["reports"]])
            refused.append(self.native_report_result(denied_host, denied_context, plan_id, 0, digest,
                                                     "plan_scope_mismatch"))
        self.assertEqual(files, {name: (self.profile / name).read_bytes() for name in files})
        self.assertEqual(self.execution_counts(), stable)
        self.record("native-retained-report-after-restart", {
            "catalog": catalog, "exact_report_bytes": True, "byte_count": len(data),
            "stale_context": stale, "unpinned": unpinned, "pane_aba": aba,
            "ungranted_sealer_and_previous_controller": refused, "execution_counts": stable,
        })
        return host

    def exercise_retained_report_release(self, context, plan_id, digest, sealed, stable, reader):
        self.disconnect_host(reader)
        host = self.host(context["host_id"], list(delegation.FULL) +
                         ["retained_plan_reports_v1", "plan_report_release_v1"])
        self.observe_report_context(host, context)
        report_path = "plan-reports/" + hashlib.sha256(plan_id.encode()).hexdigest() + ".json"
        before = {name: (self.profile / name).read_bytes()
                  for name in ("plans.json", "operations.json", report_path)}
        preview = self.plan_cli("--plan-report-release", plan_id, context=context)
        self.assertEqual(preview.returncode, 0, preview.stderr)
        review = json.loads(preview.stdout)
        self.assertEqual(review["context"], context)
        self.assertEqual(review["plan_id"], plan_id)
        self.assertEqual(review["report_digest"], digest)
        self.assertRegex(review["release_digest"], "^[0-9a-f]{64}$")
        wrong = self.plan_cli("--plan-report-release", plan_id, context=context, digest="0" * 64)
        self.assertNotEqual(wrong.returncode, 0)
        self.assertEqual(json.loads(wrong.stdout), review)
        operator = OperatorPeer(self.path)
        self.addCleanup(operator.close)
        operator.send({"type": "plan_report_release", "context": context, "plan_id": plan_id,
                       "release_digest": "0" * 64})
        raw_wrong = operator.until("plan_result")
        self.assertEqual(raw_wrong["plan_id"], plan_id)
        self.assertEqual(raw_wrong["status"], "plan_report_release_digest_mismatch")
        for denied_context in (self.context, dict(context, pane_id="wrong-pane"),
                               dict(context, project_id="wrong-project")):
            denied = self.plan_cli("--plan-report-release", plan_id, context=denied_context)
            self.assertNotEqual(denied.returncode, 0)
            self.assertIn("plan_report_access_unavailable", denied.stderr)

        host.send({"type": "plan_report_release_preview", "context": context, "plan_id": plan_id})
        native_preview = host.until("plan_report_release_review")
        self.assertEqual(native_preview["context"], context)
        self.assertEqual(native_preview["plan_id"], plan_id)
        self.assertEqual(native_preview["report_digest"], digest)
        self.assertRegex(native_preview["release_digest"], "^[0-9a-f]{64}$")
        host.send({"type": "plan_report_release", "context": context, "plan_id": plan_id,
                   "release_digest": "0" * 64})
        native_wrong = host.until("plan_report_release_result")
        self.assertEqual(native_wrong, {"type": "plan_report_release_result", "context": context,
                                       "plan_id": plan_id, "action": "release",
                                       "status": "plan_report_release_not_prepared"})
        self.assertEqual(before, {name: (self.profile / name).read_bytes() for name in before})

        host.send({"type": "plan_report_read", "context": context, "plan_id": plan_id,
                   "offset": 0, "report_digest": digest})
        native_page = host.until("plan_report_page")
        self.assertIsNotNone(native_page["next_offset"])
        operator.send({"type": "plan_report_read", "context": context, "plan_id": plan_id,
                       "offset": 0, "report_digest": digest})
        operator_page = operator.until("plan_report_page")
        self.assertIsNotNone(operator_page["next_offset"])
        native_release = None
        release_replay = None
        if args.desktop_release_retained_report:
            host.send({"type": "plan_report_release", "context": context, "plan_id": plan_id,
                       "release_digest": native_preview["release_digest"]})
            native_release = host.until("plan_report_release_result")
            self.assertEqual(native_release, {"type": "plan_report_release_result", "context": context,
                                              "plan_id": plan_id, "action": "release",
                                              "status": "plan_report_access_released"})
            committed = {name: (self.profile / name).read_bytes() for name in before}
            host.send({"type": "plan_report_release", "context": context, "plan_id": plan_id,
                       "release_digest": native_preview["release_digest"]})
            release_replay = host.until("plan_report_release_result")
            self.assertEqual(release_replay, {"type": "plan_report_release_result", "context": context,
                                              "plan_id": plan_id, "action": "release",
                                              "status": "plan_report_release_not_prepared"})
            self.assertEqual(committed, {name: (self.profile / name).read_bytes() for name in committed})
        else:
            released = self.plan_cli("--plan-report-release", plan_id, context=context,
                                     digest=review["release_digest"])
            self.assertEqual(released.returncode, 0, released.stderr)
            self.assertEqual(json.loads(released.stdout), review)
            self.assertIn("plan_report_access_released " + plan_id, released.stderr)
        event = host.until("retained_plan_report_released")
        self.assertEqual(event, {"type": "retained_plan_report_released", "context": context,
                                 "plan_id": plan_id, "report_digest": digest})
        stale_native = self.native_report_result(host, context, plan_id, native_page["next_offset"],
                                                 digest, "plan_scope_mismatch")
        operator.send({"type": "plan_report_read", "context": context, "plan_id": plan_id,
                       "offset": operator_page["next_offset"], "report_digest": digest})
        stale_operator = operator.until("plan_result")
        self.assertEqual(stale_operator["status"], "plan_scope_mismatch")
        self.assertEqual((self.profile / "operations.json").read_bytes(), before["operations.json"])
        self.assertEqual((self.profile / report_path).read_bytes(), before[report_path])
        self.assertNotIn(plan_id, json.loads((self.profile / "plans.json").read_text()).get("retained_reports", {}))

        for phase in ("before-restart", "after-restart"):
            if phase == "after-restart":
                self.crash_coordinator()
                self.start()
                self.peer = None
                host = self.host(context["host_id"], list(delegation.FULL) +
                                 ["retained_plan_reports_v1", "plan_report_release_v1"])
                self.observe_report_context(host, context)
            self.assertNotIn(plan_id, [row["plan_id"] for row in self.report_catalog(context)["reports"]])
            self.assertNotIn(plan_id, [row["plan_id"] for row in self.native_report_catalog(host, context)["reports"]])
            denied = self.plan_cli("--plan-report-read", plan_id, context=context)
            self.assertNotEqual(denied.returncode, 0)
            self.assertIn("plan_scope_mismatch", denied.stderr)
            self.native_report_result(host, context, plan_id, 0, digest, "plan_scope_mismatch")
            source = self.plan_cli("--plan-report-read", plan_id)
            self.assertEqual(source.returncode, 0, source.stderr)
            self.assertEqual(source.stdout, sealed.stdout)
            self.assertEqual((self.profile / report_path).read_bytes(), before[report_path])
            self.assertEqual(self.execution_counts(), stable)
        self.record("retained-report-access-release", {
            "preview": review, "wrong_cli_error": wrong.stderr, "wrong_operator": raw_wrong,
            "native_preview": native_preview, "wrong_native": native_wrong,
            "release_route": "desktop" if args.desktop_release_retained_report else "operator",
            "native_release": native_release, "consumed_native_preview_replay": release_replay,
            "release_event": event, "old_native_page": stale_native, "old_operator_page": stale_operator,
            "original_sealer_bytes_unchanged": True, "released_scope_hidden_after_restart": True,
            "execution_counts": stable,
        })

    def exercise_retained_report_recovery(self, context, plan_id, digest, sealed, stable, reader):
        self.disconnect_host(reader)
        features = list(delegation.FULL) + ["retained_plan_reports_v1", "plan_report_recovery_v1"]
        source = self.host(context["host_id"], features)
        self.observe_report_context(source, context)
        report_path = "plan-reports/" + hashlib.sha256(plan_id.encode()).hexdigest() + ".json"
        immutable = {name: (self.profile / name).read_bytes() for name in ("operations.json", report_path)}
        grants_before = len(json.loads((self.profile / "plans.json").read_text())["retained_reports"])

        def request_result(host, current, action, **fields):
            request_id = "report-recovery-" + action + "-" + uuid.uuid4().hex
            host.send(dict(type="plan_report_recovery_" + action, request_id=request_id,
                           context=current, **fields))
            result = host.until("plan_report_recovery_result",
                                lambda reply: reply["request_id"] == request_id)
            self.assertEqual((result["context"], result["action"]), (current, action))
            return result

        def export(host, current):
            catalog = self.native_report_catalog(host, current)
            entry = next(row for row in catalog["reports"] if row["plan_id"] == plan_id)
            self.assertEqual(entry["report_digest"], digest)
            self.assertTrue(entry["available"])
            request_id = "report-recovery-export-" + uuid.uuid4().hex
            host.send(dict(type="plan_report_recovery_export", request_id=request_id,
                           context=current, plan_id=plan_id, report_digest=entry["report_digest"],
                           catalog_digest=catalog["catalog_digest"]))
            offer = host.until("plan_report_recovery_offer",
                               lambda reply: reply["request_id"] == request_id)
            self.assertEqual((offer["context"], offer["plan_id"], offer["report_digest"]),
                             (current, plan_id, digest))
            self.assertRegex(offer["code"], "^[0-9a-f]{32}$")
            self.assertNotIn(offer["code"].encode(), (self.profile / "plans.json").read_bytes())
            return offer

        def unavailable(host, current, code):
            result = request_result(host, current, "claim", code=code)
            self.assertEqual(result["status"], "report_recovery_unavailable")
            self.assertIsNone(result["plan_id"])
            return result

        catalog = self.native_report_catalog(source, context)
        before_stale = (self.profile / "plans.json").read_bytes()
        stale = request_result(source, context, "export", plan_id=plan_id,
                               report_digest=digest, catalog_digest="0" * 64)
        self.assertEqual(stale["status"], "report_recovery_catalog_stale")
        self.assertEqual((self.profile / "plans.json").read_bytes(), before_stale)
        cancelled_offer = export(source, context)
        fresh = self.native_report_catalog(source, context)
        cancelled = request_result(source, context, "cancel", plan_id=plan_id,
                                   report_digest=digest, catalog_digest=fresh["catalog_digest"])
        self.assertEqual(cancelled["status"], "report_recovery_cancelled")
        self.assertEqual(cancelled["plan_id"], plan_id)
        superseded = export(source, context)
        offer = export(source, context)
        self.assertNotEqual(superseded["code"], offer["code"])
        shadow = self.host("report-recovery-shadow-" + uuid.uuid4().hex, features)
        shadow_context = shadow.context(project=context["project_id"], pane="recovery-shadow")
        unavailable(shadow, shadow_context, cancelled_offer["code"])
        unavailable(shadow, shadow_context, superseded["code"])
        foreign_context = shadow.context(project="wrong-project", revision=2, pane="foreign-report")
        before_claims = (self.profile / "plans.json").read_bytes()
        foreign = unavailable(shadow, foreign_context, offer["code"])
        shadow_context = shadow.context(project=context["project_id"], revision=3, pane="recovery-shadow")
        blocked = request_result(shadow, shadow_context, "claim", code=offer["code"])
        self.assertEqual(blocked["status"], "report_recovery_owner_connected")
        self.assertEqual((self.profile / "plans.json").read_bytes(), before_claims)
        self.assertEqual(immutable, {name: (self.profile / name).read_bytes() for name in immutable})
        self.assertEqual(self.execution_counts(), stable)
        self.disconnect_host(source)
        self.crash_coordinator()
        self.start()
        self.peer = None
        target_name = "recovered-report-window-" + uuid.uuid4().hex
        target = self.host(target_name, features)
        target_context = target.context(project=context["project_id"], pane="recovered-report-pane")
        self.assertNotEqual(target_context["host_id"], context["host_id"])
        unavailable(target, target_context, cancelled_offer["code"])
        unavailable(target, target_context, superseded["code"])
        unavailable(target, target_context, "0" * 32)
        recovered = request_result(target, target_context, "claim", code=offer["code"])
        self.assertEqual((recovered["status"], recovered["plan_id"]), ("report_access_recovered", plan_id))
        unavailable(target, target_context, offer["code"])
        moved_book = json.loads((self.profile / "plans.json").read_text())
        self.assertNotIn(plan_id, moved_book["plans"])
        self.assertNotIn(plan_id, moved_book.get("retirements", {}))
        self.assertEqual(len(moved_book["retained_reports"]), grants_before)
        self.assertEqual(moved_book["retained_reports"][plan_id]["scope"], target_context)
        self.assertEqual(moved_book["retained_reports"][plan_id]["report_digest"], digest)
        for phase in ("after-recovery", "after-second-restart"):
            if phase == "after-second-restart":
                self.crash_coordinator()
                self.start()
                self.peer = None
                target = self.host(target_name, features)
                self.observe_report_context(target, target_context)
            new_catalog = self.native_report_catalog(target, target_context)
            entry = next(row for row in new_catalog["reports"] if row["plan_id"] == plan_id)
            self.assertTrue(entry["available"])
            self.assertEqual(entry["report_digest"], digest)
            self.assertTrue(entry["label"].strip())
            data = bytearray()
            while True:
                target.send(dict(type="plan_report_read", context=target_context, plan_id=entry["plan_id"],
                                 offset=len(data), report_digest=entry["report_digest"]))
                page = target.until("plan_report_page")
                self.assertEqual((page["context"], page["plan_id"], page["offset"], page["digest"]),
                                 (target_context, plan_id, len(data), digest))
                data.extend(page["data"].encode())
                self.assertLessEqual(len(data), 512 * 1024)
                if page["next_offset"] is None:
                    break
                self.assertEqual(page["next_offset"], len(data))
            self.assertEqual(hashlib.sha256(data).hexdigest(), digest)
            self.assertEqual(bytes(data), sealed.stdout.rstrip("\n").encode())
            old_catalog = self.report_catalog(context)
            self.assertNotIn(plan_id, [row["plan_id"] for row in old_catalog["reports"]])
            old_read = self.plan_cli("--plan-report-read", plan_id, context=context)
            self.assertNotEqual(old_read.returncode, 0)
            self.assertIn("plan_scope_mismatch", old_read.stderr)
            old_host = self.host(context["host_id"], features)
            self.observe_report_context(old_host, context)
            self.assertNotIn(plan_id, [row["plan_id"] for row in self.native_report_catalog(old_host, context)["reports"]])
            self.native_report_result(old_host, context, plan_id, 0, digest, "plan_scope_mismatch")
            unavailable(old_host, context, offer["code"])
            original = self.plan_cli("--plan-report-read", plan_id)
            self.assertEqual(original.returncode, 0, original.stderr)
            self.assertEqual(original.stdout, sealed.stdout)
            unavailable(target, target_context, offer["code"])
            self.assertEqual(immutable, {name: (self.profile / name).read_bytes() for name in immutable})
            self.assertEqual(self.execution_counts(), stable)
        self.record("retained-report-recovered-to-new-host-after-restart", {
            "old_context": context, "new_context": target_context,
            "initial_catalog": catalog, "new_catalog": new_catalog,
            "code_sha256": hashlib.sha256(offer["code"].encode()).hexdigest(),
            "stale_catalog": stale, "cancelled": cancelled, "wrong_project": foreign,
            "owner_connected": blocked, "recovered": recovered,
            "single_use_across_restart": True, "original_sealer_bytes_unchanged": True,
            "operation_journal_and_executions_unchanged": True, "execution_counts": stable,
        })

    def transfer_report_control(self, source, context, plan_id, receiver, destination):
        review = self.reviewed(source, context, plan_id)
        source.send({"type": "plan_transfer_export", "context": context, "plan_id": plan_id,
                     "evidence_digest": review["evidence_digest"], "receiver": destination})
        offer = source.until("plan_transfer_offer")
        self.assertEqual(offer["status"], "plan_transfer_offered")
        return offer

    def claim_report_control(self, source, receiver, destination, offer):
        receiver.send({"type": "plan_transfer_claim", "context": destination, "code": offer["code"]})
        self.assertEqual(receiver.until("plan_transfer_result")["status"], "plan_transfer_claimed")
        source.until("plan_control_transferred")

    def exercise_transferred_report(self, plan_id, sealed, stable):
        if self.peer is None:
            self.connect_origin()
        source = self.peer
        receiver = self.host("report-receiver")
        destination = receiver.context("report-view", self.context["project_id"], pane="report-pane")
        third = self.host("report-third")
        third_context = third.context("third-report-view", self.context["project_id"], pane="third-pane")
        denied = self.plan_cli("--plan-report-read", plan_id, context=destination)
        self.assertNotEqual(denied.returncode, 0)
        self.assertIn("plan_scope_mismatch", denied.stderr)
        offer = self.transfer_report_control(source, self.context, plan_id, receiver, destination)
        pending = self.plan_cli("--plan-report-read", plan_id, context=destination)
        self.assertNotEqual(pending.returncode, 0)
        self.assertIn("plan_scope_mismatch", pending.stderr)
        self.claim_report_control(source, receiver, destination, offer)
        accepted = self.plan_cli("--plan-report-read", plan_id, context=destination)
        self.assertEqual(accepted.returncode, 0, accepted.stderr)
        self.assertEqual(accepted.stdout, sealed.stdout)
        for context in (dict(destination, pane_id="wrong-pane"), dict(destination, project_id="wrong-project")):
            wrong = self.plan_cli("--plan-report-read", plan_id, context=context)
            self.assertNotEqual(wrong.returncode, 0)
        operator = OperatorPeer(self.path)
        self.addCleanup(operator.close)
        operator.send({"type": "plan_report_read", "plan_id": plan_id, "context": destination,
                       "offset": 0, "report_digest": None})
        page = operator.until("plan_report_page")
        self.assertIsNotNone(page["next_offset"], "real schema3 report must span multiple pages")
        expected_digest = hashlib.sha256(sealed.stdout.rstrip("\n").encode()).hexdigest()
        self.assertEqual(page["digest"], expected_digest)
        self.assertTrue(sealed.stdout.startswith(page["data"]))
        away = self.transfer_report_control(receiver, destination, plan_id, third, third_context)
        self.claim_report_control(receiver, third, third_context, away)
        self.assertNotEqual(self.plan_cli("--plan-report-read", plan_id, context=destination).returncode, 0)
        third_read = self.plan_cli("--plan-report-read", plan_id, context=third_context)
        self.assertEqual(third_read.returncode, 0, third_read.stderr)
        self.assertEqual(third_read.stdout, sealed.stdout)
        returned = self.transfer_report_control(third, third_context, plan_id, receiver, destination)
        self.claim_report_control(third, receiver, destination, returned)
        operator.send({"type": "plan_report_read", "plan_id": plan_id, "context": destination,
                       "offset": page["next_offset"], "report_digest": page["digest"]})
        rejected = operator.until("plan_result")
        self.assertEqual(rejected["status"], "plan_report_cursor_stale")
        fresh = self.plan_cli("--plan-report-read", plan_id, context=destination)
        self.assertEqual(fresh.returncode, 0, fresh.stderr)
        self.assertEqual(fresh.stdout, sealed.stdout)
        permanent = self.plan_cli("--plan-report-read", plan_id)
        self.assertEqual(permanent.returncode, 0, permanent.stderr)
        self.assertEqual(permanent.stdout, sealed.stdout)
        self.assertEqual(self.execution_counts(), stable)
        self.record("transferred-report-live-scope-and-aba", {
            "report_digest": expected_digest, "first_page": page,
            "stale_continuation": rejected, "accepted_bytes_equal": True,
            "source_archive_retained": True, "pending_offer_denied": True,
            "execution_counts": stable,
        })
        if args.retain_transferred_report:
            before_preview = self.report_catalog(destination)
            self.assertNotIn(plan_id, [entry["plan_id"] for entry in before_preview["reports"]])
            preview_files = {name: (self.profile / name).read_bytes() for name in ("plans.json", "operations.json")}
            preview = self.plan_cli("--plan-retire", plan_id, context=destination, retain=True)
            self.assertEqual(preview.returncode, 0, preview.stderr)
            observed = json.loads(preview.stdout)
            self.assertIsInstance(observed["retention_digest"], str)
            self.assertEqual(observed["report_digest"], expected_digest)
            self.assertIsInstance(observed["retirement_digest"], str)
            self.assertEqual(self.report_catalog(destination), before_preview)
            self.assertEqual(preview_files, {name: (self.profile / name).read_bytes() for name in preview_files})
            before_wrong = {name: (self.profile / name).read_bytes() for name in ("plans.json", "operations.json")}
            wrong = self.plan_cli("--plan-retire", plan_id, context=destination, digest="0" * 64, retain=True)
            self.assertNotEqual(wrong.returncode, 0)
            direct = OperatorPeer(self.path)
            self.addCleanup(direct.close)
            direct.send({"type": "plan_retire_retaining_report", "context": destination,
                         "plan_id": plan_id, "retention_digest": "0" * 64})
            direct_wrong = direct.until("plan_result")
            self.assertEqual(direct_wrong["status"], "plan_report_retention_digest_mismatch")
            receiver.send({"type": "plan_report_retention_preview", "context": destination, "plan_id": plan_id})
            self.assertEqual(receiver.until("plan_result")["status"], "operator_plan_report_only")
            for change in (
                {"type": "plan_report_seal", "evidence_digest": observed["evidence_digest"]},
                {"type": "plan_retire_retaining_report", "retention_digest": observed["retention_digest"]},
            ):
                receiver.send(dict(change, context=destination, plan_id=plan_id))
                legacy_change = receiver.until("plan_result")
                self.assertEqual(legacy_change["status"], "operator_plan_report_only")
                self.assertEqual(legacy_change["plan_id"], plan_id)
            receiver.send({"type": "plan_report_catalog", "context": destination,
                           "offset": 0, "catalog_digest": None})
            host_catalog = receiver.until("plan_result")
            self.assertEqual(host_catalog["status"], "operator_plan_report_only")
            self.assertIsNone(host_catalog["plan_id"])
            self.assertEqual(before_wrong, {name: (self.profile / name).read_bytes() for name in before_wrong})
            away = self.transfer_report_control(receiver, destination, plan_id, third, third_context)
            self.claim_report_control(receiver, third, third_context, away)
            returned = self.transfer_report_control(third, third_context, plan_id, receiver, destination)
            self.claim_report_control(third, receiver, destination, returned)
            before_stale = {name: (self.profile / name).read_bytes() for name in ("plans.json", "operations.json")}
            stale = self.plan_cli("--plan-retire", plan_id, context=destination,
                                  digest=observed["retention_digest"], retain=True)
            self.assertNotEqual(stale.returncode, 0)
            direct.send({"type": "plan_retire_retaining_report", "context": destination,
                         "plan_id": plan_id, "retention_digest": observed["retention_digest"]})
            direct_stale = direct.until("plan_result")
            self.assertEqual(direct_stale["status"], "plan_report_retention_digest_mismatch")
            self.assertEqual(before_stale, {name: (self.profile / name).read_bytes() for name in before_stale})
            still_live = self.plan_cli("--plan-report-read", plan_id, context=destination)
            self.assertEqual(still_live.returncode, 0, still_live.stderr)
            self.assertEqual(still_live.stdout, sealed.stdout)
            self.assertEqual(self.execution_counts(), stable)
            self.retained_third_context = third_context
            self.record("retention-preview-rejects-wrong-and-aba", {
                "preview": observed, "wrong_digest_error": wrong.stderr,
                "stale_after_transfer_error": stale.stderr, "direct_wrong": direct_wrong,
                "direct_stale": direct_stale, "preview_catalog": before_preview,
                "host_catalog_rejected": host_catalog,
                "execution_counts": stable,
            })
        return destination

    def refuse_unfinished_report(self, plan_id, label):
        before = self.execution_counts()
        review = self.plan_cli("--plan-review", plan_id)
        self.assertEqual(review.returncode, 0, review.stderr)
        observed = json.loads(review.stdout)
        result = self.plan_cli(
            "--plan-report", plan_id, digest=observed["evidence_digest"]
        )
        self.assertNotEqual(result.returncode, 0, result.stdout)
        absent = self.plan_cli("--plan-report-read", plan_id)
        self.assertNotEqual(absent.returncode, 0, absent.stdout)
        self.assertEqual(self.execution_counts(), before)
        self.record(
            label,
            {
                "observed_review": observed,
                "seal_error": result.stderr,
                "read_error": absent.stderr,
                "execution_counts": before,
            },
        )
        return observed

    def exercise_verified_plan_report(self, plan_id, verify, repo):
        accepted = self.wait_op(verify["operation"], "succeeded")
        proof = accepted["binding"]["shell_validation"]
        accepted_head = self.git(verify["worktree"], "rev-parse", "HEAD")
        self.close_source_identity = {
            "schema_version": 1,
            "accepted_source_head": accepted_head,
            "accepted_source_task": verify["task"],
            "accepted_source_operation": verify["operation"],
            "accepted_source_validation_run_id": proof["run_id"],
            "accepted_source_validation_attempt": proof["validation_attempt"],
            "program_sha256": hashlib.sha256(
                (verify["worktree"] / "fixture-build").read_bytes()
            ).hexdigest(),
            "source_sha256": hashlib.sha256(
                (verify["worktree"] / "fixture.c").read_bytes()
            ).hexdigest(),
        }
        ready_review = self.refuse_unfinished_report(plan_id, "ready-close-cannot-seal")
        self.connect_origin()
        if self.prepared_handoffs:
            review = self.reviewed(self.peer, self.context, plan_id)
            self.prepare_node("close", plan_id, review)
            self.refuse_unfinished_report(plan_id, "prepared-close-cannot-seal")
            proposal = None
        else:
            declined = self.another(
                self.peer, self.context, "explicit-close-offer-declined"
            )
            counts = self.execution_counts()
            self.peer.send(
                {
                    "type": "cognition_proposal_decline",
                    "proposal_id": declined["proposal_id"],
                }
            )
            self.assertEqual(self.result(self.peer, declined["proposal_id"]), "declined")
            self.assertEqual(self.execution_counts(), counts)
            self.assertEqual(
                self.view(self.peer, self.context, plan_id)["close"]["state"], "ready"
            )
            self.refuse_unfinished_report(plan_id, "declined-close-cannot-seal")
            proposal = self.another(
                self.peer, self.context, "explicit-close-offer-approved"
            )
        handoff = self.select_and_approve("close", proposal, plan_id)
        close = self.launch_node("close", handoff, repo, accepted_head)
        starts = json.loads(
            (close["profile"] / "invocations").read_text().splitlines()[0]
        )
        self.assertEqual(starts["initial_head"], accepted_head)
        self.assertEqual(
            starts["initial_artifact_sha256"],
            self.close_source_identity["program_sha256"],
        )
        self.refuse_unfinished_report(plan_id, "live-close-cannot-seal")
        self.finish_provider(close)
        failed, failed_op = self.validate("close", close, 1, "failed")
        self.assertNotEqual(failed_op["binding"]["shell_validation"]["exit_code"], 0)
        self.refuse_unfinished_report(plan_id, "failed-close-cannot-seal")
        rejection = self.workspace_command(
            {
                "ControlNative": {
                    "control": close["control"],
                    "operation": str(uuid.uuid4()),
                    "action": {
                        "MutateTask": {
                            "expected_sequence": failed["sequence"],
                            "mutation": "Complete",
                        }
                    },
                }
            },
            expect_error=True,
        )
        self.record("failed-close-cannot-complete", {"error": rejection})
        artifact = close["worktree"] / "close-artifact.json"
        original_artifact = artifact.read_bytes()
        for key, value in self.close_source_identity.items():
            self.assertEqual(json.loads(original_artifact)[key], value)
        (close["worktree"] / "close-reviewed.sha256").write_text(
            hashlib.sha256(original_artifact).hexdigest() + "\n"
        )
        self.git(close["worktree"], "add", "close-reviewed.sha256")
        self.git(
            close["worktree"],
            "-c",
            "user.name=Fixture reviewer",
            "-c",
            "user.email=fixture@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--quiet",
            "-m",
            "Explicit review of exact Close artifact",
        )
        validated, _ = self.validate("close", close, 2, "passed")
        self.assertEqual(artifact.read_bytes(), original_artifact)
        self.assertEqual(close["marker"].read_text().splitlines(), ["close", "close"])
        self.refuse_unfinished_report(
            plan_id, "passed-but-unaccepted-close-cannot-seal"
        )
        inspected = self.workspace_command({"InspectResult": {"id": close["session"]}})[
            "Result"
        ]["report"]
        self.assertTrue(inspected["validation_current"])
        self.record("close-reviewed-result", inspected)
        self.act(
            close["control"],
            {
                "MutateTask": {
                    "expected_sequence": validated["sequence"],
                    "mutation": "Complete",
                }
            },
        )
        self.wait_op(close["operation"], "succeeded")
        self.assertTrue(
            all(
                node["state"] == "completed"
                for node in self.plan_nodes(plan_id).values()
            )
        )
        stable = self.execution_counts()
        wrong_context = dict(self.context, project_id="wrong-project")
        wrong = self.plan_cli(
            "--plan-report",
            plan_id,
            context=wrong_context,
            digest=ready_review["evidence_digest"],
        )
        self.assertNotEqual(wrong.returncode, 0, wrong.stdout)
        stale = self.plan_cli(
            "--plan-report", plan_id, digest=ready_review["evidence_digest"]
        )
        self.assertNotEqual(stale.returncode, 0, stale.stdout)
        observed = self.plan_cli("--plan-review", plan_id)
        self.assertEqual(observed.returncode, 0, observed.stderr)
        review = json.loads(observed.stdout)
        if args.desktop_report_retention:
            self.desktop_seal_report(plan_id, review, ready_review["evidence_digest"], stable)
            sealed = self.plan_cli("--plan-report-read", plan_id)
        else:
            sealed = self.plan_cli(
                "--plan-report", plan_id, digest=review["evidence_digest"]
            )
        self.assertEqual(sealed.returncode, 0, sealed.stderr)
        report = json.loads(sealed.stdout)
        application_receipt = getattr(self, "workspace_applied_receipt", None)
        expected_keys = {
            "schema_version", "plan_id", "context", "plan_json",
            "evidence_digest", "control_revision", "nodes", "repairs",
        }
        if application_receipt is not None:
            expected_keys.add("applications")
        self.assertEqual(set(report), expected_keys)
        self.assertEqual(report["schema_version"], 3 if application_receipt is not None else 2)
        self.assertEqual(report["plan_id"], plan_id)
        self.assertEqual(report["context"], self.context)
        self.assertEqual(json.loads(report["plan_json"]), review["plan"])
        self.assertEqual(report["evidence_digest"], review["evidence_digest"])
        self.assertEqual(report["control_revision"], 0)
        entries = {entry["node"]["node_id"]: entry for entry in report["nodes"]}
        self.assertEqual(set(entries), {"build", "verify", "close"})
        for node in entries:
            entry, task = entries[node], self.nodes_started[node]
            op = self.wait_op(task["operation"], "succeeded")
            self.assertEqual(entry["node"]["state"], "completed")
            self.assertEqual(entry["node"]["operation_id"], task["operation"])
            self.assertEqual(entry["node"]["proof"]["receipt"], op["op"]["receipt"])
            self.assertEqual(
                entry["shell_validation"], op["binding"]["shell_validation"]
            )
            self.assertEqual(entry["shell_validation"]["exit_code"], 0)
        repair, = report["repairs"]
        self.assertEqual(repair["operation_id"], self.approved_repair_operation)
        self.assertEqual(repair["approved_context"], self.context)
        self.assertGreater(repair["approved_at_ms"], 0)
        origin = repair["origin"]
        self.assertEqual(origin["plan_id"], plan_id)
        self.assertEqual(origin["node_id"], "verify")
        self.assertEqual(origin["source_operation_id"], self.approved_repair_source_operation)
        self.assertEqual(origin["source_task_id"], self.approved_repair_source_task)
        self.assertEqual(origin["shell_validation"], self.approved_repair_source)
        self.assertNotEqual(origin["shell_validation"]["exit_code"], 0)
        self.assertEqual(repair["outcome"], {
            "state": "succeeded", "task_id": self.approved_repair_task, "verified": True,
        })
        source_pass = entries["verify"]["shell_validation"]
        self.assertGreater(source_pass["validation_attempt"], origin["shell_validation"]["validation_attempt"])
        self.assertNotEqual(source_pass["run_id"], origin["shell_validation"]["run_id"])
        self.assertEqual(source_pass["exit_code"], 0)
        if application_receipt is not None:
            evidence = application_receipt["evidence"]
            self.assertTrue(application_receipt["applied"])
            expected_application = {
                "repair_operation_id": self.approved_repair_operation,
                "target_task_id": self.approved_repair_source_task,
                "source_task_id": self.approved_repair_task,
                "application_id": application_receipt["operation"],
                "review_digest": application_receipt["digest"],
                "confirmation": "reconciled_postimage" if application_receipt.get("resolution_digest") else "workspace_applied",
            }
            for field in (
                "target_head", "repair_head", "target_validation_run_id",
                "source_validation_run_id", "target_validation_attempt", "source_validation_attempt",
            ):
                expected_application[field] = evidence[field]
            if application_receipt.get("resolution_digest"):
                expected_application["resolution_digest"] = application_receipt["resolution_digest"]
            self.assertEqual(report["applications"], [expected_application])
            self.assertEqual(evidence["target_validation_run_id"], origin["shell_validation"]["run_id"])
            self.assertEqual(evidence["target_validation_attempt"], origin["shell_validation"]["validation_attempt"])
            accepted_repair = self.wait_op(self.approved_repair_operation, "succeeded")
            self.assertEqual(evidence["source_validation_run_id"], accepted_repair["binding"]["shell_validation"]["run_id"])
            self.assertEqual(evidence["source_validation_attempt"], accepted_repair["binding"]["shell_validation"]["validation_attempt"])
        else:
            # A manually matching Git result cannot manufacture Workspace consent.
            self.assertNotIn("applications", report)
        self.record("report-distinguishes-workspace-and-manual-application", {
            "schema_version": report["schema_version"],
            "workspace_receipt": application_receipt,
            "applications": report.get("applications", []),
        })
        repeated = self.plan_cli(
            "--plan-report", plan_id, digest=review["evidence_digest"]
        )
        self.assertEqual(repeated.returncode, 0, repeated.stderr)
        self.assertEqual(json.loads(repeated.stdout), report)
        read = self.plan_cli("--plan-report-read", plan_id)
        self.assertEqual(read.returncode, 0, read.stderr)
        self.assertEqual(json.loads(read.stdout), report)
        self.assertEqual(self.execution_counts(), stable)
        self.record("verified-plan-report-sealed", report)
        retirement_context = self.context
        verify_transfer = args.transferred_plan_report and application_receipt is not None
        if verify_transfer:
            self.assertEqual(report["schema_version"], 3)
            retirement_context = self.exercise_transferred_report(plan_id, sealed, stable)
        self.crash_coordinator()
        self.start()
        self.peer = None
        read = self.plan_cli("--plan-report-read", plan_id)
        self.assertEqual(read.returncode, 0, read.stderr)
        self.assertEqual(json.loads(read.stdout), report)
        self.assertEqual(self.execution_counts(), stable)
        if verify_transfer:
            borrowed = self.plan_cli("--plan-report-read", plan_id, context=retirement_context)
            self.assertEqual(borrowed.returncode, 0, borrowed.stderr)
            self.assertEqual(borrowed.stdout, sealed.stdout)
        latest = self.plan_cli("--plan-review", plan_id, context=retirement_context)
        self.assertEqual(latest.returncode, 0, latest.stderr)
        retirement = json.loads(latest.stdout)["retirement_digest"]
        self.assertTrue(retirement)
        retain_report = verify_transfer and args.retain_transferred_report
        retained_operator = None
        retired = None
        if retain_report:
            if args.desktop_report_retention:
                expected_report_digest = hashlib.sha256(sealed.stdout.rstrip("\n").encode()).hexdigest()
                retention_host, retention = self.desktop_retention_preview(
                    retirement_context, plan_id, expected_report_digest, stable)
            else:
                preview = self.plan_cli("--plan-retire", plan_id, context=retirement_context, retain=True)
                self.assertEqual(preview.returncode, 0, preview.stderr)
                retention = json.loads(preview.stdout)
            self.assertEqual(retention["report_digest"], hashlib.sha256(sealed.stdout.rstrip("\n").encode()).hexdigest())
            retained_operator = OperatorPeer(self.path)
            self.addCleanup(retained_operator.close)
            retained_operator.send({"type": "plan_report_read", "plan_id": plan_id, "context": retirement_context,
                                    "offset": 0, "report_digest": None})
            retained_page = retained_operator.until("plan_report_page")
            self.assertIsNotNone(retained_page["next_offset"])
            if args.desktop_report_retention:
                retention_host.send({"type": "plan_retire_retaining_report", "context": retirement_context,
                                     "plan_id": plan_id, "retention_digest": retention["retention_digest"]})
                committed = self.report_change_result(retention_host, retirement_context, plan_id,
                                                       "retire_retaining", "plan_retired_report_retained")
                retirement_status = committed["status"]
                retirement_stdout = json.dumps(retention)
                committed_files = {name: (self.profile / name).read_bytes()
                                   for name in ("plans.json", "operations.json")}
                retention_host.send({"type": "plan_retire_retaining_report", "context": retirement_context,
                                     "plan_id": plan_id, "retention_digest": retention["retention_digest"]})
                replay = self.report_change_result(retention_host, retirement_context, plan_id,
                                                    "retire_retaining", "plan_report_retention_not_prepared")
                self.assertEqual(committed_files, {name: (self.profile / name).read_bytes() for name in committed_files})
                self.record("desktop-receiver-explicitly-retires-with-report", {
                    "preview": retention, "result": committed, "consumed_preview_replay": replay,
                    "execution_counts": self.execution_counts(),
                })
            else:
                retired = self.plan_cli("--plan-retire", plan_id, context=retirement_context,
                                        digest=retention["retention_digest"], retain=True)
        else:
            retired = self.plan_cli("--plan-retire", plan_id, context=retirement_context, digest=retirement)
        if retired is not None:
            self.assertEqual(retired.returncode, 0, retired.stderr)
            retirement_status = retired.stderr.split()[0]
            retirement_stdout = retired.stdout
        retired_book = json.loads((self.profile / "plans.json").read_text())
        self.assertNotIn(plan_id, retired_book["plans"])
        retired_ledger = json.loads((self.profile / "operations.json").read_text())
        retired_operations = {task["operation"] for node, task in self.nodes_started.items() if node in ("build", "verify", "close")}
        self.assertTrue(retired_operations.isdisjoint(retired_ledger.get("plan_pins", [])))
        self.record("retirement-removes-plan-and-releases-proofs", {
            "plan_removed": True, "released_operations": sorted(retired_operations),
            "remaining_plan_pins": retired_ledger.get("plan_pins", []),
        })
        if retain_report:
            self.assertEqual(retirement_status, "plan_retired_report_retained")
            retained_operator.send({"type": "plan_report_read", "plan_id": plan_id, "context": retirement_context,
                                    "offset": retained_page["next_offset"], "report_digest": retained_page["digest"]})
            stale = retained_operator.until("plan_result")
            self.assertEqual(stale["status"], "plan_report_cursor_stale")
            catalogs = {}
            for phase in ("before-restart", "after-restart"):
                if phase == "after-restart":
                    self.crash_coordinator()
                    self.start()
                    self.peer = None
                catalog_files = {name: (self.profile / name).read_bytes() for name in ("plans.json", "operations.json")}
                catalog = self.report_catalog(retirement_context)
                discovered = [entry for entry in catalog["reports"] if entry["plan_id"] == plan_id]
                self.assertEqual(len(discovered), 1)
                self.assertEqual(discovered[0]["report_digest"], retention["report_digest"])
                self.assertTrue(discovered[0]["available"])
                self.assertTrue(discovered[0]["label"].strip())
                self.assertEqual(catalog_files, {name: (self.profile / name).read_bytes() for name in catalog_files})
                catalogs[phase] = catalog
                retained = self.plan_cli("--plan-report-read", discovered[0]["plan_id"], context=catalog["context"])
                self.assertEqual(retained.returncode, 0, retained.stderr)
                self.assertEqual(retained.stdout, sealed.stdout)
                source_archive = self.plan_cli("--plan-report-read", plan_id)
                self.assertEqual(source_archive.returncode, 0, source_archive.stderr)
                self.assertEqual(source_archive.stdout, sealed.stdout)
                for denied_context in (self.retained_third_context,
                                       dict(retirement_context, pane_id="wrong-pane"),
                                       dict(retirement_context, project_id="wrong-project")):
                    denied = self.plan_cli("--plan-report-read", plan_id, context=denied_context)
                    self.assertNotEqual(denied.returncode, 0)
                    denied_catalog = self.report_catalog(denied_context)
                    self.assertNotIn(plan_id, [entry["plan_id"] for entry in denied_catalog["reports"]])
                self.assertEqual(self.execution_counts(), stable)
            self.assertEqual(catalogs["before-restart"], catalogs["after-restart"])
            report_reader = self.exercise_native_retained_report(retirement_context, plan_id,
                                                                retention["report_digest"], sealed, stable)
            self.record("retained-report-survives-retirement-and-restart", {
                "preview": retention, "old_cursor": stale,
                "catalogs": catalogs, "report_identity_discovered_after_restart": True,
                "source_and_controller_bytes_unchanged": True,
                "third_and_wrong_scopes_denied": True, "execution_counts": stable,
            })
            if args.recover_retained_report:
                self.exercise_retained_report_recovery(retirement_context, plan_id,
                                                        retention["report_digest"], sealed, stable, report_reader)
            if args.release_retained_report:
                self.exercise_retained_report_release(retirement_context, plan_id,
                                                       retention["report_digest"], sealed, stable, report_reader)
        elif verify_transfer:
            revoked = self.plan_cli("--plan-report-read", plan_id, context=retirement_context)
            self.assertNotEqual(revoked.returncode, 0)
            self.assertIn("plan_scope_mismatch", revoked.stderr)
            catalog = self.report_catalog(retirement_context)
            self.assertNotIn(plan_id, [entry["plan_id"] for entry in catalog["reports"]])
            self.crash_coordinator()
            self.start()
            self.peer = None
            host = self.retained_report_host(retirement_context)
            native_catalog = self.native_report_catalog(host, retirement_context)
            self.assertNotIn(plan_id, [entry["plan_id"] for entry in native_catalog["reports"]])
            native_denied = self.native_report_result(
                host, retirement_context, plan_id, 0,
                hashlib.sha256(sealed.stdout.rstrip("\n").encode()).hexdigest(), "plan_scope_mismatch")
            self.record("retired-report-revokes-borrower", {
                "error": revoked.stderr, "catalog": catalog,
                "native_catalog": native_catalog, "native_denied": native_denied,
            })
        archived = self.plan_cli("--plan-report-read", plan_id)
        self.assertEqual(archived.returncode, 0, archived.stderr)
        self.assertEqual(json.loads(archived.stdout), report)
        other = self.plan_cli("--plan-report-read", plan_id, context=wrong_context)
        self.assertNotEqual(other.returncode, 0, other.stdout)
        self.assertEqual(self.execution_counts(), stable)
        self.record(
            "verified-report-survives-retirement",
            {
                "report": report,
                "execution_counts": stable,
                "retire_stdout": retirement_stdout,
            },
        )
        self.proof.update(
            verified_plan_report=True,
            accepted_plan_nodes=3,
            dispatched_nodes=3,
            provider_requests=len(self.requests()),
            native_provider_starts=4,
            undispatched_ready_sentinel=None,
            explicit_close_review=True,
            report_survives_restart_and_retire=True,
        )

    def execution_counts(self):
        return {
            "model_requests": len(self.requests()),
            "operations": len(self.ops()),
            "provider_starts": {
                node: len((row["profile"] / "invocations").read_text().splitlines())
                for node, row in self.nodes_started.items()
            },
            "validation_runs": {
                node: len(row["marker"].read_text().splitlines())
                if row["marker"].exists()
                else 0
                for node, row in self.nodes_started.items()
            },
        }

    def reviewed(self, host, context, plan_id):
        if "plan_repair_evidence_v1" not in host.features:
            return super().reviewed(host, context, plan_id)
        host.send(dict(type="plan_review", context=context, plan_id=plan_id))
        review = host.until("plan_view")
        self.assertEqual(review["context"], context)
        self.assertEqual(review["plan_id"], plan_id)
        offset = 0
        snapshot = None
        failures = []
        while offset is not None:
            request = dict(type="plan_repair_proof_read", context=context, plan_id=plan_id,
                           digest=review["evidence_digest"], offset=offset)
            if snapshot is not None:
                request["repair_snapshot"] = snapshot
            host.send(request)
            page = host.until("plan_repair_proof_page")
            self.assertEqual(page["context"], context)
            self.assertEqual(page["plan_id"], plan_id)
            self.assertEqual(page["digest"], review["evidence_digest"])
            self.assertEqual(page["offset"], offset)
            self.assertRegex(page["repair_snapshot"], r"^[0-9a-f]{64}$")
            if snapshot is None:
                snapshot = page["repair_snapshot"]
            self.assertEqual(page["repair_snapshot"], snapshot)
            failures.extend(page["repair_failures"])
            offset = page["next_offset"]
        review["repair_snapshot"] = snapshot
        review["repair_failures"] = failures
        return review

    def repair_prepare(self, plan_id, expected_status="plan_repair_proposed", digest=None,
                       repair_digest=None, legacy=False):
        review = self.reviewed(self.peer, self.context, plan_id)
        before = self.execution_counts()
        request = dict(type="plan_repair_propose", context=self.context, plan_id=plan_id,
                       node_id="verify", evidence_digest=review["evidence_digest"]
                       if digest is None else digest)
        if "repair_failures" in review and not legacy:
            request["type"] = "plan_repair_propose_reviewed"
            if repair_digest is None:
                [failure] = [failure for failure in review["repair_failures"] if failure["node_id"] == "verify"]
                repair_digest = failure["repair_digest"]
            request["repair_digest"] = repair_digest
        self.peer.send(request)
        response = self.peer.until("plan_result")
        self.assertEqual(response["status"], expected_status, response)
        self.assertEqual(self.execution_counts(), before)
        if expected_status != "plan_repair_proposed":
            self.none_within(self.peer, "cognition_proposal", seconds=0.15)
            return None, review
        proposal = self.peer.until("cognition_proposal")["proposal"]
        self.assertEqual(proposal["change"]["kind"], "agent_task")
        self.assertEqual(self.execution_counts(), before)
        return proposal, review

    def failed_summary(self, goal, verify, failed_op):
        prefix = "Failed plan verification\n"
        self.assertTrue(goal.startswith(prefix), goal)
        value, offset = json.JSONDecoder().raw_decode(goal[len(prefix) :])
        self.assertTrue(
            goal[len(prefix) + offset :].strip(), "missing separate repair instruction"
        )
        shell = failed_op["binding"]["shell_validation"]
        expected = {
            "node_id": "verify",
            "operation_id": verify["operation"],
            "task_id": verify["task"],
            "validation_operation_id": shell["validation_operation_id"],
            "run_id": shell["run_id"],
            "validation_attempt": shell["validation_attempt"],
            "exit_code": shell["exit_code"],
        }
        self.assertNotEqual(expected["exit_code"], 0)
        self.assertEqual(value, expected)
        return value

    def approval_without_execution(self, proposal, expected_status):
        before = self.execution_counts()
        self.assertEqual(
            self.approve(self.peer, self.context, proposal), expected_status
        )
        self.assertEqual(self.execution_counts(), before)

    def exercise_repair_proposals(self, plan_id, verify, failed_op, repo):
        self.close_origin()
        unnegotiated = [
            feature for feature in delegation.FULL if feature != "plan_repair_v1"
        ]
        self.peer = self.host("plan-host", features=unnegotiated)
        self.context = self.peer.context("build", "alpha")
        self.peer.task("build", 3, "failed")
        self.assertNotIn("plan_repair_v1", self.peer.features)
        self.repair_prepare(plan_id, "plan_repair_not_negotiated")
        self.record(
            "unnegotiated-repair-refused",
            {
                "features": self.peer.features,
                "status": "plan_repair_not_negotiated",
                "execution_counts": self.execution_counts(),
            },
        )
        self.close_origin()
        self.connect_origin()
        self.assertIn("plan_repair_v1", self.peer.features)
        if "plan_repair_evidence_v1" in self.peer.features:
            self.repair_prepare(plan_id, "plan_repair_evidence_required", legacy=True)
        first, _ = self.repair_prepare(plan_id)
        self.failed_summary(first["change"]["goal"], verify, failed_op)
        self.record("repair-proposal-before-restart", first)
        # The proposal is deliberately not an operation and is never recovered as consent.
        self.restart_coordinator(plan_id, "repair-proposal-restart")
        self.connect_origin()
        self.approval_without_execution(first, "proposal_stale")
        second, review_before = self.repair_prepare(plan_id)
        self.assertNotEqual(second["proposal_id"], first["proposal_id"])
        self.approval_without_execution(first, "proposal_stale")
        self.failed_summary(second["change"]["goal"], verify, failed_op)
        # Keep the same admitted origin connected: a newer shell attempt must fence
        # the proposal independently of ordinary lifecycle/report revision changes.
        operation_before = self.unaccepted_operation(verify["operation"])
        reports_before = operation_before["binding"]["reports"]
        failed_again, failed_again_op = self.validate("verify", verify, 2, "failed")
        self.assertEqual(failed_again_op["binding"]["reports"], reports_before)
        self.assertNotEqual(
            failed_again_op["binding"]["shell_validation"]["run_id"],
            failed_op["binding"]["shell_validation"]["run_id"],
        )
        review_after = self.reviewed(self.peer, self.context, plan_id)
        if "repair_failures" in review_before:
            [before_failure] = review_before["repair_failures"]
            [after_failure] = review_after["repair_failures"]
            self.assertEqual(before_failure["validation_attempt"], 1)
            self.assertEqual(after_failure["validation_attempt"], 2)
            self.assertEqual(before_failure["operation_id"], verify["operation"])
            self.assertEqual(after_failure["operation_id"], verify["operation"])
            self.assertEqual(review_before["evidence_digest"], review_after["evidence_digest"])
            self.assertNotEqual(review_before["repair_snapshot"], review_after["repair_snapshot"])
            self.assertNotEqual(before_failure["repair_digest"], after_failure["repair_digest"])
            self.repair_prepare(plan_id, "plan_repair_stale", repair_digest=before_failure["repair_digest"])
            self.record("same-state-attempt-fences-preparation", {
                "reviewed_attempt": before_failure,
                "latest_attempt": after_failure,
                "same_plan_digest": True,
                "zero_proposal_or_dispatch": True,
            })
        self.approval_without_execution(second, "plan_repair_stale")
        self.record(
            "same-state-attempt-fences-proposal",
            {
                "ordinary_report_revision": reports_before,
                "operation_state_before": operation_before["op"]["state"],
                "operation_state_after": failed_again_op["op"]["state"],
                "ordinary_plan_digest_before": review_before["evidence_digest"],
                "ordinary_plan_digest_after": review_after["evidence_digest"],
                "previous_attempt": failed_op["binding"]["shell_validation"],
                "current_attempt": failed_again_op["binding"]["shell_validation"],
                "old_approval_status": "plan_repair_stale",
            },
        )
        self.repair_prepare(plan_id, "plan_evidence_stale", digest="0" * 64)
        fresh, fresh_review = self.repair_prepare(plan_id)
        if "repair_failures" in fresh_review:
            [approved_failure] = fresh_review["repair_failures"]
            self.approved_repair_digest = approved_failure["repair_digest"]
        self.assertNotIn(
            fresh["proposal_id"], [first["proposal_id"], second["proposal_id"]]
        )
        self.failed_summary(fresh["change"]["goal"], verify, failed_again_op)
        failed_head = self.git(verify["worktree"], "rev-parse", "HEAD")
        original_expectation = (verify["worktree"] / "expected.txt").read_bytes()
        original_source = (verify["worktree"] / "fixture.c").read_bytes()
        original_binary = (verify["worktree"] / "fixture-build").read_bytes()
        counts = self.execution_counts()
        self.assertEqual(self.approve(self.peer, self.context, fresh), "handoff_sent")
        repair_handoff = self.peer.until("agent_handoff")["handoff"]
        self.failed_summary(repair_handoff["goal"], verify, failed_again_op)
        self.approved_repair_operation = repair_handoff["operation_id"]
        self.approved_repair_source = failed_again_op["binding"]["shell_validation"]
        self.approved_repair_source_operation = verify["operation"]
        self.approved_repair_source_task = failed_again_op["binding"]["created"]
        self.assertEqual(len(self.ops()), counts["operations"] + 1)
        self.assertEqual(len(self.requests()), counts["model_requests"])
        for node, count in counts["provider_starts"].items():
            self.assertEqual(
                len(
                    (self.nodes_started[node]["profile"] / "invocations")
                    .read_text()
                    .splitlines()
                ),
                count,
            )
        self.assertNotIn(
            repair_handoff["operation_id"],
            [verify["operation"], self.nodes_started["build"]["operation"]],
        )
        parent = self.view(self.peer, self.context, plan_id)
        self.assertEqual(parent["verify"]["operation_id"], verify["operation"])
        self.assertEqual(parent["close"]["state"], "blocked")
        self.record("standalone-repair-handoff", repair_handoff)
        repair = self.launch_node("repair", repair_handoff, repo, failed_head)
        trace = json.loads(
            (repair["profile"] / "invocations").read_text().splitlines()[0]
        )
        self.assertEqual(trace["initial_head"], failed_head)
        self.finish_provider(repair)
        repaired, repair_op = self.validate("repair", repair, 1, "passed")
        self.assertIsNone(repair_op["op"]["receipt"])
        inspection = self.workspace_command(
            {"InspectResult": {"id": repair["session"]}}
        )["Result"]["report"]
        self.assertTrue(inspection["validation_current"])
        changed = set(
            self.git(
                repair["worktree"], "diff", "--name-only", failed_head, "HEAD"
            ).splitlines()
        )
        self.assertEqual(changed, {"fixture.c", "fixture-build"})
        self.assertEqual(
            (repair["worktree"] / "expected.txt").read_bytes(), original_expectation
        )
        self.record("separate-repair-reviewed-result", inspection)
        self.act(
            repair["control"],
            {
                "MutateTask": {
                    "expected_sequence": repaired["sequence"],
                    "mutation": "Complete",
                }
            },
        )
        accepted_repair = self.wait_op(repair["operation"], "succeeded")
        self.assertTrue(accepted_repair["op"]["receipt"]["verified"])
        self.approved_repair_task = accepted_repair["binding"]["created"]
        self.assertEqual(self.git(verify["worktree"], "rev-parse", "HEAD"), failed_head)
        self.assertEqual(
            (verify["worktree"] / "expected.txt").read_bytes(), original_expectation
        )
        self.assertEqual(
            self.unaccepted_operation(verify["operation"])["binding"][
                "shell_validation"
            ],
            failed_again_op["binding"]["shell_validation"],
        )
        self.assertEqual(
            (verify["worktree"] / "fixture.c").read_bytes(), original_source
        )
        self.assertEqual(
            (verify["worktree"] / "fixture-build").read_bytes(), original_binary
        )
        self.reviewed_repair_commit = self.git(repair["worktree"], "rev-parse", "HEAD")
        parent = self.plan_nodes(plan_id)
        self.assertEqual(parent["verify"]["operation_id"], verify["operation"])
        self.assertEqual(parent["close"]["state"], "blocked")
        self.record(
            "repair-never-auto-applies-to-parent",
            {
                "parent_head": failed_head,
                "repair_head": self.git(repair["worktree"], "rev-parse", "HEAD"),
                "parent_operation": verify["operation"],
                "repair_operation": repair["operation"],
                "parent_shell_attempt": failed_again_op["binding"]["shell_validation"],
                "parent_dependency_state": parent["close"]["state"],
            },
        )
        return failed_again, failed_again_op

    def exercise_reviewed_cycle(self, *, application=False, refusal=False):
        self.prepared_handoffs = args.prepared_handoffs
        self.start_workspace()
        repo, base = self.prepare_repo()
        tasks = [
            {
                "id": "build",
                "role": "coding",
                "description": "Build and commit the private C fixture",
                "dependencies": [],
            },
            {
                "id": "verify",
                "role": "testing",
                "description": "Verify the explicitly reviewed Build commit",
                "dependencies": ["build"],
            },
            {
                "id": "close",
                "role": "review",
                "description": "Review both settled nodes; never auto-dispatched",
                "dependencies": ["verify"],
            },
        ]
        if self.prepared_handoffs:
            self.connect_origin()
            self.peer.send(dict(
                type="plan_create",
                context=self.context,
                plan_json=json.dumps(dict(schema_version=1, tasks=tasks)),
            ))
            result = self.peer.until("plan_result")
            self.assertEqual(result["status"], "plan_saved")
            self.assertEqual(self.execution_counts()["model_requests"], 0)
            plan_id = result["plan_id"]
            proposal = None
        else:
            self.peer, self.context, proposal, plan_id = self.prepare(
                responses=4 if args.verified_plan_report else 2, tasks=tasks
            )
        self.assertEqual(
            self.view(self.peer, self.context, plan_id)["verify"]["state"], "blocked"
        )
        h = self.select_and_approve("build", proposal, plan_id)
        self.assertTrue(h["goal"].startswith("Plan role: coding\n"))
        build = self.launch_node("build", h, repo, base)
        original = self.workspace_command({"InspectNative": {"id": build["session"]}})[
            "Native"
        ]["snapshot"]
        view = self.restart_coordinator(plan_id, "build-running")
        self.assertEqual(view["verify"]["state"], "blocked")
        same = self.workspace_command({"InspectNative": {"id": build["session"]}})[
            "Native"
        ]["snapshot"]
        self.assertEqual(
            (same["incarnation"], same["runtime_epoch"]),
            (original["incarnation"], original["runtime_epoch"]),
        )
        self.finish_provider(build)
        validated, _ = self.validate("build", build, 1, "passed")
        self.assertEqual(self.plan_nodes(plan_id)["verify"]["state"], "blocked")
        self.assertIsNone(self.wait_op(build["operation"], "running")["op"]["receipt"])
        inspection = self.workspace_command(
            {"InspectResult": {"id": build["session"]}}
        )["Result"]["report"]
        self.assertTrue(inspection["validation_current"])
        self.record("build-reviewed-result", inspection)
        self.act(
            build["control"],
            {
                "MutateTask": {
                    "expected_sequence": validated["sequence"],
                    "mutation": "Complete",
                }
            },
        )
        settled = self.wait_op(build["operation"], "succeeded")
        self.assertTrue(settled["op"]["receipt"]["verified"])
        self.assertEqual(settled["op"]["receipt"]["reference"], build["task"])
        self.record("build-settled", settled)
        view = self.plan_nodes(plan_id)
        self.assertEqual(view["build"]["state"], "completed")
        self.assertEqual(view["verify"]["state"], "ready")
        self.assertEqual(len(self.ops()), 1)
        reviewed_head = self.git(build["worktree"], "rev-parse", "HEAD")
        self.assertEqual(
            reviewed_head,
            json.loads((build["profile"] / "ready.json").read_text())["head"],
        )
        self.connect_origin()
        proposal = None if self.prepared_handoffs else self.another(
            self.peer, self.context, "explicit-verify-proposal"
        )
        h = self.select_and_approve("verify", proposal, plan_id)
        prefix = "Verified plan prerequisites\n"
        self.assertTrue(h["goal"].startswith(prefix))
        encoded, authored = h["goal"][len(prefix) :].split("\n\n", 1)
        predecessors = json.loads(encoded)
        expected = {
            "node_id": "build",
            "operation_id": build["operation"],
            "task_id": build["task"],
            "executor": settled["op"]["receipt"]["executor"],
            "report_revision": settled["binding"]["reports"],
        }
        self.assertEqual(predecessors, [expected])
        authored_task = "Plan role: testing\nPlan task: " + tasks[1]["description"]
        if self.prepared_handoffs:
            self.assertEqual(authored, authored_task)
        else:
            self.assertTrue(authored.startswith(authored_task + "\n\nReviewed proposal:\n"))
        self.assertNotIn("shell_validation", encoded)
        verify = self.launch_node("verify", h, repo, reviewed_head)
        trace = json.loads(
            (verify["profile"] / "invocations").read_text().splitlines()[0]
        )
        self.assertEqual(trace["initial_head"], reviewed_head)
        self.assertEqual(
            trace["initial_artifact_sha256"],
            hashlib.sha256(
                (build["worktree"] / "fixture-build").read_bytes()
            ).hexdigest(),
        )
        self.assertEqual(
            (verify["worktree"] / "expected.txt").read_bytes(),
            (build["worktree"] / "expected.txt").read_bytes(),
        )
        self.assertNotEqual(
            (verify["worktree"] / "fixture.c").read_bytes(),
            (build["worktree"] / "fixture.c").read_bytes(),
        )
        self.finish_provider(verify)
        failed, failed_op = self.validate("verify", verify, 1, "failed")
        self.assertNotEqual(failed["task"]["validation"]["exit_code"], 0)
        self.assertEqual(self.plan_nodes(plan_id)["close"]["state"], "blocked")
        self.assertIsNone(failed_op["op"]["receipt"])
        rejected = self.workspace_command(
            {
                "ControlNative": {
                    "control": verify["control"],
                    "operation": str(uuid.uuid4()),
                    "action": {
                        "MutateTask": {
                            "expected_sequence": failed["sequence"],
                            "mutation": "Complete",
                        }
                    },
                }
            },
            expect_error=True,
        )
        self.record("failed-verify-cannot-complete", {"error": rejected})
        view = self.restart_coordinator(plan_id, "verify-failed")
        self.assertEqual(view["close"]["state"], "blocked")
        retained = self.unaccepted_operation(verify["operation"])
        self.assertEqual(
            retained["binding"]["shell_validation"],
            failed_op["binding"]["shell_validation"],
        )
        self.assertEqual(verify["marker"].read_text().splitlines(), ["verify"])
        self.record("failed-attempt-retained-after-restart", retained)
        failed, failed_op = self.exercise_repair_proposals(
            plan_id, verify, failed_op, repo
        )
        if refusal:
            self.active_plan_id = plan_id
            self.exercise_pending_repair_boundary(verify)
            expected_dependency = (
                "ready"
                if getattr(self, "resolution_outcome", None) == "applied"
                else "blocked"
            )
            self.assertEqual(
                self.plan_nodes(plan_id)["close"]["state"], expected_dependency
            )
            PROOFS.append(self.proof)
            return
        if application:
            applied = self.apply_reviewed_repair(verify)
            self.assertEqual(self.plan_nodes(plan_id)["close"]["state"], "blocked")
            self.assertIsNone(
                self.unaccepted_operation(verify["operation"])["op"]["receipt"]
            )
            self.record(
                "explicit-workspace-repair-application",
                {
                    "operation": applied["operation"],
                    "review_digest": applied["digest"],
                    "applied_head": self.git(verify["worktree"], "rev-parse", "HEAD"),
                    "provider_restart": False,
                    "validation_repeated": False,
                },
            )
        else:
            # Explicit operator application of the separately reviewed implementation repair.
            # The repair handoff and its acceptance never changed this parent worktree.
            self.git(
                verify["worktree"],
                "-c",
                "user.name=Fixture reviewer",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "cherry-pick",
                self.reviewed_repair_commit,
            )
            self.record(
                "manual-verifier-correction",
                {
                    "manual_fixture_correction": True,
                    "operator_action": "explicit cherry-pick after separate repair review",
                    "accepted_repair_commit": self.reviewed_repair_commit,
                    "head": self.git(verify["worktree"], "rev-parse", "HEAD"),
                    "new_provider_start": False,
                },
            )
        passed, passed_op = self.validate("verify", verify, 3, "passed")
        self.assertEqual(
            verify["marker"].read_text().splitlines(), ["verify", "verify", "verify"]
        )
        self.assertNotEqual(
            passed_op["binding"]["shell_validation"]["run_id"],
            failed_op["binding"]["shell_validation"]["run_id"],
        )
        self.assertEqual(self.plan_nodes(plan_id)["close"]["state"], "blocked")
        self.connect_origin()
        if "plan_repair_evidence_v1" in self.peer.features:
            _, review = self.repair_prepare(plan_id, "plan_repair_stale",
                                            repair_digest=self.approved_repair_digest)
            self.assertEqual(review["repair_failures"], [])
        else:
            self.repair_prepare(plan_id, "plan_repair_unavailable")
        self.close_origin()
        self.act(
            verify["control"],
            {
                "MutateTask": {
                    "expected_sequence": passed["sequence"],
                    "mutation": "Complete",
                }
            },
        )
        self.wait_op(verify["operation"], "succeeded")
        view = self.plan_nodes(plan_id)
        self.assertEqual(view["verify"]["state"], "completed")
        self.assertEqual(view["close"]["state"], "ready")
        self.assertEqual(len(self.ops()), 3)
        provider_requests = 0 if self.prepared_handoffs else 2
        self.assertEqual(len(self.requests()), provider_requests)
        for row in self.nodes_started.values():
            self.assertEqual(
                len((row["profile"] / "invocations").read_text().splitlines()), 1
            )
        self.proof.update(
            passed=True,
            plan_id=plan_id,
            provider_requests=provider_requests,
            prepared_handoffs=self.prepared_handoffs,
            native_provider_starts=3,
            standalone_repair_operations=1,
            parent_failed_attempts_before_manual_correction=2,
            dispatched_nodes=2,
            undispatched_ready_sentinel="close",
            manual_correction=not application,
            explicit_workspace_repair_application=application,
            automatic_repair=False,
            build_head=reviewed_head,
        )
        if args.verified_plan_report:
            self.exercise_verified_plan_report(plan_id, verify, repo)
            if self.prepared_handoffs:
                self.assertEqual(self.requests(), [])
        PROOFS.append(self.proof)

    def test_parallel_approved_nodes_join_only_after_distinct_verified_results(self):
        self.prepared_handoffs = True
        self.start_workspace()
        repo, base = self.prepare_repo()
        (repo / "expected.txt").write_text("reviewed-build-fixture\n")
        self.git(repo, "add", "expected.txt")
        self.git(repo, "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
                 "-c", "commit.gpgsign=false", "commit", "--quiet", "-m", "Independent branch validation baseline")
        base = self.git(repo, "rev-parse", "HEAD")
        tasks = [
            dict(id="build", role="coding", description="Build the first independent artifact", dependencies=[]),
            dict(id="parallel", role="testing", description="Build and verify the independent sibling artifact", dependencies=[]),
            dict(id="join", role="review", description="Review both distinct accepted branch receipts before joining", dependencies=["build", "parallel"]),
        ]
        self.connect_origin()
        self.peer.send(dict(type="plan_create", context=self.context,
                            plan_json=json.dumps(dict(schema_version=1, tasks=tasks))))
        created = self.peer.until("plan_result")
        self.assertEqual(created["status"], "plan_saved")
        plan_id = created["plan_id"]
        initial = self.view(self.peer, self.context, plan_id)
        self.assertEqual({node: initial[node]["state"] for node in initial},
                         dict(build="ready", parallel="ready", join="blocked"))
        first_handoff = self.select_and_approve("build", None, plan_id)
        first = self.launch_node("build", first_handoff, repo, base)
        self.connect_origin()
        second_handoff = self.select_and_approve("parallel", None, plan_id)
        second = self.launch_node("parallel", second_handoff, repo, base)
        for field in ("task", "session", "operation", "worktree"):
            self.assertNotEqual(first[field], second[field], field)
        sessions = {}
        for name, row in (("build", first), ("parallel", second)):
            snapshot = self.workspace_command({"InspectNative": {"id": row["session"]}})["Native"]["snapshot"]
            self.assertTrue(snapshot["live"], "both independently approved providers must overlap")
            sessions[name] = (snapshot["incarnation"], snapshot["runtime_epoch"])
        self.assertEqual(len(self.ops()), 2)
        self.assertEqual(self.requests(), [])

        def checkpoint(label, expected):
            starts = {name: (row["profile"] / "invocations").read_bytes() for name, row in self.nodes_started.items()}
            self.close_origin()
            self.crash_coordinator()
            self.start()
            self.peer = None
            for name, state in expected.items():
                self.wait_op(self.nodes_started[name]["operation"], state)
            self.connect_origin()
            view = self.view(self.peer, self.context, plan_id)
            for name, identity in sessions.items():
                snapshot = self.workspace_command({"InspectNative": {"id": self.nodes_started[name]["session"]}})["Native"]["snapshot"]
                row = self.nodes_started[name]
                self.assertEqual(snapshot["id"], row["session"])
                self.assertEqual(snapshot["incarnation"], identity[0])
                self.assertEqual(snapshot["task"]["id"], row["task"])
                if expected[name] == "running":
                    self.assertTrue(snapshot["live"])
                    self.assertEqual(snapshot["runtime_epoch"], identity[1])
                else:
                    self.assertEqual(expected[name], "succeeded")
                    self.assertFalse(snapshot["live"])
                    self.assertIsNone(snapshot.get("runtime_epoch"))
                    self.assertEqual(snapshot["task"]["status"], "completed")
                    self.assertEqual(snapshot["task"]["validation"]["status"], "passed")
                    settled = self.wait_op(row["operation"], "succeeded")
                    self.assertEqual(settled["binding"]["created"], row["task"])
                    self.assertEqual(settled["op"]["receipt"]["reference"], row["task"])
                    self.assertTrue(settled["op"]["receipt"]["verified"])
            self.assertEqual(starts, {name: (row["profile"] / "invocations").read_bytes() for name, row in self.nodes_started.items()})
            self.assertEqual(self.requests(), [])
            self.record(label, dict(nodes=view, provider_starts_unchanged=True))
            return view

        recovered = checkpoint("fanout-restart-with-both-live", dict(build="running", parallel="running"))
        self.assertEqual(recovered["join"]["state"], "blocked")
        self.finish_provider(first)
        passed, _ = self.validate("build", first, 1, "passed")
        self.assertEqual(self.view(self.peer, self.context, plan_id)["join"]["state"], "blocked")
        self.act(first["control"], {"MutateTask": {"expected_sequence": passed["sequence"], "mutation": "Complete"}})
        accepted_first = self.wait_op(first["operation"], "succeeded")
        self.assertTrue(accepted_first["op"]["receipt"]["verified"])
        self.assertEqual(accepted_first["op"]["receipt"]["reference"], first["task"])
        self.assertEqual(self.view(self.peer, self.context, plan_id)["join"]["state"], "blocked")
        self.status(self.peer, second["operation"], first["task"], "completed", "passed")
        refused = self.peer.until("operation_error")
        self.assertEqual(refused["reason"], "handoff_task_mismatch")
        self.assertEqual(len(self.ops()), 2)
        self.assertEqual(self.wait_op(second["operation"], "running")["binding"]["created"], second["task"])
        self.record("fanout-sibling-proof-cannot-complete-other-branch", dict(
            refused=refused, operation_id=second["operation"], wrong_task=first["task"], actual_task=second["task"]))
        self.assertEqual(self.view(self.peer, self.context, plan_id)["join"]["state"], "blocked")
        review = self.reviewed(self.peer, self.context, plan_id)
        self.peer.send(dict(type="plan_prepare_node", request_id="blocked-join", context=self.context,
                            plan_id=plan_id, node_id="join", evidence_digest=review["evidence_digest"]))
        blocked = self.peer.until("plan_node_preparation_result", lambda row: row["request_id"] == "blocked-join")
        self.assertEqual(blocked["status"], "plan_node_not_ready")
        self.assertIsNone(blocked.get("prepared"))
        self.none_within(self.peer, "agent_handoff", seconds=0.1)
        recovered = checkpoint("fanout-restart-after-only-first-accepted", dict(build="succeeded", parallel="running"))
        self.assertEqual(recovered["build"]["state"], "completed")
        self.assertEqual(recovered["join"]["state"], "blocked")
        self.finish_provider(second)
        passed, _ = self.validate("parallel", second, 1, "passed")
        self.assertEqual(self.view(self.peer, self.context, plan_id)["join"]["state"], "blocked", "validation alone is not acceptance")
        self.act(second["control"], {"MutateTask": {"expected_sequence": passed["sequence"], "mutation": "Complete"}})
        accepted_second = self.wait_op(second["operation"], "succeeded")
        self.assertTrue(accepted_second["op"]["receipt"]["verified"])
        self.assertEqual(accepted_second["op"]["receipt"]["reference"], second["task"])
        self.assertNotEqual(accepted_first["op"]["receipt"]["reference"], accepted_second["op"]["receipt"]["reference"])
        review = self.reviewed(self.peer, self.context, plan_id)
        nodes = {node["node_id"]: node for node in review["nodes"]}
        self.assertEqual(nodes["join"]["state"], "ready")
        handoff = self.select_and_approve("join", None, plan_id)
        prefix = "Verified plan prerequisites\n"
        self.assertTrue(handoff["goal"].startswith(prefix))
        prerequisites, _ = json.JSONDecoder().raw_decode(handoff["goal"][len(prefix):])
        expected = [dict(node_id=name, operation_id=row["operation"], task_id=row["task"],
                         executor=accepted["op"]["receipt"]["executor"],
                         report_revision=accepted["binding"]["reports"])
                    for name, row, accepted in (("build", first, accepted_first),
                                                ("parallel", second, accepted_second))]
        self.assertEqual(prerequisites, expected)
        join = self.launch_node("join", handoff, repo, base)
        snapshot = self.workspace_command({"InspectNative": {"id": join["session"]}})["Native"]["snapshot"]
        sessions["join"] = (snapshot["incarnation"], snapshot["runtime_epoch"])
        self.wait_op(join["operation"], "running")
        self.connect_origin()
        self.finish_provider(join)
        passed, _ = self.validate("join", join, 1, "passed")
        self.act(join["control"], {"MutateTask": {"expected_sequence": passed["sequence"], "mutation": "Complete"}})
        self.wait_op(join["operation"], "succeeded")
        stable = self.execution_counts()
        completed = checkpoint("fanout-restart-after-all-accepted", dict(build="succeeded", parallel="succeeded", join="succeeded"))
        self.assertTrue(all(node["state"] == "completed" for node in completed.values()))
        self.assertEqual(len(self.ops()), 3)
        self.assertEqual(self.execution_counts(), stable)
        for row in self.nodes_started.values():
            self.assertEqual(len((row["profile"] / "invocations").read_text().splitlines()), 1)
            self.assertEqual(len(row["marker"].read_text().splitlines()), 1)
        self.proof.update(passed=True, plan_id=plan_id, parallel_plan_nodes=True, prepared_handoffs=True,
                          provider_requests=0, native_provider_starts=3, concurrent_root_nodes=2,
                          distinct_verified_prerequisites=prerequisites, native_validation_runs=3,
                          sibling_stale_receipt_rejected=True,
                          coordinator_restart_points=3, execution_counts=stable)
        PROOFS.append(self.proof)

    def test_reviewed_failure_repair_is_separate_and_attempt_fenced(self):
        self.exercise_reviewed_cycle(application=args.reviewed_repair_application)

    def test_retained_report_procedure_is_model_free_scoped_and_separately_approved(self):
        global args
        requested = args
        isolated = vars(requested).copy()
        isolated.update(release_retained_report=False, desktop_release_retained_report=False,
                        recover_retained_report=False, recover_plan_control=False)
        args = argparse.Namespace(**isolated)
        try:
            self.exercise_reviewed_cycle(application=True)
        finally:
            args = requested
        retained = json.loads((self.output / "retained-report-survives-retirement-and-restart.json").read_text())
        context = retained["catalogs"]["after-restart"]["context"]
        plan_id = self.proof["plan_id"]
        grant = json.loads((self.profile / "plans.json").read_text())["retained_reports"][plan_id]
        digest = grant["report_digest"]
        archive = self.profile / "plan-reports" / (hashlib.sha256(plan_id.encode()).hexdigest() + ".json")
        archived = archive.read_bytes()
        immutable = {name: (self.profile / name).read_bytes() for name in ("plans.json", "operations.json")}
        before = self.execution_counts()

        def entries():
            path = self.profile / "memory.sqlite"
            if not path.exists():
                return []
            with sqlite3.connect("file:" + str(path) + "?mode=ro", uri=True) as db:
                return db.execute("SELECT scope,key,value,revision,origin,kind,source_refs FROM entries ORDER BY id").fetchall()

        def review(host, scope, status="plan_report_procedure_reviewed", report_digest=digest):
            host.send(dict(type="plan_report_procedure_review", context=scope,
                           plan_id=plan_id, report_digest=report_digest))
            result = host.until("plan_result")
            self.assertEqual(result, dict(type="plan_result", plan_id=plan_id, status=status))
            if status != "plan_report_procedure_reviewed":
                self.none_within(host, "cognition_proposal", seconds=0.1)
                return None
            proposal = host.until("cognition_proposal")["proposal"]
            self.assertEqual(proposal["context"], scope)
            change = proposal["change"]
            self.assertEqual(change["kind"], "remember")
            self.assertEqual(change["scope"], dict(kind="project", id=context["project_id"]))
            self.assertEqual(change["memory_kind"], "procedure")
            self.assertEqual(change["source_refs"], ["retained-plan-report:" + digest])
            self.assertLessEqual(len(change["value"].encode()), 1024)
            self.assertIn("workflow", change["value"].lower())
            self.assertNotIn("validation_operation_id", change["value"])
            self.assertNotIn("provider", change["value"].lower())
            self.assertEqual(self.execution_counts(), before)
            return proposal

        def approve(host, proposal, expected, supplied_digest=None):
            host.send(dict(type="cognition_proposal_approve", context=proposal["context"],
                           proposal_id=proposal["proposal_id"], digest=supplied_digest or proposal["digest"]))
            reply = host.until("cognition_proposal_result", lambda row: row["proposal_id"] == proposal["proposal_id"])
            self.assertEqual(reply["status"], expected, reply)
            self.assertEqual(self.execution_counts(), before)

        def unlock_desktop(host, scope):
            desktop = cognition.history_contracts.DesktopPeer(self.path, "retained-procedure-desktop")
            self.peers.append(desktop)
            desktop.lock(False)
            deadline = time.monotonic() + 3
            while host.history(scope, "context")["status"] != "ok":
                self.assertLess(time.monotonic(), deadline, "report procedure desktop never became unlocked")
                time.sleep(0.01)

        old_features = list(delegation.FULL) + ["memory_management_metadata_v1", "retained_plan_reports_v1"]
        features = old_features + ["plan_report_release_v1", "plan_report_procedure_v1"]
        self.crash_coordinator()
        self.start()
        self.peer = None
        legacy = self.host(context["host_id"], old_features)
        self.observe_report_context(legacy, context)
        review(legacy, context, "plan_report_procedure_not_negotiated")
        self.disconnect_host(legacy)
        reader = self.host(context["host_id"], features)
        self.observe_report_context(reader, context)
        unlock_desktop(reader, context)
        self.assertEqual(entries(), [])
        review(reader, dict(context, pane_id="wrong-pane"), "stale_context")
        review(reader, context, "plan_report_not_visible", "0" * 64)
        foreign = self.host("procedure-other-project", features)
        foreign_context = foreign.context(project="other-project")
        review(foreign, foreign_context, "plan_report_not_visible")
        stale = review(reader, context)
        proposal = review(reader, context)
        self.assertEqual(entries(), [], "review must not save or invoke a model")
        self.assertEqual(immutable, {name: (self.profile / name).read_bytes() for name in immutable})
        approve(reader, proposal, "proposal_stale", "0" * 64)
        self.assertEqual(entries(), [])
        approve(reader, proposal, "remembered")
        saved = entries()
        self.assertEqual(len(saved), 1)
        scope, key, value, revision, origin, kind, refs = saved[0]
        self.assertEqual((scope, key, value, revision, origin, kind),
                         ("project:" + context["project_id"], "procedure-" + digest,
                          proposal["change"]["value"], 1, "user", "procedure"))
        self.assertEqual(json.loads(refs), ["retained-plan-report:" + digest])
        approve(reader, proposal, "proposal_stale")
        self.assertEqual(entries(), saved)
        operator = OperatorPeer(self.path)
        self.addCleanup(operator.close)
        operator.send(dict(type="plan_report_release_preview", context=context, plan_id=plan_id))
        release = operator.until("plan_report_release_review")
        operator.send(dict(type="plan_report_release", context=context, plan_id=plan_id,
                           release_digest=release["release_digest"]))
        self.assertEqual(operator.until("plan_result")["status"], "plan_report_access_released")
        approve(reader, stale, "plan_report_procedure_stale")
        self.assertEqual(entries(), saved)
        self.assertEqual(archive.read_bytes(), archived)
        self.assertEqual((self.profile / "operations.json").read_bytes(), immutable["operations.json"])
        operator.close()
        self.crash_coordinator()
        self.start()
        self.peer = None
        viewer = self.host("procedure-other-terminal", features)
        viewer_context = viewer.context(project=context["project_id"])
        unlock_desktop(viewer, viewer_context)
        memory_scope = dict(kind="project", id=context["project_id"])
        viewer.send(dict(type="memory_use", context=viewer_context, scopes=[memory_scope]))
        self.assertEqual(viewer.until("memory_result")["status"], "retrieval_scopes_updated")
        viewer.send(dict(type="memory_list", context=viewer_context, scope=memory_scope, query="", before_id=None))
        listed = viewer.until("memory_list_with_metadata")
        self.assertEqual(len(listed["entries"]), 1)
        row = listed["entries"][0]
        self.assertEqual(row["entry"]["value"], value)
        self.assertEqual(row["metadata"]["kind"], "procedure")
        self.assertEqual(row["metadata"]["source_refs"], ["retained-plan-report:" + digest])
        denied = self.host("procedure-foreign-terminal", features)
        denied_context = denied.context(project="other-project")
        denied.send(dict(type="memory_list", context=denied_context, scope=memory_scope, query="", before_id=None))
        self.assertEqual(denied.until("memory_result")["status"], "memory_scope_denied")
        viewer.send(dict(type="memory_use", context=viewer_context, scopes=[]))
        self.assertEqual(viewer.until("memory_result")["status"], "retrieval_scopes_updated")
        self.assertEqual(entries(), saved)
        self.assertEqual(self.execution_counts(), before)
        self.record("retained-report-procedure-model-free-reviewed-and-revocable", dict(
            context=context, plan_id=plan_id, report_digest=digest, proposal=proposal,
            saved_memory=dict(scope=scope, key=key, value=value, revision=revision, origin=origin,
                              kind=kind, source_refs=json.loads(refs)),
            listing_after_restart=listed, stale_after_source_release=True,
            execution_counts=before, model_calls_for_review_and_approval=0))
        self.proof.update(retained_report_procedure=True, procedure_memory_entries=1,
                          procedure_model_calls=0, procedure_restart_other_host=True)

    def test_retained_report_dialogue_is_grounded_and_revocable(self):
        global args
        requested = args
        isolated = vars(requested).copy()
        isolated.update(release_retained_report=False, desktop_release_retained_report=False,
                        recover_retained_report=False, recover_plan_control=False)
        args = argparse.Namespace(**isolated)
        try:
            self.exercise_reviewed_cycle(application=True)
        finally:
            args = requested

        retained = json.loads((self.output / "retained-report-survives-retirement-and-restart.json").read_text())
        context = retained["catalogs"]["after-restart"]["context"]
        plan_id = self.proof["plan_id"]
        report = json.loads((self.output / "verified-report-survives-retirement.json").read_text())["report"]
        grant = json.loads((self.profile / "plans.json").read_text())["retained_reports"][plan_id]
        report_digest = grant["report_digest"]
        ordered_context = {name: context[name] for name in
                           ("host_id", "pane_id", "task_id", "project_id", "revision")}
        snapshot = ["retained-plan-report-detail-v1", ordered_context, plan_id, report_digest,
                    grant["control_revision"], grant.get("access_revision", 0)]
        snapshot_digest = hashlib.sha256(json.dumps(snapshot, ensure_ascii=False,
                                                   separators=(",", ":")).encode()).hexdigest()
        citation = "retained-plan-report:" + snapshot_digest
        validations = [node["shell_validation"] for node in report["nodes"] if node.get("shell_validation")]
        applications = report.get("applications", [])
        expected_detail = {
            "kind": "report", "plan_id": plan_id, "report_digest": report_digest,
            "schema_version": report["schema_version"], "accepted_nodes": len(report["nodes"]),
            "verified_shell_validations": len(validations),
            "last_shell_validation_completed_at_ms": max(proof["completed_at_ms"] for proof in validations),
            "reviewed_repairs": len(report.get("repairs", [])),
            "workspace_applied_repairs": sum(row["confirmation"] == "workspace_applied" for row in applications),
            "reconciled_postimage_repairs": sum(row["confirmation"] != "workspace_applied" for row in applications),
        }
        expected_output = {"evidence_id": citation, "untrusted_retained_plan_report": expected_detail}
        before = self.execution_counts()
        native_operations = self.ops()
        archived = self.profile / "plan-reports" / (hashlib.sha256(plan_id.encode()).hexdigest() + ".json")
        archived_bytes = archived.read_bytes()
        self.assertEqual(hashlib.sha256(archived_bytes).hexdigest(), report_digest)

        def answer(refs):
            return tool_contracts.final(mode="reply", utterance="Verified archived report summary.",
                                        evidence_refs=refs, explanation="Use only the current report evidence.")

        responses = []
        queries = [(plan_id, [citation]), (None, [citation]),
                   (plan_id, [citation]), (plan_id, [citation]), (None, []),
                   (plan_id, [citation]), (plan_id, [citation]), (None, [])]
        for index, (selected, refs) in enumerate(queries):
            responses.append({"status": 200, "body": tool_contracts.call(
                "get_retained_plan_report", {"plan_id": selected, "cursor": None}, "archived-report-" + str(index))})
            responses.append({"status": 200, "body": answer(refs), **({"delay_ms": 3000} if index == 5 else {})})
        self.provider(responses, tools=True, max_requests_per_session=32, daily_budget_usd=5)
        self.peer = None
        reader = self.host(context["host_id"], list(delegation.FULL) +
                           ["conversation_context_v1", "retained_plan_reports_v1"])
        self.observe_report_context(reader, context)
        desktop = cognition.history_contracts.DesktopPeer(self.path, "retained-report-dialogue-desktop")
        self.peers.append(desktop)
        desktop.lock(False)
        deadline = time.monotonic() + 3
        while reader.history(context, "context")["status"] != "ok":
            self.assertLess(time.monotonic(), deadline, "report dialogue desktop never became unlocked")
            time.sleep(0.01)
        request_offset = len(self.requests())
        observed = []

        def output_after(offset):
            sent = self.requests()[offset:]
            self.assertEqual(len(sent), 2)
            outputs = [item for item in sent[1]["input"] if item.get("type") == "function_call_output"]
            self.assertEqual(len(outputs), 1)
            value = json.loads(outputs[0]["output"])
            self.assertLessEqual(len(outputs[0]["output"].encode()), 4096)
            observed.append(value)
            return value

        def ask_report(host, scope, turn, expected_status):
            offset = len(self.requests())
            result = self.ask(host, scope, turn, "Summarize the verified archived plan report.")
            self.assertEqual(result["status"], expected_status, result)
            if expected_status != "generated":
                self.assertIsNone(result["reply"])
            return result, output_after(offset)

        generated, first = ask_report(reader, context, "retained-report-cited", "generated")
        self.assertEqual(first, expected_output)
        self.assertIn("get_retained_plan_report", generated["reply"])
        self.assertIn(citation, generated["reply"])
        inferred_offset = len(self.requests())
        _, inferred = ask_report(reader, context, "retained-report-inferred", "generated")
        self.assertEqual(inferred, expected_output)
        fresh_request = json.dumps(self.requests()[inferred_offset])
        for private in (citation, "Verified archived report summary.",
                        "ENCRYPTED-archived-report-0", "function_call_output"):
            self.assertNotIn(private, fresh_request)
        wrong_pane = dict(context, pane_id=context["pane_id"] + "-wrong")
        self.observe_report_context(reader, wrong_pane)
        _, hidden = ask_report(reader, wrong_pane, "retained-report-wrong-pane", "decision_rejected_forged_evidence")
        self.assertEqual(hidden, {"error": "plan_report_not_visible"})
        self.observe_report_context(reader, context)
        foreign_context = dict(context, host_id=context["host_id"] + "-foreign", task_id=None)
        foreign = self.retained_report_host(foreign_context)
        _, hidden = ask_report(foreign, foreign_context, "retained-report-wrong-host", "decision_rejected_forged_evidence")
        self.assertEqual(hidden, {"error": "plan_report_not_visible"})
        _, empty = ask_report(foreign, foreign_context, "retained-report-foreign-catalog", "generated")
        self.assertRegex(empty["evidence_id"], r"^retained-plan-report:[0-9a-f]{64}$")
        self.assertEqual(empty["untrusted_retained_plan_report"],
                         {"kind": "catalog", "total": 0, "reports": [], "next_cursor": None})

        late_offset = len(self.requests())
        reader.send({"type": "dialogue_start", "turn_id": "retained-report-late-release", "context": context,
                     "text": "Review the archived report before completing this answer.", "approved_selection": None})
        generating = reader.until("dialogue", lambda row: row["turn_id"] == "retained-report-late-release")
        self.assertEqual(generating["status"], "generating")
        deadline = time.monotonic() + 3
        while len(self.requests()) < late_offset + 2:
            self.assertLess(time.monotonic(), deadline, "retained report tool output never reached the final provider request")
            time.sleep(0.01)
        self.assertEqual(output_after(late_offset), expected_output)
        preview = self.plan_cli("--plan-report-release", plan_id, context=context)
        self.assertEqual(preview.returncode, 0, preview.stderr)
        release = json.loads(preview.stdout)
        self.assertEqual(release["report_digest"], report_digest)
        committed = self.plan_cli("--plan-report-release", plan_id, context=context, digest=release["release_digest"])
        self.assertEqual(committed.returncode, 0, committed.stderr)
        late = reader.until("dialogue", lambda row: row["turn_id"] == "retained-report-late-release", timeout=8)
        self.assertEqual(late["status"], "decision_rejected_stale_evidence")
        self.assertIsNone(late["reply"])
        _, hidden = ask_report(reader, context, "retained-report-after-release", "decision_rejected_forged_evidence")
        self.assertEqual(hidden, {"error": "plan_report_not_visible"})
        _, empty = ask_report(reader, context, "retained-report-released-catalog", "generated")
        self.assertEqual(empty["untrusted_retained_plan_report"],
                         {"kind": "catalog", "total": 0, "reports": [], "next_cursor": None})

        after = self.execution_counts()
        self.assertEqual(after["provider_starts"], before["provider_starts"])
        self.assertEqual(after["validation_runs"], before["validation_runs"])
        self.assertEqual(len(self.requests()) - request_offset, len(responses))
        operations = self.ops()
        tool_operations = [record["op"] for record in operations if record["op"]["tool"] == "get_retained_plan_report"]
        self.assertEqual(len(tool_operations), len(queries))
        self.assertTrue(all(operation["state"] in ("succeeded", "failed") for operation in tool_operations))
        self.assertEqual([record for record in operations if record["op"]["tool"] != "get_retained_plan_report"],
                         native_operations)
        self.assertEqual(archived.read_bytes(), archived_bytes)
        source_read = self.plan_cli("--plan-report-read", plan_id)
        self.assertEqual(source_read.returncode, 0, source_read.stderr)
        self.assertEqual(source_read.stdout.rstrip("\n").encode(), archived_bytes)
        self.none_within(reader, "agent_handoff", seconds=0.1)
        self.record("retained-report-dialogue-citation-and-revocation", {
            "plan_id": plan_id, "context": context, "report_digest": report_digest,
            "evidence_id": citation, "tool_outputs": observed, "late_release": late,
            "citation_displayed_and_withheld_from_follow_up_context": True,
            "same_project_wrong_pane_and_host_denied": True,
            "read_tool_operations": len(tool_operations), "synthetic_provider_requests": len(responses),
            "native_executions_and_validations_unchanged": True,
            "native_counts_before": before, "counts_after": after,
            "original_sealer_archive_bytes_unchanged": True,
        })
        self.proof.update(retained_report_dialogue=True, native_cycle_provider_requests=self.proof["provider_requests"],
                          provider_requests=len(self.requests()), read_only_tool_operations=len(tool_operations))

    def test_recovered_controller_runs_only_next_native_node(self):
        self.start_workspace()
        repo, base = self.prepare_repo()
        receiver_name = "recovered-window-" + uuid.uuid4().hex
        receiver_task = "recovered-build-" + uuid.uuid4().hex
        receiver_offer = cognition.envelope(dict(
            mode="offer_help", utterance="Review the recovered plan's next task.", gesture=None,
            attention_ref="task:" + receiver_task,
            evidence_refs=["evt:task:" + receiver_task + ":3:failed"],
            proposal=dict(kind="offer_agent_task", target_ref="task:" + receiver_task,
                          summary="Verify the accepted build from the recovered plan"),
            memory_candidates=[], explanation="The current admitted task has a verified failure receipt."))
        self.provider([dict(status=200, body=delegation.offer()), dict(status=200, body=receiver_offer)])
        features = list(delegation.FULL) + ["plan_recovery_v1"]
        self.peer = self.host("plan-host", features)
        self.context = self.peer.context("build", "alpha")
        original_context = dict(self.context)
        self.peer.task("build", 3, "failed")
        proposal = self.another(self.peer, self.context, "recovery-build-proposal")
        graph = dict(schema_version=1, tasks=[
            dict(id="build", role="coding", description="Build and commit the private C fixture", dependencies=[]),
            dict(id="verify", role="testing", description="Verify only the accepted Build commit", dependencies=["build"]),
        ])
        self.peer.send(dict(type="plan_create", context=self.context, plan_json=json.dumps(graph)))
        saved = self.peer.until("plan_result")
        self.assertEqual(saved["status"], "plan_saved")
        plan_id = saved["plan_id"]
        handoff = self.select_and_approve("build", proposal, plan_id)
        build = self.launch_node("build", handoff, repo, base)
        self.finish_provider(build)
        validated, _ = self.validate("build", build, 1, "passed")
        self.act(build["control"], {"MutateTask": {
            "expected_sequence": validated["sequence"], "mutation": "Complete"}})
        original_operation = self.wait_op(build["operation"], "succeeded")
        self.assertTrue(original_operation["op"]["receipt"]["verified"])
        self.peer = self.host("plan-host", features)
        self.context = self.peer.context("build", "alpha")
        reviewed = self.reviewed(self.peer, self.context, plan_id)
        request_id = "native-recovery-export-" + uuid.uuid4().hex
        self.peer.send(dict(type="plan_recovery_export", request_id=request_id,
                            context=self.context, plan_id=plan_id,
                            evidence_digest=reviewed["evidence_digest"]))
        offer = self.peer.until("plan_recovery_offer", lambda reply: reply["request_id"] == request_id)
        self.assertEqual((offer["context"], offer["plan_id"]), (self.context, plan_id))
        self.assertRegex(offer["code"], "^[0-9a-f]{32}$")
        self.assertNotIn(offer["code"].encode(), (self.profile / "plans.json").read_bytes())
        shadow = self.host("recovery-shadow-" + uuid.uuid4().hex, features)
        shadow_context = shadow.context(project="alpha", pane="recovery-pane")

        def claim(host, context):
            request_id = "native-recovery-claim-" + uuid.uuid4().hex
            host.send(dict(type="plan_recovery_claim", request_id=request_id, context=context, code=offer["code"]))
            reply = host.until("plan_recovery_result", lambda result: result["request_id"] == request_id)
            self.assertEqual((reply["context"], reply["action"]), (context, "claim"))
            return reply

        blocked = claim(shadow, shadow_context)
        self.assertEqual(blocked["status"], "plan_recovery_owner_connected")
        stable = self.execution_counts()
        original_provider = (build["profile"] / "invocations").read_bytes()
        self.close_origin()
        self.crash_coordinator()
        # The debug transport starts its reply index at zero with each daemon.
        # Its next explicit question belongs to the newly observed receiver task.
        (self.profile / "provider-fixture-responses.json").write_text(
            json.dumps([dict(status=200, body=receiver_offer)]))
        self.start()
        self.peer = self.host(receiver_name, features)
        self.context = self.peer.context(receiver_task, "alpha", pane="recovered-pane")
        self.assertNotEqual(self.context["host_id"], original_context["host_id"])
        recovered = claim(self.peer, self.context)
        self.assertEqual((recovered["status"], recovered["plan_id"]), ("plan_recovered", plan_id))
        repeated = claim(self.peer, self.context)
        self.assertEqual(repeated["status"], "plan_recovery_unavailable")
        self.assertIsNone(repeated["plan_id"])
        stored = json.loads((self.profile / "plans.json").read_text())["plans"][plan_id]
        self.assertEqual(stored["origin"], original_context)
        self.assertEqual(stored["control"], self.context)
        self.assertEqual(stored["bindings"]["build"]["context"], original_context)
        self.assertEqual(self.execution_counts(), stable)
        self.assertEqual((build["profile"] / "invocations").read_bytes(), original_provider)
        self.assertEqual(self.wait_op(build["operation"], "succeeded"), original_operation)
        view = self.view(self.peer, self.context, plan_id)
        self.assertEqual(view["build"]["state"], "completed")
        self.assertEqual(view["verify"]["state"], "ready")
        self.peer.task(receiver_task, 3, "failed")
        proposal = self.another(self.peer, self.context, "recovered-native-verify-proposal")
        handoff = self.select_and_approve("verify", proposal, plan_id)
        self.assertEqual(json.loads(handoff["goal"].split("\n", 2)[1])[0]["operation_id"], build["operation"])
        accepted_head = self.git(build["worktree"], "rev-parse", "HEAD")
        verify = self.launch_node("verify", handoff, repo, accepted_head)
        self.assertNotEqual(verify["operation"], build["operation"])
        trace = json.loads((verify["profile"] / "invocations").read_text().splitlines()[0])
        self.assertEqual(trace["initial_head"], accepted_head)
        self.assertEqual(trace["initial_artifact_sha256"], hashlib.sha256((build["worktree"] / "fixture-build").read_bytes()).hexdigest())
        self.finish_provider(verify)
        self.validate("verify", verify, 1, "failed")
        (verify["worktree"] / "fixture.c").write_bytes((build["worktree"] / "fixture.c").read_bytes())
        subprocess.run(["/usr/bin/cc", "fixture.c", "-o", "fixture-build"], cwd=verify["worktree"], check=True)
        self.git(verify["worktree"], "add", "fixture.c", "fixture-build")
        self.git(verify["worktree"], "-c", "user.name=Fixture reviewer", "-c", "user.email=fixture@example.invalid",
                 "-c", "commit.gpgsign=false", "commit", "--quiet", "-m", "Explicit recovered Verify correction")
        passed, _ = self.validate("verify", verify, 2, "passed")
        self.act(verify["control"], {"MutateTask": {
            "expected_sequence": passed["sequence"], "mutation": "Complete"}})
        self.wait_op(verify["operation"], "succeeded")
        self.peer = self.host(receiver_name, features)
        self.context = self.peer.context(receiver_task, "alpha", pane="recovered-pane")
        final = self.view(self.peer, self.context, plan_id)
        self.assertTrue(all(node["state"] == "completed" for node in final.values()))
        self.assertEqual(len(self.ops()), 2)
        self.assertEqual(len(self.requests()), 2)
        self.assertEqual((build["profile"] / "invocations").read_bytes(), original_provider)
        self.assertEqual(self.wait_op(build["operation"], "succeeded"), original_operation)
        for row in self.nodes_started.values():
            self.assertEqual(len((row["profile"] / "invocations").read_text().splitlines()), 1)
        self.record("native-plan-recovery-preserves-original-and-runs-successor", {
            "original_context": original_context, "recovered_context": self.context,
            "code_sha256": hashlib.sha256(offer["code"].encode()).hexdigest(),
            "source_connected_rejection": blocked, "recovered": recovered, "one_use_rejection": repeated,
            "original_operation": build["operation"], "successor_operation": verify["operation"],
            "original_provider_not_restarted": True, "original_proof_unchanged": True,
            "execution_counts": self.execution_counts(),
        })

    def test_repair_git_refusal_survives_host_restart(self):
        self.exercise_reviewed_cycle(refusal=True)

    def test_legacy_explicit_operator_application_stays_available(self):
        self.exercise_reviewed_cycle(application=False)

    def test_repair_resolution_confirms_untouched_state(self):
        self.resolution_outcome = "not_applied"
        self.exercise_reviewed_cycle(refusal=True)

    def test_repair_resolution_observes_synthesized_applied_checkpoint(self):
        self.resolution_outcome = "applied"
        self.exercise_reviewed_cycle(refusal=True)


def main():
    global args
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("daemon", "workspace", "jsh"):
        parser.add_argument("--" + name, type=Path, required=True)
        parser.add_argument("--" + name + "-sha256", required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument(
        "--prepared-handoffs",
        action="store_true",
        help="Run the reviewed cycle from taskless plan-node previews",
    )
    parser.add_argument(
        "--reviewed-repair-application",
        action="store_true",
        help="Replace explicit operator cherry-pick with the reviewed Workspace operation",
    )
    parser.add_argument(
        "--reviewed-repair-evidence",
        action="store_true",
        help="Prepare only the authenticated failure reviewed by the exact host",
    )
    parser.add_argument(
        "--repair-git-refusal",
        action="store_true",
        help="Also test pending repair receipt after owned Git-index refusal and host restart",
    )
    parser.add_argument(
        "--repair-resolution",
        action="store_true",
        help="Also explicitly resolve an untouched pending repair after fresh owner-bound review",
    )
    parser.add_argument(
        "--repair-resolution-applied",
        action="store_true",
        help="Also reconcile an explicitly synthesized verified Git postimage without replay",
    )
    parser.add_argument(
        "--include-legacy-route",
        action="store_true",
        help="Also exercise the old explicit operator application route in a multi-path run",
    )
    parser.add_argument(
        "--verified-plan-report",
        action="store_true",
        help="Run a real reviewed/validated Close node and seal/read its durable official report",
    )
    parser.add_argument(
        "--transferred-plan-report",
        action="store_true",
        help="Verify borrowed report access and stale pagination after explicit transfers",
    )
    parser.add_argument("--retain-transferred-report", action="store_true",
                        help="Explicitly retain final transferred controller archive scope at retirement")
    parser.add_argument("--desktop-report-retention", action="store_true",
                        help="Seal and explicitly retain reports through admitted desktop host requests")
    parser.add_argument("--release-retained-report", action="store_true",
                        help="Explicitly release retained access and verify scoped reads end across restart")
    parser.add_argument("--desktop-release-retained-report", action="store_true",
                        help="Release retained access through the admitted desktop host confirmation")
    parser.add_argument("--recover-plan-control", action="store_true",
                        help="Also recover a durable plan to a new host and run only its ready native successor")
    parser.add_argument("--recover-retained-report", action="store_true",
                        help="Recover the retired report grant to a new host after the former host disconnects")
    parser.add_argument("--retained-report-dialogue", action="store_true",
                        help="Cite one real retired report through the read-only conversation tool and revoke it mid-answer")
    parser.add_argument("--retained-report-procedure", action="store_true",
                        help="Review and explicitly save a project Procedure from a genuine retained verified report without a model")
    parser.add_argument("--parallel-plan-nodes", action="store_true",
                        help="Run two genuinely concurrent approved Workspace roots and a join fenced by both verified results")
    args = parser.parse_args()
    if args.parallel_plan_nodes and not args.prepared_handoffs:
        parser.error("--parallel-plan-nodes requires --prepared-handoffs")
    if args.retained_report_procedure and not (args.desktop_report_retention and args.transferred_plan_report):
        parser.error("--retained-report-procedure requires --desktop-report-retention and --transferred-plan-report")
    if args.retained_report_dialogue and not (args.desktop_report_retention and args.transferred_plan_report):
        parser.error("--retained-report-dialogue requires --desktop-report-retention and --transferred-plan-report")
    if args.recover_retained_report and not args.retain_transferred_report:
        parser.error("--recover-retained-report requires --retain-transferred-report")
    if args.recover_retained_report and args.release_retained_report:
        parser.error("--recover-retained-report is incompatible with --release-retained-report")
    if args.desktop_release_retained_report and not (args.release_retained_report and args.desktop_report_retention):
        parser.error("--desktop-release-retained-report requires --release-retained-report and --desktop-report-retention")
    if args.release_retained_report and not args.retain_transferred_report:
        parser.error("--release-retained-report requires --retain-transferred-report")
    if args.desktop_report_retention and not args.retain_transferred_report:
        parser.error("--desktop-report-retention requires --retain-transferred-report")
    if args.retain_transferred_report and not args.transferred_plan_report:
        parser.error("--retain-transferred-report requires --transferred-plan-report")
    if args.transferred_plan_report and not (args.verified_plan_report and args.reviewed_repair_application):
        parser.error("--transferred-plan-report requires --verified-plan-report and --reviewed-repair-application")
    if os.environ.get("XDG_SESSION_ID") != ipc.SESSION:
        parser.error(f"launch with XDG_SESSION_ID={ipc.SESSION}")
    for name in ("daemon", "workspace", "jsh"):
        path = getattr(args, name).resolve(strict=True)
        if hashlib.sha256(path.read_bytes()).hexdigest() != getattr(
            args, name + "_sha256"
        ):
            parser.error(f"{name} SHA-256 differs from the expected binary")
        setattr(args, name, path)
    if args.jsh.name != "jsh":
        parser.error("Core validates a source shell named jsh")
    args.output.mkdir(mode=0o700, parents=True, exist_ok=False)
    ipc.BINARY = args.daemon
    recovery.WORKSPACE_BINARY = args.workspace
    recovery.APPLICATION = "fixture"
    procedure_only = args.retained_report_procedure and not args.retained_report_dialogue
    dialogue_only = args.retained_report_dialogue and not (args.release_retained_report or args.recover_retained_report)
    suite = unittest.TestSuite([ReviewedCycle(
        "test_parallel_approved_nodes_join_only_after_distinct_verified_results" if args.parallel_plan_nodes
        else "test_retained_report_procedure_is_model_free_scoped_and_separately_approved" if procedure_only
        else "test_retained_report_dialogue_is_grounded_and_revocable" if dialogue_only
        else "test_reviewed_failure_repair_is_separate_and_attempt_fenced"
    )])
    if args.retained_report_procedure and not procedure_only:
        suite.addTest(ReviewedCycle("test_retained_report_procedure_is_model_free_scoped_and_separately_approved"))
    if args.retained_report_dialogue and not dialogue_only:
        suite.addTest(ReviewedCycle("test_retained_report_dialogue_is_grounded_and_revocable"))
    if args.repair_git_refusal:
        suite.addTest(ReviewedCycle("test_repair_git_refusal_survives_host_restart"))
    if args.repair_resolution:
        suite.addTest(ReviewedCycle("test_repair_resolution_confirms_untouched_state"))
    if args.repair_resolution_applied:
        suite.addTest(
            ReviewedCycle(
                "test_repair_resolution_observes_synthesized_applied_checkpoint"
            )
        )
    if args.include_legacy_route:
        suite.addTest(
            ReviewedCycle("test_legacy_explicit_operator_application_stays_available")
        )
    if args.recover_plan_control:
        suite.addTest(ReviewedCycle("test_recovered_controller_runs_only_next_native_node"))
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    report = {
        "passed": result.wasSuccessful(),
        "tests": result.testsRun,
        "scope": __doc__,
        "modes": {
            "prepared_handoffs": args.prepared_handoffs,
            "reviewed_repair_application": args.reviewed_repair_application,
            "reviewed_repair_evidence": args.reviewed_repair_evidence,
            "repair_git_refusal": args.repair_git_refusal,
            "repair_resolution": args.repair_resolution,
            "repair_resolution_applied": args.repair_resolution_applied,
            "include_legacy_route": args.include_legacy_route,
            "verified_plan_report": args.verified_plan_report,
            "desktop_report_retention": args.desktop_report_retention,
            "release_retained_report": args.release_retained_report,
            "desktop_release_retained_report": args.desktop_release_retained_report,
            "recover_plan_control": args.recover_plan_control,
            "recover_retained_report": args.recover_retained_report,
            "retained_report_dialogue": args.retained_report_dialogue,
            "retained_report_procedure": args.retained_report_procedure,
            "parallel_plan_nodes": args.parallel_plan_nodes,
        },
        "real_provider_requests": False,
        "synthetic_coordinator_provider": (
            not args.prepared_handoffs or args.retained_report_dialogue or args.recover_plan_control
        ),
        "gui_processes": False,
        "inputs": {
            name: {
                "path": str(getattr(args, name)),
                "sha256": getattr(args, name + "_sha256"),
            }
            for name in ["daemon", "workspace", "jsh"]
        },
        "fixture_sha256": hashlib.sha256(Path(__file__).read_bytes()).hexdigest(),
        "helpers_sha256": {
            name: hashlib.sha256(
                Path(__file__).with_name(name).read_bytes()
            ).hexdigest()
            for name in [
                "handoff_workspace_recovery.py",
                "plan_selection_contracts.py",
                "plan_runtime_contracts.py",
                "delegation_contracts.py",
                "cognition_contracts.py",
                "ipc_contracts.py",
                "tool_contracts.py",
            ]
        },
        "proofs": PROOFS,
        "failures": [
            {"test": str(t), "traceback": text}
            for t, text in result.failures + result.errors
        ],
    }
    (args.output / "report.json").write_text(json.dumps(report, indent=2) + "\n")
    return 0 if result.wasSuccessful() else 1


if __name__ == "__main__":
    raise SystemExit(main())
