#!/usr/bin/env python3
"""Real daemon IPC: decision v2 turns against a SIMULATED provider.

A fresh profile and private socket per test. The debug-only fixture transport
(EVA_COMPANION_FIXTURE_TRANSPORT=1) serves frozen Responses envelopes and records
request bodies; it opens no network connection and reads no credential. This is
"simulated service" evidence, not live API, native pixel or audio evidence.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import sys
import time
import unittest

import history_contracts
import ipc_contracts as legacy

FULL = ["withdrawal_resume_v1", "dialogue_history_v1", "voice_text_v1", "cognition_notice_v1"]
CONTINUOUS = FULL + ["cognition_proposal_v1", "conversation_context_v1"]
TRANSFER = CONTINUOUS + ["conversation_transfer_v1"]
SOURCES = ["conversation_sources_v1"]

OBSERVATIONS = []


def envelope(decision, usage=(1800, 400)):
    return {
        "id": "fixture-not-live", "object": "response", "status": "completed",
        "error": None, "incomplete_details": None,
        "output": [
            {"type": "reasoning", "id": "rs_fixture", "summary": []},
            {"type": "message", "role": "assistant", "status": "completed",
             "content": [{"type": "output_text",
                          "text": json.dumps(decision, ensure_ascii=False)}]},
        ],
        "usage": {"input_tokens": usage[0], "output_tokens": usage[1],
                  "total_tokens": usage[0] + usage[1]},
    }


def decision(**overrides):
    d = {
        "mode": "report_status",
        "utterance": "build 第 3 次运行失败了。我只拿到了失败状态，没有错误输出；需要的话请选中错误文本给我看。",
        "gesture": "sit_at_anchor",
        "attention_ref": "task:build",
        "evidence_refs": ["evt:task:build:3:failed"],
        "proposal": {"kind": "request_context_access", "target_ref": "task:build",
                     "summary": "请选中并批准构建错误摘要"},
        "memory_candidates": [],
        "explanation": "只有失败回执，缺少错误详情。",
    }
    d.update(overrides)
    return d


class NoticePeer(history_contracts.HistoryPeer):
    """A modern host; geometry travels as host metadata like context."""

    def geometry(self, revision=1, safe=True):
        rect = dict(x=0.0, y=0.0, width=500.0, height=500.0)
        self.send(dict(type="host_metadata", connection_nonce=self.nonce,
                       admission_epoch=self.epoch,
                       metadata=dict(type="geometry", revision=revision, viewport=rect,
                                     candidates=[rect] if safe else [], exclusions=[])))


class CognitionContracts(legacy.DaemonContracts):
    def start(self):
        self.env["EVA_COMPANION_DESKTOP_EXE"] = os.path.realpath(sys.executable)
        super().start()

    def host(self, name, features=FULL):
        peer = NoticePeer(self.path, name, features)
        self.peers.append(peer)
        self.assertEqual(peer.features, features)
        return peer

    def none_within(self, peer, kind, seconds=1.0):
        # The harness raises AssertionError after other frames, or a socket
        # timeout when nothing at all arrives; both mean "not received".
        with self.assertRaises((AssertionError, TimeoutError)):
            peer.until(kind, timeout=seconds)

    def provider(self, responses, proactivity=None, **extra):
        """Restart the daemon with a v2 provider served by the fixture transport."""
        self.stop()
        self.profile.mkdir(mode=0o700, exist_ok=True)
        config = self.profile / "provider.json"
        config.write_text(json.dumps({
            "enabled": True, "provider": "openai_responses",
            "endpoint": "https://api.openai.com/v1/responses",
            "model": "gpt-6.1-sol", "structured_outputs": True,
            "max_output_tokens": 1024, "timeout_ms": 5000,
            "max_requests_per_session": 8, "decision": "v2",
            "reasoning_effort": "low", "daily_budget_usd": 0.5,
            **({"proactivity": proactivity} if proactivity else {}),
            **extra,
        }))
        config.chmod(0o600)
        (self.profile / "provider-fixture-responses.json").write_text(json.dumps(responses))
        self.env["EVA_COMPANION_FIXTURE_TRANSPORT"] = "1"
        if os.environ.get("JCOMPANION_LOCAL_CURL_FIXTURE") == "1":
            from production_curl_fixture import configure_synthetic_credentials
            configure_synthetic_credentials(self.env)
        self.start()

    def requests(self):
        path = self.profile / "provider-fixture-requests.jsonl"
        if not path.exists():
            return []
        return [json.loads(line) for line in path.read_text().splitlines() if line]

    def ask(self, host, context, turn, text="哪里出错了？"):
        host.send(dict(type="dialogue_start", turn_id=turn, context=context,
                       text=text, approved_selection=None))
        self.assertEqual(host.until("dialogue", lambda r: r["turn_id"] == turn)["status"],
                         "generating")
        return host.until("dialogue", lambda r: r["turn_id"] == turn, timeout=8)

    def body_host(self, name="frost", project="alpha"):
        host = self.peer(name)
        host.acquire()
        context = host.context("build", project)
        host.task("build", 3, "failed")
        host.pose("guard_failure")
        return host, context

    def test_grounded_v2_decision_drives_the_body_and_settles_budget(self):
        self.provider([{"status": 200, "body": envelope(decision())}])
        other = self.peer("ember")
        other.context("build-b", "beta")
        other.task("build-b", 9, "failed")
        host, context = self.body_host()
        # A03: facts alone never call the model.
        time.sleep(1.0)
        self.assertEqual(self.requests(), [])
        reply = self.ask(host, context, "t1")
        self.assertEqual(reply["status"], "generated")
        self.assertIn("build 第 3 次运行失败了", reply["reply"])
        self.assertIn("建议（尚未执行，需要你确认）", reply["reply"])
        self.assertIn("依据：evt:task:build:3:failed", reply["reply"])
        # The model chose to sit quietly; the local fact pose would be guard_failure.
        host.pose("sit")
        [request] = self.requests()
        self.assertEqual(request["text"]["format"]["name"], "eva_decision_v2")
        self.assertEqual(request["reasoning"], {"effort": "low"})
        self.assertFalse(request["store"])
        data = request["input"][2]["content"][0]["text"]
        self.assertIn("evt:task:build:3:failed", data)
        # A12: another project's failing task never reaches this snapshot.
        self.assertNotIn("build-b", data)
        self.assertNotIn("beta", data)
        ledger = json.loads((self.profile / "usage-ledger.json").read_text())
        self.assertEqual(ledger["reserved"], {})
        self.assertEqual(ledger["spent_micro_usd"], 1800 * 2 + 400 * 10)
        host.send(dict(type="dialogue_displayed", turn_id="t1"))
        OBSERVATIONS.append(dict(test="grounded", status=reply["status"],
                                 pose="sit", spent_micro_usd=ledger["spent_micro_usd"]))

    def test_locked_desktop_refuses_before_provider_dispatch(self):
        self.provider([{"status": 200, "body": envelope(decision())}])
        host = self.host("forge", CONTINUOUS)
        context = host.context(project="alpha")
        desktop = history_contracts.DesktopPeer(self.path, "desktop")
        self.peers.append(desktop)
        desktop.lock(True)
        host.until("dialogue_history_withdrawn")
        host.send(dict(type="dialogue_start", turn_id="locked", context=context,
                       text="Explain the fixture failure", approved_selection=None))
        reply = host.until("dialogue", lambda r: r["turn_id"] == "locked")
        self.assertEqual(reply["status"], "desktop_locked_or_unknown")
        self.assertEqual(self.requests(), [])

    def test_forged_success_is_rejected_whole_and_body_keeps_local_fact(self):
        forged = decision(mode="reply", utterance="修好了！", gesture="celebrate_briefly",
                          evidence_refs=["evt:task:build:4:succeeded"], proposal=None)
        self.provider([{"status": 200, "body": envelope(forged)}])
        host, context = self.body_host()
        reply = self.ask(host, context, "t1")
        self.assertEqual(reply["status"], "decision_rejected_forged_evidence")
        self.assertIsNone(reply["reply"])
        self.assertEqual(host.reply_pose(), "guard_failure")
        history = json.loads((self.profile / "dialogue-index.json").read_text())
        self.assertNotIn("修好了", json.dumps(history, ensure_ascii=False))
        OBSERVATIONS.append(dict(test="forged", status=reply["status"]))

    def test_success_claim_without_success_fact_is_rejected(self):
        claim = decision(mode="reply", utterance="完成啦", gesture="celebrate_briefly",
                         proposal=None)
        self.provider([{"status": 200, "body": envelope(claim)}])
        host, context = self.body_host()
        reply = self.ask(host, context, "t1")
        self.assertEqual(reply["status"], "decision_rejected_unsupported_claim")
        self.assertEqual(host.reply_pose(), "guard_failure")

    def test_context_switch_returns_reply_to_origin_without_moving_the_body(self):
        self.provider([{"status": 200, "body": envelope(decision()), "delay_ms": 600}])
        host, context = self.body_host()
        host.send(dict(type="dialogue_start", turn_id="t1", context=context,
                       text="哪里出错了？", approved_selection=None))
        self.assertEqual(host.until("dialogue")["status"], "generating")
        # Idle Calm can legitimately choose the same "sit" as the delayed
        # decision. Pin the new pane to a different, observable work pose.
        host.context("build-b", "beta", 2, "pane-b")
        host.task("build-b", 1, "running")
        host.pose("look_at")
        reply = host.until("dialogue", lambda r: r["turn_id"] == "t1", timeout=8)
        self.assertEqual(reply["status"], "generated_for_previous_context")
        self.assertEqual(reply["context"], context)
        self.assertEqual(host.reply_pose(), "look_at")

    def dialogue_fixture(self, message, **options):
        d = decision(mode="reply", utterance=message, gesture=None, attention_ref=None,
                     evidence_refs=[], proposal=None, explanation="按这次对话。")
        return {"status": 200, "body": envelope(d), **options}

    def compacted_context(self, request):
        compacted = []
        for message in request["input"]:
            if message["role"] != "user" or not isinstance(message["content"], list):
                continue
            for part in message["content"]:
                try:
                    payload = json.loads(part.get("text", ""))
                except (TypeError, ValueError):
                    continue
                if isinstance(payload, dict) and "untrusted_conversation_compaction" in payload:
                    compacted.append((message, payload["untrusted_conversation_compaction"]))
        self.assertLessEqual(len(compacted), 1)
        return compacted

    def test_compaction_keeps_early_constraints_and_respects_project_pause_and_clear(self):
        self.provider([self.dialogue_fixture(f"ordinary-answer-{n}") for n in range(19)],
                      max_requests_per_session=32, daily_budget_usd=5, monthly_budget_usd=5)
        host = self.host("compaction-context", CONTINUOUS + SOURCES + ["conversation_compaction_v1"])
        alpha = host.context(project="compaction-alpha")
        first_constraint = "Preserve the original explicit constraint ACME_CONSTRAINT_417."
        for n in range(14):
            text = first_constraint if n == 0 else f"Ordinary continuation question {n}."
            self.assertEqual(self.ask(host, alpha, f"compact-{n}", text)["status"], "generated")
        captured = self.requests()
        self.assertEqual(len(captured), 14, "compaction must not dispatch additional model requests")
        [(message, compacted)] = self.compacted_context(captured[-1])
        self.assertLessEqual(len(json.dumps(message, ensure_ascii=False, separators=(",", ":")).encode()), 4096)
        self.assertLessEqual(len(compacted["sources"]), 16)
        self.assertEqual(len({source["turn_id"] for source in compacted["sources"]}), len(compacted["sources"]))
        self.assertEqual(compacted["sources"][0]["turn_id"], "compact-0")
        self.assertIn("ACME_CONSTRAINT_417", compacted["sources"][0]["user_excerpt"])
        self.assertIn("ordinary-answer-0", compacted["sources"][0]["assistant_excerpt"])
        self.assertIsInstance(compacted["sources"][0]["user_truncated"], bool)
        self.assertIsInstance(compacted["sources"][0]["assistant_truncated"], bool)
        self.assertIsInstance(compacted["omitted_turns"], int)
        self.assertIn("Ordinary continuation question 13.", json.dumps(captured[-1]))
        status = host.until("conversation_context", lambda r: r["turn_id"] == "compact-13")
        self.assertEqual(status["used_compacted_turn_ids"], [source["turn_id"] for source in compacted["sources"]])
        self.assertTrue(set(status["used_turn_ids"]).isdisjoint(status["used_compacted_turn_ids"]))

        beta = host.context(project="compaction-beta", revision=2)
        self.assertEqual(self.ask(host, beta, "compact-beta", "Another project's question.")["status"], "generated")
        self.assertEqual(self.compacted_context(self.requests()[-1]), [])
        self.assertNotIn("ACME_CONSTRAINT_417", json.dumps(self.requests()[-1]))
        alpha = host.context(project="compaction-alpha", revision=3)
        self.assertTrue(self.conversation_control(host, alpha, "pause")["paused"])
        self.assertEqual(self.ask(host, alpha, "compact-paused", "PAUSED_QUESTION_417")["status"], "generated")
        self.assertEqual(self.compacted_context(self.requests()[-1]), [])
        self.assertNotIn("ACME_CONSTRAINT_417", json.dumps(self.requests()[-1]))
        self.assertFalse(self.conversation_control(host, alpha, "resume")["paused"])
        self.assertEqual(self.ask(host, alpha, "compact-resumed", "Continue the original constraints.")["status"], "generated")
        self.assertIn("ACME_CONSTRAINT_417", json.dumps(self.requests()[-1]))
        self.assertNotIn("PAUSED_QUESTION_417", json.dumps(self.requests()[-1]))
        self.conversation_control(host, alpha, "clear")
        self.assertEqual(self.ask(host, alpha, "compact-cleared", "A new conversation.")["status"], "generated")
        self.assertEqual(self.compacted_context(self.requests()[-1]), [])
        self.assertNotIn("ACME_CONSTRAINT_417", json.dumps(self.requests()[-1]))
        OBSERVATIONS.append(dict(test="compaction-continuity", explicit_turns=18,
                                 provider_requests=len(self.requests()), oldest_source="compact-0",
                                 project_pause_clear_verified=True))

    def test_compacted_selection_derivations_are_removed_when_the_grant_is_revoked(self):
        clean = [f"clean-answer-{n}" for n in range(5)]
        selected = [f"GRANT_DERIVED_417_{n}" for n in range(9)]
        self.provider([self.dialogue_fixture(answer) for answer in [*clean, *selected, "after-revoke"]],
                      max_requests_per_session=32, daily_budget_usd=5, monthly_budget_usd=5)
        host = self.host("compaction-selection", CONTINUOUS + SOURCES + ["conversation_compaction_v1"])
        context = host.context(project="compaction-private")
        for n in range(5):
            self.assertEqual(self.ask(host, context, f"clean-{n}", f"CLEAN_QUESTION_417_{n}")["status"], "generated")
        self.review_selection(host, context, "PRIVATE_SELECTION_417", conversation=True)
        for n in range(9):
            self.assertEqual(self.ask(host, context, f"selected-{n}", f"GRANT_QUESTION_417_{n}")["status"], "generated")
        [(_, compacted)] = self.compacted_context(self.requests()[-1])
        source = next(row for row in compacted["sources"] if row["turn_id"] == "selected-0")
        self.assertIn("GRANT_QUESTION_417_0", source["user_excerpt"])
        self.assertIn("GRANT_DERIVED_417_0", source["assistant_excerpt"])
        revoked = self.conversation_control(host, context, "revoke_selection")
        self.assertIsNone(revoked["selection_expires_in_ms"])
        self.assertEqual(self.ask(host, context, "compact-after-revoke", "Continue without the old selection.")["status"], "generated")
        payload = json.dumps(self.requests()[-1])
        self.assertIn("CLEAN_QUESTION_417_0", payload)
        for private in ("PRIVATE_SELECTION_417", "GRANT_DERIVED_417", "GRANT_QUESTION_417", "selected-0"):
            self.assertNotIn(private, payload)
        self.assertEqual(len(self.requests()), 15)
        OBSERVATIONS.append(dict(test="compaction-selection-revocation", provider_requests=15,
                                 compacted_derived_source="selected-0", revoked_sources_absent=True))

    def test_compaction_excludes_one_shot_selection_and_its_derived_answer(self):
        self.provider([self.dialogue_fixture(answer) for answer in [
            "ONE_SHOT_DERIVED_417", *[f"clean-answer-{n}" for n in range(9)],
        ]], max_requests_per_session=32, daily_budget_usd=5, monthly_budget_usd=5)
        host = self.host("compaction-one-shot", CONTINUOUS + SOURCES + ["conversation_compaction_v1"])
        context = host.context(project="compaction-one-shot")
        evidence = self.review_selection(host, context, "ONE_SHOT_SELECTION_417")
        host.send(dict(type="dialogue_start", turn_id="one-shot-source", context=context,
                       text="ONE_SHOT_QUESTION_417", approved_selection=evidence))
        self.assertEqual(host.until("dialogue", lambda r: r["turn_id"] == "one-shot-source")["status"], "generating")
        self.assertEqual(host.until("dialogue", lambda r: r["turn_id"] == "one-shot-source")["status"], "generated")
        self.assertIn("ONE_SHOT_SELECTION_417", json.dumps(self.requests()[0]))
        for n in range(9):
            self.assertEqual(self.ask(host, context, f"ordinary-{n}", f"Ordinary question {n}")["status"], "generated")
        [(_, compacted)] = self.compacted_context(self.requests()[-1])
        self.assertIn("ordinary-0", [source["turn_id"] for source in compacted["sources"]])
        for request in self.requests()[1:]:
            for private in ("ONE_SHOT_SELECTION_417", "ONE_SHOT_QUESTION_417", "ONE_SHOT_DERIVED_417", "one-shot-source"):
                self.assertNotIn(private, json.dumps(request))
        self.assertEqual(len(self.requests()), 10)
        OBSERVATIONS.append(dict(test="compaction-one-shot-withheld", provider_requests=10,
                                 one_shot_source_and_derivation_absent=True))

    def conversation_control(self, host, context, action):
        host.send(dict(type="conversation_control", context=context, action=action))
        return host.until("conversation_context", lambda r: r["turn_id"] is None)

    def review_selection(self, host, context, text, conversation=False):
        host.send(dict(type="context_access_requested", context=context, text=text,
                       source_event_id="reported-selection",
                       captured_at_ms=int(time.time() * 1000)))
        evidence = host.until("context_access_review")["evidence"]
        host.send(dict(type="conversation_selection_grant" if conversation else
                       "context_access_granted", context=context,
                       consent_id=evidence["consent_id"]))
        host.until("ack")
        if conversation:
            state = host.until("conversation_context", lambda r: r["turn_id"] is None)
            self.assertGreater(state["selection_expires_in_ms"], 0)
        return evidence

    def export_conversation(self, host, context):
        host.send(dict(type="conversation_transfer_export", context=context))
        reply = host.until("conversation_transfer")
        self.assertEqual(reply["status"], "exported")
        self.assertRegex(reply["code"], r"^[0-9a-f]{32}$")
        return reply["code"]

    def import_conversation(self, host, context, code, expected="imported"):
        host.send(dict(type="conversation_transfer_import", context=context, code=code))
        reply = host.until("conversation_transfer")
        self.assertEqual(reply["status"], expected)
        self.assertIsNone(reply["code"])
        return reply

    def test_recent_history_uses_roles_and_stays_in_its_project(self):
        self.provider([self.dialogue_fixture(f"选项 {n}") for n in range(7)])
        host = self.host("continuing", CONTINUOUS + SOURCES)
        alpha = host.context(project="alpha")
        initial = self.conversation_control(host, alpha, "inspect")
        for n in range(3):
            reply = self.ask(host, alpha, f"alpha-{n}", f"第 {n} 个问题")
            self.assertEqual(reply["status"], "generated")
            used = host.until("conversation_context", lambda r: r["turn_id"] == f"alpha-{n}")
            self.assertEqual(used["conversation_id"], initial["conversation_id"])
            self.assertEqual(used["used_turn_ids"], [f"alpha-{i}" for i in range(n)])
        latest = self.requests()[2]["input"]
        self.assertEqual([m["role"] for m in latest], [
            "developer", "user", "assistant", "user", "assistant", "user", "user"])
        self.assertEqual(latest[3]["content"], "第 1 个问题")
        self.assertIn("选项 1", latest[4]["content"])
        self.assertEqual(used["used_turns"], [
            {"turn_id": f"alpha-{i}", "user": latest[1 + 2 * i]["content"],
             "assistant": latest[2 + 2 * i]["content"]}
            for i in range(2)
        ])

        beta = host.context(project="beta", revision=2)
        self.assertEqual(self.ask(host, beta, "beta-0")["status"], "generated")
        beta_state = host.until("conversation_context", lambda r: r["turn_id"] == "beta-0")
        self.assertNotEqual(beta_state["conversation_id"], initial["conversation_id"])
        self.assertEqual(beta_state["used_turn_ids"], [])
        self.assertNotIn("used_turns", beta_state)
        self.assertNotIn("第 1 个问题", json.dumps(self.requests()[3], ensure_ascii=False))

        alpha = host.context(project="alpha", revision=3)
        self.assertTrue(self.conversation_control(host, alpha, "pause")["paused"])
        self.assertEqual(self.ask(host, alpha, "paused", "暂停期间的问题")["status"], "generated")
        self.assertEqual(len(self.requests()[4]["input"]), 3)
        state = self.conversation_control(host, alpha, "resume")
        self.assertFalse(state["paused"])
        self.assertEqual(state["conversation_id"], initial["conversation_id"])
        self.assertEqual(self.ask(host, alpha, "resumed")["status"], "generated")
        resumed = self.requests()[5]["input"]
        self.assertIn("第 2 个问题", json.dumps(resumed, ensure_ascii=False))
        self.assertNotIn("暂停期间的问题", json.dumps(resumed, ensure_ascii=False))
        cleared = self.conversation_control(host, alpha, "clear")
        self.assertNotEqual(cleared["conversation_id"], initial["conversation_id"])
        self.assertEqual(self.ask(host, alpha, "cleared")["status"], "generated")
        self.assertEqual(len(self.requests()[6]["input"]), 3)

    def test_return_to_original_project_uses_only_its_clean_conversation(self):
        self.provider([self.dialogue_fixture(answer) for answer in (
            "original-clean-answer", "original-selection-answer", "new-project-answer", "return-answer",
        )])
        host = self.host("project-switch", CONTINUOUS + SOURCES)
        original = host.context(project="origin-project", pane="pane-origin", revision=1)
        original_id = self.conversation_control(host, original, "inspect")["conversation_id"]
        self.assertEqual(self.ask(host, original, "original-clean", "original-clean-question")["status"],
                         "generated")
        self.review_selection(host, original, "original-selection-payload", conversation=True)
        self.assertEqual(self.ask(host, original, "original-selected", "original-selection-question")["status"],
                         "generated")
        self.assertIn("original-selection-payload", json.dumps(self.requests()[1]))

        new = host.context(project="new-project", pane="pane-new", revision=2)
        separate = self.conversation_control(host, new, "inspect")
        self.assertNotEqual(separate["conversation_id"], original_id)
        self.assertIsNone(separate["selection_expires_in_ms"])
        self.review_selection(host, new, "new-project-selection-payload", conversation=True)
        self.assertEqual(self.ask(host, new, "new-turn", "new-project-question")["status"], "generated")
        self.assertNotIn("original-clean-question", json.dumps(self.requests()[2]))

        returned = host.context(project="origin-project", pane="pane-origin", revision=3)
        restored = self.conversation_control(host, returned, "inspect")
        self.assertEqual(restored["conversation_id"], original_id)
        self.assertIsNone(restored["selection_expires_in_ms"])
        self.assertEqual(len(self.requests()), 3)
        self.assertEqual(self.ask(host, returned, "original-return", "return-question")["status"], "generated")
        cited = host.until("conversation_context", lambda r: r["turn_id"] == "original-return")
        self.assertEqual(cited["used_turn_ids"], ["original-clean"])
        payload = json.dumps(self.requests()[3])
        self.assertIn("original-clean-question", payload)
        self.assertIn("original-clean-answer", payload)
        for private in ("original-selection-payload", "original-selection-question", "original-selection-answer",
                        "new-project-selection-payload", "new-project-question", "new-project-answer"):
            self.assertNotIn(private, payload)

    def test_selection_dependency_revoke_cancels_late_reply_and_history_replay(self):
        self.provider([
            self.dialogue_fixture("one-shot-derived"),
            self.dialogue_fixture("ordinary-reply"),
            self.dialogue_fixture("grant-derived"),
            self.dialogue_fixture("late-secret-reply", delay_ms=1500),
            self.dialogue_fixture("clean-after-revocation"),
        ])
        host = self.host("selected", CONTINUOUS + SOURCES)
        context = host.context(project="alpha")
        evidence = self.review_selection(host, context, "one-shot-log")
        host.send(dict(type="dialogue_start", turn_id="single", context=context,
                       text="one-shot-question", approved_selection=evidence))
        self.assertEqual(host.until("dialogue")["status"], "generating")
        self.assertEqual(host.until("dialogue")["status"], "generated")
        self.assertEqual(self.ask(host, context, "ordinary")["status"], "generated")
        plain = json.dumps(self.requests()[1])
        for secret in ("one-shot-log", "one-shot-derived", "one-shot-question"):
            self.assertNotIn(secret, plain)

        self.review_selection(host, context, "grant-log", conversation=True)
        self.assertEqual(self.ask(host, context, "granted")["status"], "generated")
        host.send(dict(type="dialogue_start", turn_id="late", context=context,
                       text="grant-follow-up", approved_selection=None))
        self.assertEqual(host.until("dialogue")["status"], "generating")
        deadline = time.monotonic() + 2
        while len(self.requests()) < 4 and time.monotonic() < deadline:
            time.sleep(.01)
        carried = json.dumps(self.requests()[3])
        self.assertIn("grant-log", carried)
        self.assertIn("grant-derived", carried)
        used = host.until("conversation_context", lambda r: r["turn_id"] == "late")
        self.assertIn("grant-derived", json.dumps(used["used_turns"]))
        revoked = self.conversation_control(host, context, "revoke_selection")
        self.assertIsNone(revoked["selection_expires_in_ms"])
        self.assertNotIn("used_turns", revoked)
        cancelled = host.until("dialogue", lambda r: r["turn_id"] == "late")
        self.assertEqual(cancelled["status"], "provider_Cancelled")
        self.assertIsNone(cancelled["reply"])
        self.assertEqual(self.ask(host, context, "after")["status"], "generated")
        clean = json.dumps(self.requests()[4])
        inspected = host.until("conversation_context", lambda r: r["turn_id"] == "after")
        self.assertEqual(inspected["used_turn_ids"], ["ordinary"])
        self.assertIn("ordinary-reply", clean)
        for secret in ("grant-log", "grant-derived", "grant-follow-up", "late-secret-reply"):
            self.assertNotIn(secret, clean)
            self.assertNotIn(secret, json.dumps(inspected["used_turns"]))

    def test_explicit_cross_host_move_transfers_only_the_clean_conversation(self):
        self.provider([self.dialogue_fixture(text) for text in [
            "ordinary-answer", "one-use-derived", "grant-derived", "continued-answer", "source-separate",
        ]])
        origin = self.host("origin", TRANSFER)
        features = TRANSFER + SOURCES + ["transferred_dialogue_history_v1"]
        target = self.host("target", features)
        oc = origin.context(project="project-alpha")
        tc = target.context(project="same-directory-different-project")
        self.assertEqual(self.ask(origin, oc, "clean", "ordinary-question")["status"], "generated")
        original = origin.until("conversation_context", lambda r: r["turn_id"] == "clean")

        one_use = self.review_selection(origin, oc, "one-use-selection")
        origin.send(dict(type="dialogue_start", turn_id="one", context=oc,
                         text="one-use-question", approved_selection=one_use))
        self.assertEqual(origin.until("dialogue")["status"], "generating")
        self.assertEqual(origin.until("dialogue")["status"], "generated")
        self.review_selection(origin, oc, "grant-selection", conversation=True)
        self.assertEqual(self.ask(origin, oc, "grant", "grant-question")["status"], "generated")

        # Explicit export leaves current selection authorized locally. A move
        # can never carry that grant or either derived exchange.
        code = self.export_conversation(origin, oc)
        self.import_conversation(target, tc, code, "transfer_unavailable")
        tc = target.context(project="project-alpha", revision=2)
        self.assertEqual(target.history(tc, "context")["entries"], [])
        previous_project_history = target.history(tc, "project")["entries"]
        self.import_conversation(target, tc, "0" * 32, "transfer_unavailable")
        self.import_conversation(target, tc, code)
        self.assertEqual(origin.until("conversation_transfer")["status"], "moved")
        attached = target.until("conversation_context", lambda r: r["turn_id"] is None)
        self.assertEqual(attached["conversation_id"], original["conversation_id"])
        self.assertIsNone(attached["selection_expires_in_ms"])
        self.import_conversation(target, tc, code, "transfer_unavailable")

        imported = target.history(tc, "context")
        self.assertEqual(imported["status"], "ok")
        [entry] = imported["entries"]
        self.assertEqual(entry["turn_id"], "clean")
        self.assertEqual(entry["source"], oc)
        self.assertEqual(entry["input"], "ordinary-question")
        self.assertIn("ordinary-answer", entry["reply"])
        self.assertEqual(target.history(tc, "project")["entries"], previous_project_history)
        self.assertEqual(target.history(tc, "task")["status"], "scope_unavailable")

        desktop = history_contracts.DesktopPeer(self.path, "transfer-desktop")
        self.peers.append(desktop)
        desktop.lock(True)
        target.until("dialogue_history_withdrawn")
        locked = target.history(tc, "context")
        self.assertEqual((locked["status"], locked["entries"]), ("desktop_locked_or_unknown", []))
        desktop.lock(False)
        deadline = time.monotonic() + 3
        while True:
            reopened = target.history(tc, "context")
            if reopened["status"] == "ok":
                break
            self.assertEqual(reopened["status"], "desktop_locked_or_unknown")
            self.assertLess(time.monotonic(), deadline)
            time.sleep(.02)
        self.assertEqual(reopened["entries"], [entry])

        self.assertEqual(self.ask(target, tc, "continued")["status"], "generated")
        continued = target.until("conversation_context", lambda r: r["turn_id"] == "continued")
        self.assertEqual(continued["used_turn_ids"], ["clean"])
        [source] = continued["used_turns"]
        self.assertEqual(source["turn_id"], "clean")
        self.assertEqual(source["user"], "ordinary-question")
        self.assertIn("ordinary-answer", source["assistant"])
        forwarded = json.dumps(self.requests()[3])
        self.assertIn("ordinary-answer", forwarded)
        for forbidden in ("one-use-selection", "one-use-derived", "one-use-question",
                          "grant-selection", "grant-derived", "grant-question", code):
            self.assertNotIn(forbidden, forwarded)
        self.assertEqual(self.ask(origin, oc, "after-move")["status"], "generated")
        fresh = origin.until("conversation_context", lambda r: r["turn_id"] == "after-move")
        self.assertNotEqual(fresh["conversation_id"], original["conversation_id"])
        self.assertEqual(fresh["used_turn_ids"], [])

        revised = target.context(project="project-alpha", revision=3)
        self.assertEqual(history_contracts.ids(target.history(revised, "context")), ["continued"])
        self.assertEqual(target.history(revised, "context", entry["cursor"])["status"],
                         "history_cursor_stale")
        target.close()
        self.peers.remove(target)
        deadline = time.monotonic() + 3
        while True:
            try:
                reconnected = self.host("target", features)
                break
            except legacy.PeerRejected as error:
                if str(error) != "host_already_connected" or time.monotonic() >= deadline:
                    raise
                time.sleep(.01)
        current = reconnected.context(project="project-alpha", revision=4)
        self.assertEqual(history_contracts.ids(reconnected.history(current, "context")), ["continued"])

    def test_revocation_scope_change_and_lock_invalidate_unredeemed_codes(self):
        self.provider([self.dialogue_fixture("transfer-answer")])
        source = self.host("source", TRANSFER)
        target = self.host("target", TRANSFER)
        oc = source.context(project="alpha")
        tc = target.context(project="alpha")
        self.assertEqual(self.ask(source, oc, "plain")["status"], "generated")
        code = self.export_conversation(source, oc)
        source.send(dict(type="conversation_transfer_revoke", context=oc))
        self.assertEqual(source.until("conversation_transfer")["status"], "revoked")
        self.import_conversation(target, tc, code, "transfer_unavailable")

        stale = self.export_conversation(source, oc)
        unrelated = source.context(project="beta", revision=2)
        # A same-connection barrier applies the context change before import.
        self.conversation_control(source, unrelated, "inspect")
        self.import_conversation(target, tc, stale, "transfer_unavailable")

        oc = source.context(project="alpha", revision=3)
        locked = self.export_conversation(source, oc)
        desktop = history_contracts.DesktopPeer(self.path, "transfer-desktop")
        self.peers.append(desktop)
        desktop.lock(True)
        target.until("dialogue_history_withdrawn")
        desktop.lock(False)
        deadline = time.monotonic() + 3
        while True:
            state = json.loads((self.profile / "residence.json").read_text())
            if not state["locked"] and state["desktop_known"]:
                break
            if time.monotonic() >= deadline:
                self.fail("desktop unlock did not reach the coordinator")
            time.sleep(.01)
        self.import_conversation(target, tc, locked, "transfer_unavailable")
        self.assertEqual(len(self.requests()), 1)

    def test_unscoped_code_reconnects_only_the_same_authenticated_host_and_pane(self):
        self.provider([self.dialogue_fixture("reconnect-only"), self.dialogue_fixture("continued")])
        before = self.host("stable-host", TRANSFER)
        origin = before.context(pane="stable-pane")
        self.assertEqual(self.ask(before, origin, "before-reconnect")["status"], "generated")
        initial = before.until("conversation_context", lambda r: r["turn_id"] == "before-reconnect")
        code = self.export_conversation(before, origin)
        before.close()
        other = self.host("other-host", TRANSFER)
        elsewhere = other.context(pane="stable-pane")
        self.import_conversation(other, elsewhere, code, "transfer_unavailable")
        deadline = time.monotonic() + 3
        while True:
            try:
                after = self.host("stable-host", TRANSFER)
                break
            except legacy.PeerRejected as error:
                if str(error) != "host_already_connected" or time.monotonic() >= deadline:
                    raise
                time.sleep(.01)
        wrong_pane = after.context(pane="different-pane")
        self.import_conversation(after, wrong_pane, code, "transfer_unavailable")
        restored_pane = after.context(pane="stable-pane", revision=2)
        self.import_conversation(after, restored_pane, code)
        attached = after.until("conversation_context", lambda r: r["turn_id"] is None)
        self.assertEqual(attached["conversation_id"], initial["conversation_id"])
        self.assertEqual(self.ask(after, restored_pane, "after-reconnect")["status"], "generated")
        self.assertIn("reconnect-only", json.dumps(self.requests()[1]))
        legacy_used = after.until("conversation_context", lambda r: r["turn_id"] == "after-reconnect")
        self.assertEqual(legacy_used["used_turn_ids"], ["before-reconnect"])
        self.assertNotIn("used_turns", legacy_used)

    def test_task_scope_move_needs_registry_grant_and_does_not_replace_history(self):
        self.provider([self.dialogue_fixture(question) for question in [
            "source-task-answer", "destination-own-answer", "task-continuation",
        ]])
        source = self.host("task-origin", TRANSFER)
        target = self.host("task-target", TRANSFER)
        oc = source.context(task="stable-task", project="alpha")
        self.assertEqual(self.ask(source, oc, "task-origin-turn")["status"], "generated")
        tc = target.context(task="stable-task", project="alpha")
        self.assertEqual(target.until("operation_error")["reason"],
                         "task_scope_owned_by_other_host_review_required")
        code = self.export_conversation(source, oc)
        self.import_conversation(target, tc, code, "transfer_unavailable")
        source.send(dict(type="task_share_propose", task_id="stable-task", target_host_id="task-target"))
        review = source.until("task_share_review")
        source.send(dict(type="task_share_approve", review_id=review["review_id"], digest=review["digest"]))
        self.assertEqual(source.until("operation_result")["status"], "committed")
        tc = target.context(task="stable-task", project="alpha")
        self.assertEqual(self.ask(target, tc, "target-before")["status"], "generated")
        self.import_conversation(target, tc, code, "transfer_destination_has_history")
        self.conversation_control(target, tc, "new")
        self.import_conversation(target, tc, code)
        self.assertEqual(self.ask(target, tc, "target-after")["status"], "generated")
        forwarded = json.dumps(self.requests()[2])
        self.assertIn("source-task-answer", forwarded)
        self.assertNotIn("destination-own-answer", forwarded)

    def test_cancel_and_provider_faults_apply_nothing(self):
        self.provider([
            {"status": 200, "body": envelope(decision()), "delay_ms": 3000},
            {"status": 429, "body": {"error": {"message": "secret-provider-text"}}},
            {"status": 200, "body": {"status": "incomplete", "output": [],
                                     "incomplete_details": {"reason": "max_output_tokens"}}},
        ])
        host, context = self.body_host()
        host.send(dict(type="dialogue_start", turn_id="t1", context=context,
                       text="哪里出错了？", approved_selection=None))
        self.assertEqual(host.until("dialogue")["status"], "generating")
        # Generating is published before transport dispatch. Wait for the fixture
        # to record the request so this exercises cancellation after dispatch.
        request_log = self.profile / "provider-fixture-requests.jsonl"
        deadline = time.monotonic() + 2
        while not request_log.exists() or not request_log.read_bytes().endswith(b"\n"):
            if time.monotonic() >= deadline:
                self.fail("the cancellable request never reached the fixture")
            time.sleep(.01)
        host.send(dict(type="dialogue_cancel", turn_id="t1"))
        self.assertEqual(host.until("dialogue", lambda r: r["turn_id"] == "t1",
                                    timeout=8)["status"], "provider_Cancelled")
        self.assertEqual(host.reply_pose(), "guard_failure")
        self.assertEqual(self.ask(host, context, "t2")["status"], "provider_RateLimited")
        self.assertEqual(self.ask(host, context, "t3")["status"], "provider_Incomplete")
        self.assertEqual(host.reply_pose(), "guard_failure")
        ledger = json.loads((self.profile / "usage-ledger.json").read_text())
        # No usage came back for any of them: each may have billed, so each
        # keeps its full reservation.
        self.assertEqual(ledger["unknown_billing"], 3)
        self.assertEqual(ledger["reserved"], {})

    def test_exhausted_budget_sends_nothing(self):
        self.provider([{"status": 200, "body": envelope(decision())}])
        self.stop()
        config = self.profile / "provider.json"
        data = json.loads(config.read_text())
        data["daily_budget_usd"] = 0.000001
        config.write_text(json.dumps(data))
        self.start()
        host, context = self.body_host()
        host.send(dict(type="dialogue_start", turn_id="t1", context=context,
                       text="哪里出错了？", approved_selection=None))
        self.assertEqual(host.until("dialogue")["status"], "provider_Budget")
        self.assertEqual(self.requests(), [])


class NoticeContracts(CognitionContracts):
    def notice_decision(self, **overrides):
        d = decision(mode="offer_help",
                     utterance="build 第 3 次运行失败了。要我交给当前 Agent 检查吗？",
                     gesture="guard_task",
                     proposal={"kind": "offer_agent_task", "target_ref": "task:build",
                               "summary": "检查失败原因"})
        d.update(overrides)
        return d

    def deliver(self):
        self.provider([{"status": 200, "body": envelope(self.notice_decision())}],
                      proactivity="companion")
        host = self.host("frost")
        host.acquire()
        context = host.context("build", "alpha")
        host.task("build", 3, "failed")
        notice = host.until("cognition_notice", timeout=5)["notice"]
        return host, context, notice

    def test_failure_notice_is_grounded_and_only_for_the_body_host(self):
        self.provider([{"status": 200, "body": envelope(self.notice_decision())}],
                      proactivity="companion")
        host = self.host("frost")
        host.acquire()
        context = host.context("build", "alpha")
        other = self.host("ember")
        other.context("lint", "alpha", pane="pane-e")
        host.task("build", 3, "failed")
        notice = host.until("cognition_notice", timeout=5)["notice"]
        self.assertEqual(notice["context"], context)
        self.assertEqual(notice["task_ref"], "task:build")
        self.assertEqual(notice["mode"], "offer_help")
        self.assertEqual(notice["evidence_refs"], ["evt:task:build:3:failed"])
        self.assertIn("build 第 3 次运行失败了", notice["text"])
        self.assertIn("尚未执行", notice["offer"])
        self.none_within(other, "cognition_notice", 0.5)
        [request] = self.requests()
        self.assertEqual(len(request["input"]), 2)
        self.assertIn("No user asked", request["input"][0]["content"][0]["text"])
        data = request["input"][1]["content"][0]["text"]
        self.assertIn('"untrusted_event"', data)
        self.assertIn("evt:task:build:3:failed", data)
        host.send(dict(type="cognition_notice_displayed", notice_id=notice["notice_id"]))
        # The same cause again soon is aggregated: no second request.
        host.task("build", 4, "failed")
        time.sleep(1.0)
        self.assertEqual(len(self.requests()), 1)
        ledger = json.loads((self.profile / "usage-ledger.json").read_text())
        self.assertEqual(ledger["background_spent_micro_usd"], 1800 * 2 + 400 * 10)
        history = (self.profile / "dialogue-index.json")
        self.assertFalse(history.exists() and "bg-" in history.read_text())
        OBSERVATIONS.append(dict(test="notice", notice_id=notice["notice_id"],
                                 background_spent=ledger["background_spent_micro_usd"]))

    def test_quiet_is_the_default(self):
        self.provider([{"status": 200, "body": envelope(self.notice_decision())}])
        host = self.host("frost")
        host.acquire()
        host.context("build", "alpha")
        host.task("build", 3, "failed")
        self.none_within(host, "cognition_notice")
        self.assertEqual(self.requests(), [])

    def test_body_host_without_the_feature_costs_nothing(self):
        self.provider([{"status": 200, "body": envelope(self.notice_decision())}],
                      proactivity="companion")
        host = self.host("anvil", FULL[:3])
        host.acquire()
        host.context("build", "alpha")
        host.task("build", 3, "failed")
        time.sleep(1.0)
        self.assertEqual(self.requests(), [])
        host.send(dict(type="cognition_notice_dismissed", notice_id="notice-1"))
        self.assertEqual(host.until("operation_error")["reason"], "notice_not_negotiated")

    def test_another_projects_failure_does_not_wake(self):
        self.provider([{"status": 200, "body": envelope(self.notice_decision())}],
                      proactivity="companion")
        body = self.host("forge")
        body.acquire()
        body.context("lint", "beta")
        other = self.host("ember")
        other.context("build", "alpha", pane="pane-e")
        other.task("build", 3, "failed")
        time.sleep(1.0)
        self.assertEqual(self.requests(), [])

    def test_silence_and_rejected_decisions_show_nothing(self):
        quiet = self.notice_decision(mode="silence", utterance="", proposal=None,
                                     gesture="sit_at_anchor")
        forged = self.notice_decision(evidence_refs=["evt:task:build:9:failed"])
        self.provider([{"status": 200, "body": envelope(quiet)},
                       {"status": 200, "body": envelope(forged)}], proactivity="companion")
        host = self.host("frost")
        host.acquire()
        host.context("build", "alpha")
        host.task("build", 3, "failed")
        # Silence may still move the body: sitting quietly beats the local guard pose.
        host.pose("sit")
        self.none_within(host, "cognition_notice", 0.5)
        host.context("test", "alpha", 2, "pane-b")
        host.task("test", 1, "failed")
        time.sleep(1.0)
        self.assertEqual(len(self.requests()), 2)
        self.none_within(host, "cognition_notice", 0.3)

    def test_notice_must_cite_the_fact_that_started_it(self):
        quiet = self.notice_decision(mode="silence", utterance="", proposal=None, gesture=None)
        # Valid evidence from the snapshot, but not this turn's trigger.
        off_topic = self.notice_decision(mode="reply", gesture=None, proposal=None,
                                         utterance="lint 之前也失败过。",
                                         evidence_refs=["evt:task:lint:1:failed"])
        self.provider([{"status": 200, "body": envelope(quiet)},
                       {"status": 200, "body": envelope(off_topic)}], proactivity="companion")
        host = self.host("frost")
        host.acquire()
        host.context("lint", "alpha")
        host.task("lint", 1, "failed")
        deadline = time.monotonic() + 3
        while len(self.requests()) < 1:
            self.assertLess(time.monotonic(), deadline)
            time.sleep(0.02)
        host.context("build", "alpha", 2)
        host.task("build", 3, "failed")
        while len(self.requests()) < 2:
            self.assertLess(time.monotonic(), deadline + 3)
            time.sleep(0.02)
        self.assertIn("evt:task:lint:1:failed", self.requests()[1]["input"][1]["content"][0]["text"])
        self.none_within(host, "cognition_notice", 1.0)

    def test_explicit_question_is_not_blocked_by_a_background_turn(self):
        self.provider([
            {"status": 200, "body": envelope(self.notice_decision()), "delay_ms": 1500},
            {"status": 200, "body": envelope(decision())},
        ], proactivity="companion")
        host = self.host("frost")
        host.acquire()
        context = host.context("build", "alpha")
        host.task("build", 3, "failed")
        deadline = time.monotonic() + 3
        while not self.requests():
            self.assertLess(time.monotonic(), deadline)
            time.sleep(0.02)
        reply = self.ask(host, context, "t1")
        self.assertEqual(reply["status"], "generated")
        self.none_within(host, "cognition_notice", 0.1)
        host.until("cognition_notice", timeout=5)

    def test_lock_withdraws_notices_and_dismissal_is_owned(self):
        host, context, notice = self.deliver()
        other = self.host("ember")
        other.send(dict(type="cognition_notice_dismissed", notice_id=notice["notice_id"]))
        desktop = history_contracts.DesktopPeer(self.path, "desktop")
        self.peers.append(desktop)
        desktop.lock(True)
        self.assertEqual(host.until("cognition_notice_withdrawn")["reason"],
                         "desktop_locked_or_unknown")
        self.assertEqual(other.until("cognition_notice_withdrawn")["reason"],
                         "desktop_locked_or_unknown")


def own_tests():
    suite = unittest.TestSuite()
    for cls in (CognitionContracts, NoticeContracts):
        names = sorted(n for n in cls.__dict__ if n.startswith("test_"))
        suite.addTests(cls(name) for name in names)
    return suite


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--report", type=Path, required=True)
    args = parser.parse_args()
    if os.environ.get("XDG_SESSION_ID") != legacy.SESSION:
        parser.error("launch with XDG_SESSION_ID=" + legacy.SESSION)
    legacy.BINARY = args.binary.resolve(strict=True)
    result = unittest.TextTestRunner(verbosity=2).run(own_tests())
    report = dict(schema=1, scope=__doc__, passed=result.wasSuccessful(),
                  tests=result.testsRun,
                  failures=[str(t) for t, _ in result.failures + result.errors],
                  binary_sha256=hashlib.sha256(legacy.BINARY.read_bytes()).hexdigest(),
                  observations=OBSERVATIONS)
    args.report.write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n")
    raise SystemExit(0 if report["passed"] else 1)
