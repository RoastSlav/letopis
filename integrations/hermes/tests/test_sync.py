"""sync-profiles.sh against a temporary Hermes root with stub `hermes` and `docker`."""

import hashlib
import os
import shutil
import stat
import subprocess
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
SCRIPT = os.path.join(os.path.dirname(HERE), "sync-profiles.sh")
PLUGIN = os.path.join(os.path.dirname(HERE), "letopis")

HERMES_STUB = """#!/usr/bin/env bash
echo "hermes $*" >>"$CALLS"
home="$HERMES_ROOT"
if [ "$1" = "-p" ]; then home="$HERMES_ROOT/profiles/$2"; shift 2; fi
case "$1 $2" in
  "config get") cat "$home/stub-provider" 2>/dev/null || true; echo ;;
  "config set") printf '%s\\n' "$4" >"$home/stub-provider" ;;
  "gateway restart") ;;
  *) exit 3 ;;
esac
"""

DOCKER_STUB = """#!/usr/bin/env bash
# docker exec <hub> letopis client add <name>
name="$6"
echo "docker $*" >>"$CALLS"
if grep -qx "$name" "$TAKEN" 2>/dev/null; then echo "client $name already exists"; exit 1; fi
echo "$name" >>"$TAKEN"
echo "client $name added"
echo "lt_$(printf '%s' "$name" | sha256sum | cut -c1-64)"
echo "store it now: it is not shown again"
"""


def write(path, text=""):
    with open(path, "w") as f:
        f.write(text)


def token_for(name):
    return "lt_" + hashlib.sha256(name.encode()).hexdigest()


