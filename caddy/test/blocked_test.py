#!/usr/bin/env python3
"""End-to-end tests of blocked visitors: Caddy (../Caddyfile) answers the
addresses in MADGRADES_BLOCKED_IPS and those the abuse detector blocked
(stack-tools/src/abusers.rs) with a 403 that says where the data is, on the
API host and on the madgrades.com split, and serves everyone else. The
detector's blocks are made with its own command from a stack-tools image,
into the volume Caddy imports them from (compose.yml).

    SPLIT_IMAGE=ghcr.io/madgrades/stack-tools:sha-<commit> caddy/test/blocked_test.py

Standard library only; needs Docker with the Compose plugin.
"""

import os
import subprocess
import time
import unittest
import urllib.error
import urllib.request
from pathlib import Path

HERE = Path(__file__).resolve().parent
PORT = int(os.environ.get("SPLIT_TEST_PORT", "18380"))
HOSTS = ["api.test", "madgrades.test"]
# In compose.yml's MADGRADES_BLOCKED_IPS.
LISTED = ["192.0.2.66", "2001:db8::66"]
AUTO = "192.0.2.77"
VISITOR = "192.0.2.78"
BODY_START = "You're sending too many requests, so this address is blocked for now."


def compose(*args: str) -> str:
    return subprocess.run(
        ["docker", "compose", *args],
        cwd=HERE,
        check=True,
        capture_output=True,
        text=True,
    ).stdout


def abusers(*args: str) -> str:
    return compose("--profile", "tools", "run", "--rm", "-T", "abusers", "abusers", *args)


class Answer:
    def __init__(self, status: int, headers, body: str):
        self.status = status
        self.headers = headers
        self.body = body


def get(host: str, address: str, cookie: str = "") -> Answer:
    headers = {"Host": host, "Accept": "text/html", "CF-Connecting-IP": address}
    if cookie:
        headers["Cookie"] = cookie
    request = urllib.request.Request(f"http://127.0.0.1:{PORT}/", headers=headers)
    try:
        with urllib.request.urlopen(request, timeout=10) as response:
            return Answer(response.status, response.headers, response.read().decode())
    except urllib.error.HTTPError as error:
        return Answer(error.code, error.headers, error.read().decode())


def wait_for(check, what: str) -> None:
    """Waits for Caddy's --watch to pick up a change (it checks every second)."""
    deadline = time.monotonic() + 15
    while time.monotonic() < deadline:
        if check():
            return
        time.sleep(0.25)
    raise AssertionError(f"timed out waiting for {what}")


class BlockedTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        compose("up", "-d", "--wait")
        abusers("release", "--all")
        wait_for(lambda: get("api.test", VISITOR).status == 200, "Caddy")

    @classmethod
    def tearDownClass(cls):
        compose("--profile", "tools", "down", "-v")

    def assert_refused(self, answer: Answer, what: str):
        self.assertEqual(answer.status, 403, what)
        self.assertTrue(answer.body.startswith(BODY_START), f"{what}: {answer.body!r}")
        self.assertIn("https://github.com/Madgrades/madgrades-course-data", answer.body)
        self.assertIn("https://api.madgrades.com", answer.body)
        self.assertEqual(answer.headers["Content-Type"], "text/plain; charset=utf-8", what)
        self.assertEqual(answer.headers["Cache-Control"], "no-store", what)

    def test_listed_addresses_get_the_403_with_where_the_data_is(self):
        for host in HOSTS:
            for address in LISTED:
                self.assert_refused(get(host, address), f"{host} {address}")
            # The check cookie never passes a block by hand.
            self.assert_refused(get(host, LISTED[0], cookie="madgrades_check=agent"), host)
            self.assertEqual(get(host, VISITOR).status, 200, host)

    def test_an_automatic_block_applies_without_a_restart_and_lifts(self):
        abusers("block", AUTO, "--reason", "test")
        wait_for(lambda: get("api.test", AUTO).status == 403, "the block")
        for host in HOSTS:
            self.assert_refused(get(host, AUTO), host)
            self.assertEqual(get(host, VISITOR).status, 200, host)
            # Our own agents and checks pass an automatic block.
            self.assertEqual(get(host, AUTO, cookie="madgrades_check=agent").status, 200, host)
        self.assertIn(f"blocked {AUTO}", abusers("list"))

        abusers("release", AUTO)
        wait_for(lambda: get("api.test", AUTO).status == 200, "the release")
        for host in HOSTS:
            self.assertEqual(get(host, AUTO).status, 200, host)
        self.assertIn("No automatic blocks.", abusers("list"))

    def test_caddy_ends_a_block_on_time_by_itself(self):
        # Nothing rewrites the file when this block ends: Caddy checks the
        # end it carries.
        address = "192.0.2.79"
        abusers("block", address, "--seconds", "4")
        wait_for(lambda: get("api.test", address).status == 403, "the block")
        wait_for(lambda: get("api.test", address).status == 200, "the block's end")
        self.assertEqual(get("madgrades.test", address).status, 200)

    def test_uw_madison_is_never_blocked_automatically(self):
        with self.assertRaises(subprocess.CalledProcessError):
            abusers("block", "128.104.0.1")
        self.assertEqual(get("api.test", "128.104.0.1").status, 200)


if __name__ == "__main__":
    unittest.main(verbosity=2)
