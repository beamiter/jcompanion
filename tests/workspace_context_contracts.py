#!/usr/bin/env python3
"""Real framed IPC and simulated Provider for one-use reviewed project materials."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import time
import unittest
import cognition_contracts as cog
import ipc_contracts as ipc
import history_contracts
import tool_contracts

FEATURES = cog.FULL + [
    "cognition_proposal_v1",
    "conversation_context_v1",
    "workspace_context_v1",
]


def packet(text="Reviewed architecture", project="alpha", revision=3):
    return dict(
        schema_version=1,
        project_id=project,
        conversation="conversation-one",
        revision=revision,
        goal="Inspect this project",
        completed="",
        remaining="",
        constraints="",
        materials=[
            dict(
                id="m1",
                label="Architecture",
                kind="FileExcerpt",
                text=text,
                source=dict(
                    conversation="source-conversation",
                    event_id="event-source",
                    revision="source-revision",
                ),
                truncated=False,
            )
        ],
    )


class WorkspaceContext(cog.CognitionContracts):
    def upload(self, host, context, data=None, packet_id="packet-one"):
        data = data or packet()
        encoded = json.dumps(data, ensure_ascii=False, separators=(",", ":"))
        digest = hashlib.sha256(encoded.encode()).hexdigest()
        host.send(
            dict(
                type="workspace_context_begin",
                context=context,
                packet_id=packet_id,
                conversation=data["conversation"],
                revision=data["revision"],
                bytes=len(encoded.encode()),
                digest=digest,
            )
        )
        host.until("workspace_context_progress")
        # Chunk by characters then bound real UTF-8 bytes, keeping every frame below MAX_FRAME.
        offset = index = 0
        while offset < len(encoded):
            chunk = encoded[offset : offset + 1024]
            host.send(
                dict(
                    type="workspace_context_chunk",
                    context=context,
                    packet_id=packet_id,
                    index=index,
                    text=chunk,
                )
            )
            host.until("workspace_context_progress")
            offset += len(chunk)
            index += 1
        host.send(
            dict(type="workspace_context_review", context=context, packet_id=packet_id)
        )
        review = host.until("workspace_context_review")
        self.assertEqual(review["digest"], digest)
        self.assertEqual(review["context"], context)
        self.assertEqual(review["revision"], data["revision"])
        return review

    def submit(self, host, context, review, turn="workspace-turn"):
        host.send(
            dict(
                type="dialogue_start_workspace",
                turn_id=turn,
                context=context,
                text="Explain the reviewed materials",
                packet_id=review["packet_id"],
                review_id=review["review_id"],
                digest=review["digest"],
            )
        )
        return host.until("dialogue", lambda r: r["turn_id"] == turn, timeout=8)

    def setup_provider(self):
        self.provider(
            [
                {
                    "status": 200,
                    "body": cog.envelope(
                        cog.decision(
                            mode="reply",
                            utterance="Reviewed.",
                            gesture=None,
                            attention_ref=None,
                            evidence_refs=[],
                            proposal=None,
                            explanation="Reviewed user materials.",
                        )
                    ),
                }
            ],
            daily_budget_usd=5,
        )

    def test_full_packet_requires_exact_one_use_review_and_user_role_provenance(self):
        self.setup_provider()
        host = self.host("forge", FEATURES)
        context = host.context(project="alpha")
        data = packet()
        data["materials"][0]["text"] = "x" * (
            65536
            - len(data["goal"].encode())
            - len(data["materials"][0]["label"].encode())
        )
        review = self.upload(host, context, data)
        self.assertEqual(self.requests(), [])
        self.assertEqual(self.submit(host, context, review)["status"], "generating")
        host.until(
            "dialogue",
            lambda r: r["turn_id"] == "workspace-turn" and r["status"] != "generating",
            timeout=8,
        )
        [request] = self.requests()
        materials = [
            m
            for m in request["input"]
            if m["role"] == "user" and "untrusted_workspace_context" in json.dumps(m)
        ]
        self.assertEqual(len(materials), 1)
        visible = json.loads(materials[0]["content"][0]["text"])[
            "untrusted_workspace_context"
        ]
        self.assertEqual(visible["packet"], data)
        self.assertEqual(visible["context"], context)
        self.assertEqual(visible["digest"], review["digest"])
        snapshot = json.loads(request["input"][2]["content"][0]["text"])[
            "untrusted_world_snapshot"
        ]
        self.assertIn("workspace:m1", snapshot["valid_evidence_ids"])
        self.assertEqual(
            self.submit(host, context, review, "replay")["status"],
            "workspace_context_missing",
        )
        self.assertEqual(len(self.requests()), 1)

    def test_superseded_packet_submit_preserves_the_newer_review(self):
        self.setup_provider()
        host = self.host("forge", FEATURES)
        context = host.context(project="alpha")
        older = self.upload(host, context, packet("Superseded materials"), packet_id="older")
        data = packet("Current materials", revision=4)
        newer = self.upload(host, context, data, packet_id="newer")

        self.assertEqual(
            self.submit(host, context, older, "superseded-turn")["status"],
            "workspace_context_stale_review",
        )
        self.assertEqual(self.requests(), [])
        self.assertEqual(
            self.submit(host, context, newer, "current-turn")["status"], "generating"
        )
        completed = host.until(
            "dialogue",
            lambda r: r["turn_id"] == "current-turn" and r["status"] != "generating",
            timeout=8,
        )
        self.assertEqual(completed["status"], "generated")
        [request] = self.requests()
        [visible] = [
            json.loads(message["content"][0]["text"])["untrusted_workspace_context"]
            for message in request["input"]
            if message["role"] == "user" and "untrusted_workspace_context" in json.dumps(message)
        ]
        self.assertEqual(visible["packet"], data)
        self.assertEqual(visible["digest"], newer["digest"])
        self.assertNotIn("Superseded materials", json.dumps(request))

    def test_source_qualified_workspace_identity_reaches_provider_without_rewriting(self):
        self.setup_provider()
        host = self.host("aether", FEATURES)
        context = host.context(project="alpha")
        data = packet()
        data["conversation"] = (
            'jterm:task:v1:["afbcb5f436224bb0a85287c320ef6967",'
            '"aether:workspace-native","81928119-c4a7-4d65-9612-d9ff607a4a18"]'
        )
        source = data["materials"][0]["source"]
        source["conversation"] = (
            'jterm:cli:v1:["Claude","host","/home/用户/Claude profile","native/session"]'
        )
        source["event_id"] = 'external:provider/message "review"'
        source["revision"] = "source revision / 中文"
        review = self.upload(host, context, data)
        self.assertEqual(review["conversation"], data["conversation"])
        self.assertEqual(self.requests(), [])
        self.assertEqual(self.submit(host, context, review)["status"], "generating")
        host.until(
            "dialogue",
            lambda reply: reply["turn_id"] == "workspace-turn"
            and reply["status"] != "generating",
            timeout=8,
        )
        [request] = self.requests()
        materials = [
            message
            for message in request["input"]
            if message["role"] == "user"
            and "untrusted_workspace_context" in json.dumps(message)
        ]
        self.assertEqual(len(materials), 1)
        evidence = json.loads(materials[0]["content"][0]["text"])[
            "untrusted_workspace_context"
        ]
        self.assertEqual(evidence["packet"], data)
        self.assertEqual(evidence["packet"]["materials"][0]["source"], source)
        self.assertEqual(
            self.submit(host, context, review, "replayed-source")["status"],
            "workspace_context_missing",
        )
        self.assertEqual(len(self.requests()), 1)

    def test_context_change_invalidates_pending_review(self):
        self.setup_provider()
        host = self.host("forge", FEATURES)
        context = host.context(project="alpha")
        review = self.upload(host, context)
        newer = host.context(project="beta", revision=2)
        host.send(
            dict(
                type="dialogue_start_workspace",
                turn_id="stale",
                context=context,
                text="Explain",
                packet_id=review["packet_id"],
                review_id=review["review_id"],
                digest=review["digest"],
            )
        )
        self.assertEqual(
            host.until("operation_error")["reason"],
            "workspace_context_not_negotiated_or_stale",
        )
        self.assertEqual(self.requests(), [])
        self.assertEqual(
            self.submit(host, newer, review, "other-project")["status"],
            "workspace_context_missing",
        )

    def test_wrong_packet_project_and_digest_fail_before_provider(self):
        self.setup_provider()
        host = self.host("forge", FEATURES)
        context = host.context(project="alpha")
        data = packet(project="beta")
        encoded = json.dumps(data)
        digest = hashlib.sha256(encoded.encode()).hexdigest()
        host.send(
            dict(
                type="workspace_context_begin",
                context=context,
                packet_id="wrong",
                conversation=data["conversation"],
                revision=3,
                bytes=len(encoded),
                digest=digest,
            )
        )
        host.until("workspace_context_progress")
        host.send(
            dict(
                type="workspace_context_chunk",
                context=context,
                packet_id="wrong",
                index=0,
                text=encoded,
            )
        )
        host.until("workspace_context_progress")
        host.send(
            dict(type="workspace_context_review", context=context, packet_id="wrong")
        )
        self.assertEqual(
            host.until("operation_error")["reason"], "workspace_context_invalid"
        )
        review = self.upload(host, context)
        self.assertEqual(
            self.submit(host, context, dict(review, digest="0" * 64))["status"],
            "workspace_context_stale_review",
        )
        self.assertEqual(
            self.submit(host, context, review, "retry-wrong-digest")["status"],
            "workspace_context_missing",
        )
        self.assertEqual(self.requests(), [])

    def test_escape_heavy_packet_preserves_full_budget_and_never_enters_history(self):
        self.setup_provider()
        host = self.host("forge", FEATURES)
        context = host.context(project="alpha")
        data = packet('"\\\t' * 16000)
        self.assertLessEqual(
            sum(
                len(data[k].encode())
                for k in ("goal", "completed", "remaining", "constraints")
            )
            + sum(
                len(m["label"].encode()) + len(m["text"].encode())
                for m in data["materials"]
            ),
            65536,
        )
        review = self.upload(host, context, data)
        self.assertEqual(self.requests(), [])
        self.assertEqual(self.submit(host, context, review)["status"], "generating")
        host.until(
            "dialogue",
            lambda r: r["turn_id"] == "workspace-turn" and r["status"] != "generating",
            timeout=8,
        )
        request = self.requests()[0]
        content = [
            m
            for m in request["input"]
            if m["role"] == "user" and "untrusted_workspace_context" in json.dumps(m)
        ][0]
        self.assertEqual(
            json.loads(content["content"][0]["text"])["untrusted_workspace_context"][
                "packet"
            ],
            data,
        )
        for name in ("dialogue-index.json", "dialogue-events.jsonl", "operations.json"):
            path = self.profile / name
            if path.exists():
                self.assertNotIn("source-revision", path.read_text())

    def test_upload_revision_binding_and_explicit_capability_are_required(self):
        self.setup_provider()
        host = self.host("forge", FEATURES)
        context = host.context(project="alpha")
        data = packet()
        encoded = json.dumps(data)
        digest = hashlib.sha256(encoded.encode()).hexdigest()
        host.send(
            dict(
                type="workspace_context_begin",
                context=context,
                packet_id="wrong-revision",
                conversation=data["conversation"],
                revision=4,
                bytes=len(encoded),
                digest=digest,
            )
        )
        host.until("workspace_context_progress")
        host.send(
            dict(
                type="workspace_context_chunk",
                context=context,
                packet_id="wrong-revision",
                index=0,
                text=encoded,
            )
        )
        host.until("workspace_context_progress")
        host.send(
            dict(
                type="workspace_context_review",
                context=context,
                packet_id="wrong-revision",
            )
        )
        self.assertEqual(
            host.until("operation_error")["reason"], "workspace_context_invalid"
        )
        old = self.host("older", cog.FULL)
        old_context = old.context(project="alpha")
        old.send(
            dict(
                type="workspace_context_begin",
                context=old_context,
                packet_id="not-negotiated",
                conversation=data["conversation"],
                revision=3,
                bytes=len(encoded),
                digest=digest,
            )
        )
        self.assertEqual(
            old.until("operation_error")["reason"],
            "workspace_context_not_negotiated_or_stale",
        )
        self.assertEqual(self.requests(), [])

    def test_legacy_turn_after_review_does_not_reuse_project_materials(self):
        self.provider(
            [
                {
                    "status": 200,
                    "body": cog.envelope(
                        cog.decision(
                            mode="reply",
                            utterance="Reviewed.",
                            gesture=None,
                            attention_ref=None,
                            evidence_refs=[],
                            proposal=None,
                            explanation="Explicit question.",
                        )
                    ),
                }
            ]
            * 2
        )
        host = self.host("forge", FEATURES)
        context = host.context(project="alpha")
        review = self.upload(host, context)
        self.assertEqual(self.submit(host, context, review)["status"], "generating")
        host.until(
            "dialogue",
            lambda r: r["turn_id"] == "workspace-turn" and r["status"] != "generating",
            timeout=8,
        )
        self.assertEqual(self.ask(host, context, "ordinary")["status"], "generated")
        self.assertNotIn("Reviewed architecture", json.dumps(self.requests()[1]))
        self.assertNotIn("untrusted_workspace_context", json.dumps(self.requests()[1]))

    def test_explicit_cancel_releases_review_without_provider_dispatch(self):
        self.setup_provider()
        host = self.host("forge", FEATURES)
        context = host.context(project="alpha")
        review = self.upload(host, context)
        host.send(
            dict(
                type="workspace_context_cancel",
                context=context,
                packet_id=review["packet_id"],
            )
        )
        host.until("ack")
        self.assertEqual(
            self.submit(host, context, review)["status"], "workspace_context_missing"
        )
        self.assertEqual(self.requests(), [])

    def test_tool_continuation_retains_only_the_approved_workspace_packet(self):
        decision = cog.decision(
            mode="reply",
            utterance="Reviewed.",
            gesture=None,
            attention_ref=None,
            evidence_refs=["workspace:m1"],
            proposal=None,
            explanation="Reviewed material.",
        )
        self.provider(
            [
                {"status": 200, "body": tool_contracts.call("list_goals", {}, "goals")},
                {"status": 200, "body": cog.envelope(decision)},
            ],
            tools=True,
            daily_budget_usd=5,
        )
        host = self.host("forge", FEATURES)
        context = host.context(project="alpha")
        data = packet('"\\\t' * 16000)
        review = self.upload(host, context, data)
        self.assertEqual(self.submit(host, context, review)["status"], "generating")
        self.assertEqual(
            host.until(
                "dialogue",
                lambda r: (
                    r["turn_id"] == "workspace-turn" and r["status"] != "generating"
                ),
                timeout=8,
            )["status"],
            "generated",
        )
        self.assertEqual(len(self.requests()), 2)
        for request in self.requests():
            materials = [
                m
                for m in request["input"]
                if m.get("role") == "user"
                and "untrusted_workspace_context" in json.dumps(m)
            ]
            self.assertEqual(len(materials), 1)
            self.assertEqual(
                json.loads(materials[0]["content"][0]["text"])[
                    "untrusted_workspace_context"
                ]["packet"],
                data,
            )

    def test_legacy_plain_response_uses_the_same_explicit_workspace_approval(self):
        body = cog.envelope(
            {
                "reply": "Reviewed.",
                "gesture": None,
                "attention_ref": None,
                "suggested_intent": None,
                "memory_proposal": None,
            }
        )
        self.provider(
            [{"status": 200, "body": body}], decision="v1", daily_budget_usd=5
        )
        host = self.host("forge", FEATURES)
        context = host.context(project="alpha")
        data = packet("x" * 65000)
        review = self.upload(host, context, data)
        self.assertEqual(self.requests(), [])
        self.assertEqual(self.submit(host, context, review)["status"], "generating")
        self.assertEqual(
            host.until(
                "dialogue",
                lambda r: (
                    r["turn_id"] == "workspace-turn" and r["status"] != "generating"
                ),
                timeout=8,
            )["status"],
            "generated",
        )
        [request] = self.requests()
        materials = [
            m
            for m in request["input"]
            if m.get("role") == "user"
            and "untrusted_workspace_context" in json.dumps(m)
        ]
        self.assertEqual(
            json.loads(materials[0]["content"][0]["text"])[
                "untrusted_workspace_context"
            ]["packet"],
            data,
        )

    def test_desktop_observer_loss_invalidates_review_before_unlocked_reconnect(self):
        self.setup_provider()
        host = self.host("forge", FEATURES)
        context = host.context(project="alpha")
        desktop = history_contracts.DesktopPeer(self.path, "desktop")
        self.peers.append(desktop)
        desktop.lock(False)
        deadline = time.monotonic() + 3
        while host.history(context, "context")["status"] != "ok":
            self.assertLess(
                time.monotonic(), deadline, "initial observer never became unlocked"
            )
            time.sleep(0.01)
        # DesktopHello first announces unknown state. Its earlier withdrawal
        # can still be queued while the subsequent unlocked status is known.
        # Retire those old notices before observing this specific disconnect.
        host.pending = type(host.pending)(
            reply
            for reply in host.pending
            if reply["type"] != "dialogue_history_withdrawn"
        )
        review = self.upload(host, context)
        desktop.close()
        self.peers.remove(desktop)
        host.until("dialogue_history_withdrawn", timeout=3)
        self.assertEqual(
            host.history(context, "context")["status"], "desktop_locked_or_unknown"
        )
        # The withdrawal and unknown reply above come after the old observer
        # has been removed. Its role is now available to the replacement.
        replacement = history_contracts.DesktopPeer(self.path, "replacement")
        self.peers.append(replacement)
        replacement.lock(False)
        deadline = time.monotonic() + 3
        while host.history(context, "context")["status"] != "ok":
            self.assertLess(
                time.monotonic(), deadline, "replacement observer never became unlocked"
            )
            time.sleep(0.01)
        self.assertEqual(
            self.submit(host, context, review)["status"], "workspace_context_missing"
        )
        self.assertEqual(self.requests(), [])

    def test_lock_invalidates_pending_review(self):
        self.setup_provider()
        host = self.host("forge", FEATURES)
        context = host.context(project="alpha")
        review = self.upload(host, context)
        desktop = history_contracts.DesktopPeer(self.path, "desktop")
        self.peers.append(desktop)
        desktop.lock(True)
        time.sleep(0.05)
        host.send(
            dict(
                type="dialogue_start_workspace",
                turn_id="locked",
                context=context,
                text="Explain",
                packet_id=review["packet_id"],
                review_id=review["review_id"],
                digest=review["digest"],
            )
        )
        self.assertEqual(
            host.until("operation_error")["reason"],
            "workspace_context_not_negotiated_or_stale",
        )
        desktop.lock(False)
        time.sleep(0.05)
        self.assertEqual(
            self.submit(host, context, review, "unlocked")["status"],
            "workspace_context_missing",
        )
        self.assertEqual(self.requests(), [])


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--report", type=Path, required=True)
    args = parser.parse_args()
    ipc.BINARY = args.binary.resolve(strict=True)
    suite = unittest.TestSuite(
        WorkspaceContext(n) for n in WorkspaceContext.__dict__ if n.startswith("test_")
    )
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    args.report.write_text(
        json.dumps(
            dict(
                passed=result.wasSuccessful(),
                tests=result.testsRun,
                provider="synthetic",
                failures=[
                    dict(test=str(t), traceback=e)
                    for t, e in result.failures + result.errors
                ],
            ),
            indent=2,
        )
        + "\n"
    )
    raise SystemExit(not result.wasSuccessful())
