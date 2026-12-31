import http.client
import json
import os
import tempfile
import threading
import time
import unittest
from unittest import mock

from letopis.provider import LetopisProvider
from letopis.tools import session_name as tools_session

from .fake import FakeLetopis, wait_for

ID1 = "11111111-1111-1111-1111-111111111111"
ID2 = "22222222-2222-2222-2222-222222222222"


class ProviderCase(unittest.TestCase):
    def setUp(self):
        self.fake = FakeLetopis()
        self.addCleanup(self.fake.close)
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        env = mock.patch.dict(
            os.environ, {"LETOPIS_URL": self.fake.url, "LETOPIS_API_TOKEN": "tok"})
        env.start()
        self.addCleanup(env.stop)
        self.fake.reply("GET", "/v1/profile", (200, {"version": 1, "text": "Owner is Sam."}))
        self.fake.reply("POST", "/v1/recall", (200, {"context": "ctx A", "items": [
            {"id": ID1, "similarity": 0.9}]}))

    def provider(self, **init):
        p = LetopisProvider(backoff_start=0.01, flush_timeout=1.0)
        p.initialize("s1", hermes_home=self.tmp.name, **init)
        self.addCleanup(p.shutdown)
        return p

    def recalls(self):
        return [r[3] for r in self.fake.seen("POST", "/v1/recall")]


class RecallTests(ProviderCase):
    def test_system_block_stable_and_has_profile(self):
        p = self.provider()
        first = p.system_prompt_block()
        p.on_turn_start(1, "hello there friend")
        p.prefetch("hello there friend")
        self.assertEqual(p.system_prompt_block(), first)
        self.assertIn("Owner is Sam.", first)
        self.assertIn("letopis_search", first)
        self.assertEqual(len(self.fake.seen("GET", "/v1/profile")), 1)

    def test_profile_refreshed_only_on_reset_switch(self):
        p = self.provider()
        self.fake.reply("GET", "/v1/profile", (200, {"text": "Owner is Alex."}))
        p.on_session_switch("s2", reset=False)
        self.assertIn("Sam", p.system_prompt_block())
        p.on_session_switch("s3", reset=True)
        self.assertIn("Alex", p.system_prompt_block())

    def test_trivial_message_makes_no_request(self):
        p = self.provider()
        p.on_turn_start(1, "ok")
        self.assertEqual(p.prefetch("ok"), "")
        self.assertEqual(self.recalls(), [])

    def test_bot_author_makes_no_request(self):
        p = self.provider()
        p.on_turn_start(1, "a long message from a bot", author_is_bot=True)
        self.assertEqual(p.prefetch("a long message from a bot"), "")
        self.assertEqual(self.recalls(), [])

    def test_recall_returns_block_and_status(self):
        p = self.provider()
        p.on_turn_start(1, "what did I plan")
        self.assertEqual(p.prefetch("what did I plan"), "ctx A")
        self.assertEqual((p.recall_status().provider_label, p.recall_status().count),
                         ("Letopis", 1))

    def test_slow_recall_does_not_block_reply(self):
        self.fake.delay["/v1/recall"] = 2
        p = self.provider()
        p.on_turn_start(1, "what did I plan")
        t = time.monotonic()
        self.assertEqual(p.prefetch("what did I plan"), "")
        self.assertLess(time.monotonic() - t, 1.2)

    def test_injected_ids_excluded_next_turn_and_reset_on_compress(self):
        p = self.provider()
        p.on_turn_start(1, "first question here")
        p.prefetch("first question here")
        p.on_turn_start(2, "second question here")
        p.prefetch("second question here")
        self.assertEqual(self.recalls()[0]["exclude"], [])
        self.assertEqual(self.recalls()[1]["exclude"], [ID1])
        p.on_pre_compress([])
        p.on_turn_start(3, "third question here")
        p.prefetch("third question here")
        self.assertEqual(self.recalls()[2]["exclude"], [])

    def test_query_has_last_owner_messages(self):
        p = self.provider()
        for i in range(3):
            p.sync_turn(f"owner message {i}", f"reply {i}")
        p.on_turn_start(4, "current question")
        p.prefetch("current question")
        self.assertEqual(self.recalls()[0]["query"],
                         "owner message 1\nowner message 2\ncurrent question")

    def test_same_message_twice_is_recalled_twice_via_the_hook(self):
        p = self.provider()
        p.on_turn_start(1, "what did I plan")
        p.prefetch("what did I plan")
        p.on_turn_start(2, "what did I plan")
        p.prefetch("what did I plan")
        self.assertEqual(len(self.recalls()), 2)

    def test_empty_or_trivial_message_resets_block(self):
        p = self.provider()
        p.on_turn_start(1, "what did I plan")
        self.assertEqual(p.prefetch("what did I plan"), "ctx A")
        p.on_turn_start(2, "")
        self.assertEqual(p.prefetch(""), "")
        p.on_turn_start(3, "what did I plan")
        p.prefetch("what did I plan")
        p.on_turn_start(4, "ok")
        self.assertEqual(p.prefetch("ok"), "")

    def test_fallback_when_on_turn_start_never_ran(self):
        p = self.provider()
        p.queue_prefetch("a question without hooks")
        self.assertEqual(p.prefetch("a question without hooks"), "ctx A")
        self.assertEqual(len(self.recalls()), 1)

    def test_unexpected_recall_failures_do_not_delay_prefetch(self):
        p = self.provider()
        for n, exc in enumerate((ValueError("x"), http.client.BadStatusLine("x"))):
            with mock.patch.object(p._client, "post", side_effect=exc):
                msg = f"a question number {n}"
                p.on_turn_start(n, msg)
                t = time.monotonic()
                self.assertEqual(p.prefetch(msg), "")
                self.assertLess(time.monotonic() - t, 0.4)

    def test_non_dict_recall_reply_means_no_block(self):
        self.fake.reply("POST", "/v1/recall", (200, ["odd"]))
        p = self.provider()
        p.on_turn_start(1, "what did I plan")
        self.assertEqual(p.prefetch("what did I plan"), "")

    def test_initialize_survives_odd_profile_and_down_server(self):
        self.fake.reply("GET", "/v1/profile", (200, ["odd"]))
        self.assertEqual(self.provider().system_prompt_block().count("Owner"), 0)
        self.fake.close()
        self.assertIn("letopis_search", self.provider().system_prompt_block())

    def test_recall_failure_gives_empty_block(self):
        self.fake.reply("POST", "/v1/recall", (500, {"error": "x"}))
        p = self.provider()
        p.on_turn_start(1, "what did I plan")
        self.assertEqual(p.prefetch("what did I plan"), "")


