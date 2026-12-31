import json
import os
import tempfile
import unittest
from unittest import mock

import letopis
from letopis.provider import LetopisProvider

from .fake import FakeLetopis


class Ctx:
    def __init__(self):
        self.providers = []

    def register_memory_provider(self, provider):
        self.providers.append(provider)


class ToolTests(unittest.TestCase):
    def setUp(self):
        self.fake = FakeLetopis()
        self.addCleanup(self.fake.close)
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        env = mock.patch.dict(
            os.environ, {"LETOPIS_URL": self.fake.url, "LETOPIS_API_TOKEN": "tok"})
        env.start()
        self.addCleanup(env.stop)
        self.p = LetopisProvider(flush_timeout=0.2)
        self.p.initialize("s1", hermes_home=self.tmp.name)
        self.addCleanup(self.p.shutdown)

    def call(self, name, args):
        return json.loads(self.p.handle_tool_call(name, args))

    def test_register_registers_one_provider(self):
        ctx = Ctx()
        letopis.register(ctx)
        self.assertEqual([p.name for p in ctx.providers], ["letopis"])

    def test_availability_follows_token(self):
        self.assertTrue(self.p.is_available())
        with mock.patch.dict(os.environ, {"LETOPIS_API_TOKEN": ""}):
            self.assertFalse(self.p.is_available())

    def test_config_schema_uses_env_vars(self):
        fields = {f["env_var"]: f for f in self.p.get_config_schema()}
        self.assertEqual(set(fields), {"LETOPIS_URL", "LETOPIS_API_TOKEN"})
        self.assertTrue(fields["LETOPIS_API_TOKEN"]["secret"])

    def test_schemas_name_five_tools(self):
        names = [s["function"]["name"] for s in self.p.get_tool_schemas()]
        self.assertEqual(names, ["letopis_search", "letopis_item", "letopis_page",
                                 "letopis_upcoming", "letopis_remember"])

    def test_search(self):
        self.fake.reply("GET", "/v1/search", (200, {"items": [
            {"id": "a", "line": "Dentist 5 Jan"}, {"id": "b", "line": "Buy milk"}]}))
        out = self.call("letopis_search", {"query": "dentist & co", "limit": 3})
        self.assertEqual(out, {"result": "1. Dentist 5 Jan (id: a)\n2. Buy milk (id: b)"})
        self.assertEqual(self.fake.seen("GET", "/v1/search")[0][1],
                         "/v1/search?q=dentist%20%26%20co&limit=3")

    def test_search_nothing(self):
        self.fake.reply("GET", "/v1/search", (200, {"items": []}))
        self.assertEqual(self.call("letopis_search", {"query": "x"}),
                         {"result": "nothing stored matches"})

    def test_item(self):
        self.fake.reply("GET", "/v1/items/abc", (200, {
            "id": "abc", "line": "Trip", "body": "Fly out Monday.",
            "project": {"id": "p1", "title": "Travel"}, "topics": ["t1"]}))
        self.assertEqual(
            self.call("letopis_item", {"id": "abc"})["result"],
            "Trip (id: abc)\n\nFly out Monday.\n\nProject: Travel (id: p1)\nTopics: t1")

    def test_page_me_and_id(self):
        self.fake.reply("GET", "/v1/pages/me", (200, {"text": "About me"}))
        self.assertEqual(self.call("letopis_page", {"id": "me"}), {"result": "About me"})

    def test_upcoming(self):
        self.fake.reply("GET", "/v1/upcoming", (200, {
            "today": "2026-12-19",
            "overdue": [{"date": "2026-12-01", "item": {"id": "o", "line": "Late"}}],
            "upcoming": [{"date": "2026-12-24", "item": {"id": "u", "line": "Gift"}}]}))
        out = self.call("letopis_upcoming", {"days": 7})["result"]
        self.assertEqual(out, "Today is 2026-12-19.\n\nOverdue:\n- 2026-12-01: Late (id: o)"
                              "\n\nUpcoming:\n- 2026-12-24: Gift (id: u)")
        self.assertEqual(self.fake.seen("GET", "/v1/upcoming")[0][1], "/v1/upcoming?days=7")

    def test_remember_posts_capture_with_session(self):
        self.fake.reply("POST", "/v1/captures", (201, {"capture": "c1", "status": "pending"}))
        out = self.call("letopis_remember", {"text": "the code is 42"})
        self.assertEqual(out, {"result": "saved; Letopis will file it (capture: c1)"})
        body = self.fake.seen("POST", "/v1/captures")[0][3]
        self.assertEqual((body["text"], body["session"], len(body["key"])),
                         ("the code is 42", "s1", 64))

    def test_remember_cuts_long_text_and_cleans_session(self):
        self.p._session_id = "a b/c"
        self.fake.reply("POST", "/v1/captures", (201, {"capture": "c1"}))
        self.call("letopis_remember", {"text": "z" * 9000})
        body = self.fake.seen("POST", "/v1/captures")[0][3]
        self.assertEqual((len(body["text"]), body["session"]), (8000, "a_b_c"))

    def test_remember_uses_session_passed_per_call(self):
        self.fake.reply("POST", "/v1/captures", (201, {"capture": "c1"}))
        self.p.handle_tool_call("letopis_remember", {"text": "t"}, session_id="other")
        self.assertEqual(self.fake.seen("POST", "/v1/captures")[0][3]["session"], "other")

    def test_404_becomes_error(self):
        self.fake.reply("GET", "/v1/items/zzz", (404, {"error": "not found"}))
        self.assertEqual(self.call("letopis_item", {"id": "zzz"}), {"error": "not found"})

    def test_server_down_becomes_error(self):
        self.fake.close()
        out = self.call("letopis_search", {"query": "x"})
        self.assertIn("could not reach Letopis", out["error"])

    def test_missing_argument_and_unknown_tool(self):
        self.assertEqual(self.call("letopis_item", {}), {"error": "id is required"})
        self.assertIn("unknown tool", self.call("nope", {})["error"])

    def test_unexpected_exception_becomes_error(self):
        with mock.patch.object(self.p._client, "get", side_effect=KeyError("k")):
            self.assertIn("error", self.call("letopis_search", {"query": "x"}))

    def test_remember_refused_for_subagent(self):
        p = LetopisProvider()
        p.initialize("s2", hermes_home=self.tmp.name, agent_context="subagent")
        self.addCleanup(p.shutdown)
        self.assertIn("error", json.loads(p.handle_tool_call("letopis_remember", {"text": "x"})))
        self.assertEqual(self.fake.seen("POST", "/v1/captures"), [])


if __name__ == "__main__":
    unittest.main()
