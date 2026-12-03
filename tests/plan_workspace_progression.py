#!/usr/bin/env python3
"""Exercise reviewed standalone repair proposals against actual failed Workspace/jsh attempts."""

import argparse
import hashlib
import json
import os
import shlex
import shutil
import subprocess
import time
import unittest
import uuid
from pathlib import Path

import delegation_contracts as delegation
import handoff_workspace_recovery as recovery
import ipc_contracts as ipc
import plan_selection_contracts as selection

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
        super().setUp()
        self.nodes_started = {}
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
                shutil.copyfile(path, args.output / name)
        for node, row in self.nodes_started.items():
            if (row["profile"] / "invocations").exists():
                shutil.copyfile(
                    row["profile"] / "invocations",
                    args.output / (node + "-provider-starts.jsonl"),
                )
        (args.output / "progress.json").write_text(
            json.dumps(self.proof, indent=2) + "\n"
        )

    def record(self, name, value):
        self.proof["steps"].append(name)
        (args.output / (name + ".json")).write_text(json.dumps(value, indent=2) + "\n")

    def close_origin(self):
        if self.peer is not None:
            self.peer.close()
            self.peers.remove(self.peer)
            self.peer = None

    def connect_origin(self):
        self.peer = self.host("plan-host")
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
session = sys.argv[sys.argv.index("--session-id") + 1]


def git(*args):
    return subprocess.check_output(["/usr/bin/git", *args], text=True).strip()


with (profile / "invocations").open("a") as f:
    f.write(
        json.dumps(
            {
                "session": session,
                "node": node,
                "cwd": str(cwd),
                "initial_head": git("rev-parse", "HEAD"),
                "initial_artifact_sha256": hashlib.sha256((cwd / "fixture-build").read_bytes()).hexdigest() if (cwd / "fixture-build").exists() else None,
            }
        )
        + "\n"
    )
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
""".replace("NODE", repr(node))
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
        task_id = str(uuid.uuid4())
        now = int(time.time() * 1000)
        context = handoff["context"]
        task = {
            "id": task_id,
            "title": "Reviewed plan " + node,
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
            row["session"], lambda s: s["can_prompt"] or not s["ownership_locked"]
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

    def select_and_approve(self, node, proposal, plan_id):
        review = self.reviewed(self.peer, self.context, plan_id)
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

    def repair_prepare(
        self, plan_id, expected_status="plan_repair_proposed", digest=None
    ):
        review = self.reviewed(self.peer, self.context, plan_id)
        before = self.execution_counts()
        self.peer.send(
            {
                "type": "plan_repair_propose",
                "context": self.context,
                "plan_id": plan_id,
                "node_id": "verify",
                "evidence_digest": review["evidence_digest"]
                if digest is None
                else digest,
            }
        )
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
        fresh, _ = self.repair_prepare(plan_id)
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
        self.wait_op(repair["operation"], "succeeded")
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

    def test_reviewed_failure_repair_is_separate_and_attempt_fenced(self):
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
        self.peer, self.context, proposal, plan_id = self.prepare(
            responses=2, tasks=tasks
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
        proposal = self.another(self.peer, self.context, "explicit-verify-proposal")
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
        self.assertTrue(
            authored.startswith(
                "Plan role: testing\nPlan task: "
                + tasks[1]["description"]
                + "\n\nReviewed proposal:\n"
            )
        )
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
        self.assertEqual(len(self.requests()), 2)
        for row in self.nodes_started.values():
            self.assertEqual(
                len((row["profile"] / "invocations").read_text().splitlines()), 1
            )
        self.proof.update(
            passed=True,
            plan_id=plan_id,
            provider_requests=2,
            native_provider_starts=3,
            standalone_repair_operations=1,
            parent_failed_attempts_before_manual_correction=2,
            dispatched_nodes=2,
            undispatched_ready_sentinel="close",
            manual_correction=True,
            automatic_repair=False,
            build_head=reviewed_head,
        )
        PROOFS.append(self.proof)


def main():
    global args
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("daemon", "workspace", "jsh"):
        parser.add_argument("--" + name, type=Path, required=True)
        parser.add_argument("--" + name + "-sha256", required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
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
    suite = unittest.TestSuite(
        [ReviewedCycle("test_reviewed_failure_repair_is_separate_and_attempt_fenced")]
    )
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    report = {
        "passed": result.wasSuccessful(),
        "tests": result.testsRun,
        "scope": __doc__,
        "real_provider_requests": False,
        "synthetic_coordinator_provider": True,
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