class WriteTests(ProviderCase):
    def turns(self):
        return [r[3] for r in self.fake.seen("POST", "/v1/turns")]

    def test_sync_turn_strips_spans(self):
        p = self.provider()
        p.sync_turn("hi <memory-context>secret ctx</memory-context>there",
                    "<letopis-context>\nmore\n</letopis-context>answer ",
                    session_id="s1")
        self.assertTrue(wait_for(lambda: len(self.turns()) == 1))
        body = self.turns()[0]
        self.assertEqual(body["session"], "s1")
        self.assertEqual([(t["role"], t["text"]) for t in body["turns"]],
                         [("owner", "hi there"), ("assistant", "answer")])
        self.assertEqual(len({t["key"] for t in body["turns"]}), 2)

    def test_empty_side_dropped(self):
        p = self.provider()
        p.sync_turn("hello", "<memory-context>x</memory-context>")
        self.assertTrue(wait_for(lambda: len(self.turns()) == 1))
        self.assertEqual([t["role"] for t in self.turns()[0]["turns"]], ["owner"])

    def test_bot_author_not_sent(self):
        p = self.provider()
        p.sync_turn("hello", "hi", turn_author={"id": "1", "name": "b", "is_bot": True})
        p.sync_turn("owner says", "ok", turn_author={"id": "2", "name": "o", "is_bot": False})
        self.assertTrue(wait_for(lambda: len(self.turns()) == 1))
        self.assertEqual(self.turns()[0]["turns"][0]["text"], "owner says")

    def test_keys_differ_per_turn_even_for_same_text(self):
        p = self.provider()
        p.sync_turn("same", "same")
        p.sync_turn("same", "same")
        self.assertTrue(wait_for(lambda: len(self.turns()) == 2))
        keys = [t["key"] for b in self.turns() for t in b["turns"]]
        self.assertEqual(len(set(keys)), 4)

    def test_subagent_context_sends_no_writes(self):
        p = self.provider(agent_context="subagent")
        p.sync_turn("hello", "hi")
        p.on_memory_write("add", "memory", "a note", {})
        p.on_session_end([])
        time.sleep(0.1)
        self.assertEqual([r for r in self.fake.requests if r[0] == "POST"
                          and r[1] != "/v1/recall"], [])

    def test_memory_replace_carries_previous_content(self):
        p = self.provider()
        p.on_memory_write("replace", "memory", "new text", {"previous_content": "old text",
                                                            "session_id": "s9"})
        self.assertTrue(wait_for(lambda: self.fake.seen("POST", "/v1/memory-writes")))
        body = self.fake.seen("POST", "/v1/memory-writes")[0][3]
        self.assertEqual((body["action"], body["target"], body["content"],
                          body["previous_content"], body["session"]),
                         ("replace", "memory", "new text", "old text", "s9"))
        self.assertEqual(len(body["key"]), 64)

    def test_memory_remove_not_sent(self):
        p = self.provider()
        p.on_memory_write("remove", "memory", "gone", {})
        time.sleep(0.05)
        self.assertEqual(self.fake.seen("POST", "/v1/memory-writes"), [])

    def test_session_end_queued(self):
        p = self.provider()
        p.on_session_end([])
        self.assertTrue(wait_for(lambda: self.fake.seen("POST", "/v1/sessions/end")))
        self.assertEqual(self.fake.seen("POST", "/v1/sessions/end")[0][3], {"session": "s1"})

    def writers(self):
        return [t for t in threading.enumerate() if t.name == "letopis-writer" and t.is_alive()]

    def test_two_providers_share_one_queue_and_counters(self):
        a, b = self.provider(), self.provider()
        self.assertIs(a._queue, b._queue)
        a.sync_turn("same", "same", session_id="s1")
        b.sync_turn("same", "same", session_id="s1")
        a.shutdown()
        b.sync_turn("same", "same", session_id="s1")  # still running: b holds the queue
        self.assertTrue(wait_for(lambda: len(self.turns()) == 3))
        keys = [t["key"] for x in self.turns() for t in x["turns"]]
        self.assertEqual(len(set(keys)), 6)
        self.assertEqual(len(self.writers()), 1)

    def test_reinitialize_releases_previous_registration(self):
        p = self.provider()
        p.initialize("s1", hermes_home=self.tmp.name)
        p.initialize("s1", hermes_home=self.tmp.name)
        self.assertEqual(p._shared.refs, 1)
        p.shutdown()
        self.assertTrue(wait_for(lambda: not self.writers()))

    def test_bad_session_id_is_sanitised_everywhere(self):
        p = self.provider()
        bad = "discord/chan #1 é" + "x" * 200
        good = tools_session(bad)
        self.assertEqual(good[:16], "discord_chan__1_")
        self.assertEqual(len(good), 100)
        p.sync_turn("hello", "hi", session_id=bad)
        p.on_memory_write("add", "memory", "n", {"session_id": bad})
        p.on_session_end([])
        p._session_id = bad
        p.on_session_end([])
        self.assertTrue(wait_for(lambda: self.fake.seen("POST", "/v1/sessions/end")
                                 and self.fake.seen("POST", "/v1/memory-writes")))
        self.assertEqual(self.turns()[0]["session"], good)
        self.assertEqual(self.fake.seen("POST", "/v1/memory-writes")[0][3]["session"], good)
        self.assertEqual(self.fake.seen("POST", "/v1/sessions/end")[-1][3]["session"], good)

    def test_long_memory_content_is_cut(self):
        p = self.provider()
        p.on_memory_write("add", "memory", "y" * 9000, {})
        self.assertTrue(wait_for(lambda: self.fake.seen("POST", "/v1/memory-writes")))
        self.assertEqual(len(self.fake.seen("POST", "/v1/memory-writes")[0][3]["content"]), 8000)

    def test_end_and_switch_drop_session_state(self):
        p = self.provider()
        p.sync_turn("hello", "hi", session_id="other")
        p.sync_turn("hello", "hi")
        self.assertEqual(set(p._sessions), {"other", "s1"})
        self.assertEqual(p._counters.get("other"), 1)
        p.on_session_end([], session_id="other")
        self.assertEqual(set(p._sessions), {"s1"})
        self.assertEqual(p._counters.get("other"), 1)  # kept: a late turn never reuses a key
        p.on_session_switch("s2")
        self.assertEqual(set(p._sessions), {"s2"})
        self.assertTrue(wait_for(lambda: self.fake.seen("POST", "/v1/sessions/end")))
        self.assertEqual(self.fake.seen("POST", "/v1/sessions/end")[0][3], {"session": "other"})

    def test_memory_write_uses_session_from_metadata(self):
        p = self.provider()
        p.on_memory_write("add", "memory", "n", {"session_id": "other"})
        self.assertTrue(wait_for(lambda: self.fake.seen("POST", "/v1/memory-writes")))
        self.assertEqual(self.fake.seen("POST", "/v1/memory-writes")[0][3]["session"], "other")

    def test_hung_shutdown_then_reacquire_loses_nothing(self):
        hung, held = threading.Event(), threading.Event()
        self.addCleanup(hung.set)
        self.addCleanup(held.set)
        self.fake.gates["/v1/turns"] = [hung, held]  # a's request hangs; b's first is held
        a = LetopisProvider(backoff_start=0.01, flush_timeout=0.1)
        a.initialize("s1", hermes_home=self.tmp.name)
        old_writer = a._queue._thread
        a.sync_turn("first", "", session_id="s1")
        self.assertTrue(wait_for(lambda: self.fake.seen("POST", "/v1/turns")))
        a.shutdown()
        b = self.provider()
        b.sync_turn("second", "", session_id="s1")
        self.assertTrue(wait_for(lambda: len(self.fake.seen("POST", "/v1/turns")) == 2))
        hung.set()  # the old writer's request ends; it must not rewrite the spool
        old_writer.join(5)
        self.assertFalse(old_writer.is_alive())
        spool = os.path.join(self.tmp.name, "letopis-spool", "spool.jsonl")
        with open(spool) as f:
            text = f.read()
        self.assertIn("first", text)
        self.assertIn("second", text)
        held.set()  # now b may deliver
        self.assertTrue(wait_for(lambda: b._queue.pending() == 0))
        texts = {t["text"] for x in self.turns() for t in x["turns"]}
        self.assertEqual(texts, {"first", "second"})

    def test_old_spool_and_counters_move_to_the_new_folder_once(self):
        old = os.path.join(self.tmp.name, "letopis")
        os.makedirs(old)
        with open(os.path.join(old, "spool.jsonl"), "w") as f:
            f.write(json.dumps({"path": "/v1/sessions/end", "body": {"session": "old"}}) + "\n")
        with open(os.path.join(old, "counters.json"), "w") as f:
            json.dump({"s1": 7}, f)
        p = self.provider()
        self.assertTrue(wait_for(lambda: self.fake.seen("POST", "/v1/sessions/end")))
        self.assertEqual(self.fake.seen("POST", "/v1/sessions/end")[0][3], {"session": "old"})
        self.assertEqual(os.listdir(old), [])
        self.assertEqual(p._counters.get("s1"), 7)
        new = os.path.join(self.tmp.name, "letopis-spool")
        self.assertIn("spool.jsonl", os.listdir(new))

    def test_spool_is_not_in_the_clone_folder(self):
        p = self.provider()
        p.sync_turn("hello", "hi")
        p.shutdown()
        self.assertFalse(os.path.exists(os.path.join(self.tmp.name, "letopis")))
        self.assertTrue(os.path.exists(os.path.join(self.tmp.name, "letopis-spool",
                                                    "counters.json")))

    def test_counter_persisted_across_providers(self):
        p = self.provider()
        p.sync_turn("same", "same")
        p.shutdown()
        q = self.provider()
        q.sync_turn("same", "same")
        self.assertTrue(wait_for(lambda: len(self.turns()) == 2))
        keys = [t["key"] for b in self.turns() for t in b["turns"]]
        self.assertEqual(len(set(keys)), 4)


class UnstartedThreadTests(ProviderCase):
    """Hermes's spawn_context_thread returns an unstarted thread (the stub now does too)."""

    def test_a_queued_turn_is_delivered_and_shutdown_is_clean(self):
        p = self.provider()
        p.sync_turn("remember this", "noted", session_id="s1")
        self.assertTrue(wait_for(lambda: len(self.fake.seen("POST", "/v1/turns")) == 1))
        with self.assertNoLogs("letopis", level="WARNING"):
            p.shutdown()
        self.assertEqual(p._queue.pending() if p._queue else 0, 0)

    def test_a_recall_started_in_on_turn_start_gives_a_block(self):
        p = self.provider()
        p.on_turn_start(1, "what did I plan")
        self.assertEqual(p.prefetch("what did I plan"), "ctx A")
        self.assertEqual(len(self.recalls()), 1)


if __name__ == "__main__":
    unittest.main()