@unittest.skipUnless(shutil.which("bash"), "bash is missing")
class SyncTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = tmp.name
        self.root = os.path.join(self.tmp, "hermes")
        self.bin = os.path.join(self.tmp, "bin")
        self.calls = os.path.join(self.tmp, "calls")
        self.taken = os.path.join(self.tmp, "taken")
        os.makedirs(self.bin)
        for name, body in (("hermes", HERMES_STUB), ("docker", DOCKER_STUB)):
            path = os.path.join(self.bin, name)
            with open(path, "w") as f:
                f.write(body)
            os.chmod(path, os.stat(path).st_mode | stat.S_IXUSR)
        write(self.calls)
        # A plugin source with the things the copy must leave out.
        self.src = os.path.join(self.tmp, "src", "letopis")
        shutil.copytree(PLUGIN, self.src, ignore=shutil.ignore_patterns("__pycache__"))
        os.makedirs(os.path.join(self.src, "tests"))
        write(os.path.join(self.src, "tests", "t.py"))
        os.makedirs(os.path.join(self.src, "__pycache__"))
        write(os.path.join(self.src, "__pycache__", "x.pyc"))

        self.shared = token_for("shared-with-clone")
        self.make_profile(self.root, "", self.shared)  # default: provider empty
        self.clone = self.profile("clone")
        self.make_profile(self.clone, "letopis", self.shared)
        os.makedirs(os.path.join(self.clone, "letopis-spool"))
        write(os.path.join(self.clone, "letopis-spool", "spool.jsonl"), "{}\n")
        self.other = self.profile("other")
        self.make_profile(self.other, "honcho", None)
        self.off = self.profile("off")
        self.make_profile(self.off, "", None)
        write(os.path.join(self.off, ".letopis-sync"), "2026-12-01\n")
        with open(self.taken, "w") as f:
            f.write("hermes-clone\n")  # the client name the clone would get is taken

    def profile(self, name):
        return os.path.join(self.root, "profiles", name)

    def make_profile(self, home, provider, token):
        os.makedirs(home, exist_ok=True)
        write(os.path.join(home, "config.yaml"))
        if provider:
            write(os.path.join(home, "stub-provider"), provider + "\n")
        if token:
            with open(os.path.join(home, ".env"), "w") as f:
                f.write(f"OTHER=1\nLETOPIS_API_TOKEN={token}\n")
            os.chmod(os.path.join(home, ".env"), 0o640)

    def run_sync(self, *args):
        env = dict(os.environ, PATH=self.bin + os.pathsep + os.environ["PATH"],
                   HERMES_ROOT=self.root, HERMES_BIN="hermes", PLUGIN_SRC=self.src,
                   CALLS=self.calls, TAKEN=self.taken)
        done = subprocess.run(["bash", SCRIPT, *args], env=env, capture_output=True, text=True)
        self.assertEqual(done.returncode, 0, done.stderr)
        return done.stdout + done.stderr

    def read(self, *parts):
        with open(os.path.join(*parts)) as f:
            return f.read()

    def calls_text(self):
        return self.read(self.calls)

    def test_every_profile_is_synced_as_the_spec_says(self):
        out = self.run_sync()
        # The plugin is copied without tests or caches, into every letopis profile.
        for home in (self.root, self.clone):
            plugin = os.path.join(home, "plugins", "letopis")
            self.assertTrue(os.path.isfile(os.path.join(plugin, "provider.py")))
            self.assertFalse(os.path.exists(os.path.join(plugin, "tests")))
            self.assertFalse(os.path.exists(os.path.join(plugin, "__pycache__")))
        # The provider is set only where it was empty and not turned off.
        self.assertEqual(self.read(self.root, "stub-provider").strip(), "letopis")
        self.assertEqual(self.read(self.other, "stub-provider").strip(), "honcho")
        self.assertFalse(os.path.exists(os.path.join(self.off, "stub-provider")))
        self.assertFalse(os.path.exists(os.path.join(self.other, "plugins")))
        self.assertFalse(os.path.exists(os.path.join(self.off, "plugins")))
        self.assertIn("other: uses honcho, left alone", out)
        self.assertIn("off: memory off, left alone", out)
        self.assertTrue(os.path.isfile(os.path.join(self.root, ".letopis-sync")))
        # The default keeps its own token; the clone gets a client of its own (the name was
        # taken, so the second try) and loses the spool copied from the source.
        self.assertIn(self.shared, self.read(self.root, ".env"))
        clone_env = self.read(self.clone, ".env")
        self.assertIn(token_for("hermes-clone-2"), clone_env)
        self.assertNotIn(self.shared, clone_env)
        self.assertIn("LETOPIS_URL=http://127.0.0.1:8790", clone_env)
        self.assertIn("OTHER=1", clone_env)
        self.assertFalse(os.path.exists(os.path.join(self.clone, "letopis-spool")))
        moved = [n for n in os.listdir(self.clone) if n.startswith("letopis-spool.replaced-")]
        self.assertEqual(len(moved), 1)  # moved aside, never deleted
        self.assertEqual(self.read(self.clone, moved[0], "spool.jsonl"), "{}\n")
        self.assertIn(self.shared, self.read(self.clone, ".env.bak-letopis"))
        self.assertEqual(oct(os.stat(os.path.join(self.clone, ".env")).st_mode & 0o777), "0o640")
        calls = self.calls_text()
        self.assertIn("client add hermes-clone\n", calls)
        self.assertIn("client add hermes-clone-2\n", calls)
        self.assertNotIn("client add hermes ", calls + " ")
        self.assertNotIn("gateway restart", calls)
        self.assertIn("changes need: hermes gateway restart", out)
        # No token ever reaches the output.
        for secret in (self.shared, token_for("hermes-clone-2")):
            self.assertNotIn(secret, out)
            self.assertNotIn(secret[3:], out)

    def test_a_second_run_changes_nothing(self):
        self.run_sync()
        before = self.calls_text()
        env_before = self.read(self.clone, ".env")
        out = self.run_sync("--restart")
        self.assertIn("no changes", out)
        self.assertNotIn("changes need", out)
        after = self.calls_text()[len(before):]
        self.assertNotIn("docker", after)
        self.assertNotIn("config set", after)
        self.assertNotIn("gateway restart", after)
        self.assertEqual(self.read(self.clone, ".env"), env_before)

    def test_a_failed_backup_leaves_env_untouched(self):
        # A dangling symlink: "does not exist" to the script, but cp cannot write through it.
        os.symlink(os.path.join(self.tmp, "no", "such", "dir", "bak"),
                   os.path.join(self.clone, ".env.bak-letopis"))
        before = self.read(self.clone, ".env")
        env = dict(os.environ, PATH=self.bin + os.pathsep + os.environ["PATH"],
                   HERMES_ROOT=self.root, HERMES_BIN="hermes", PLUGIN_SRC=self.src,
                   CALLS=self.calls, TAKEN=self.taken)
        done = subprocess.run(["bash", SCRIPT], env=env, capture_output=True, text=True)
        self.assertNotEqual(done.returncode, 0)
        self.assertEqual(self.read(self.clone, ".env"), before)
        self.assertTrue(os.path.isdir(os.path.join(self.clone, "letopis-spool")))

    def test_the_units_close_the_gaps(self):
        units = os.path.join(os.path.dirname(os.path.dirname(os.path.dirname(HERE))),
                             "deploy", "hermes")
        self.assertIn("ExecStartPre=/usr/bin/sleep 10",
                      self.read(units, "letopis-hermes-sync.service"))
        timer = self.read(units, "letopis-hermes-sync.timer")
        for line in ("OnBootSec=2min", "OnUnitActiveSec=15min",
                     "Unit=letopis-hermes-sync.service", "WantedBy=timers.target"):
            self.assertIn(line, timer)

    def test_restart_runs_after_a_change(self):
        out = self.run_sync("--restart")
        self.assertIn("gateway restart", self.calls_text())
        self.assertNotIn("changes need", out)

    def test_a_changed_plugin_is_copied_again(self):
        self.run_sync()
        with open(os.path.join(self.src, "render.py"), "a") as f:
            f.write("# changed\n")
        out = self.run_sync()
        self.assertIn("plugin installed", out)
        self.assertIn("# changed", self.read(self.root, "plugins", "letopis", "render.py"))


if __name__ == "__main__":
    unittest.main()
