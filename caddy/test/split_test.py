#!/usr/bin/env python3
"""End-to-end tests of the madgrades.com split: Caddy (../Caddyfile), the
split decider from a stack-tools image, and stand-ins for both variants
(compose.yml). The decider's own rules have unit tests in
stack-tools/src/split.rs; these check that Caddy routes on its answers.

    SPLIT_IMAGE=ghcr.io/madgrades/stack-tools:sha-<commit> caddy/test/split_test.py

Standard library only; needs Docker with the Compose plugin.
"""

import json
import math
import os
import subprocess
import time
import unittest
import urllib.error
import urllib.request
from pathlib import Path

HERE = Path(__file__).resolve().parent
PORT = int(os.environ.get("SPLIT_TEST_PORT", "18380"))
BROWSER = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 Chrome/131.0 Safari/537.36"
PAGE = "text/html,application/xhtml+xml,*/*;q=0.8"


def compose(*args: str, **env: str) -> None:
    subprocess.run(
        ["docker", "compose", *args],
        cwd=HERE,
        check=True,
        env={**os.environ, **env},
        stdout=subprocess.DEVNULL,
    )


def start(percent: str, force: str = "") -> None:
    """(Re)starts the stack with the decider at these settings."""
    compose("up", "-d", "--wait", ROLLOUT_NEW_PERCENT=percent, ROLLOUT_FORCE=force)
    deadline = time.monotonic() + 30
    while time.monotonic() < deadline:
        try:
            if get("/", accept=PAGE).status == 200:
                return
        except OSError:
            pass
        time.sleep(0.5)
    raise RuntimeError("the split never answered")


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
        return None


OPENER = urllib.request.build_opener(NoRedirect)


class Answer:
    def __init__(self, status: int, headers, body: str):
        self.status = status
        self.headers = headers
        self.body = body

    @property
    def variant(self) -> str:
        return self.body.split(" ")[0]

    def cookies(self) -> dict[str, str]:
        found = {}
        for line in self.headers.get_all("Set-Cookie") or []:
            name, _, rest = line.partition("=")
            found[name] = rest.split(";")[0]
        return found


def get(path: str, cookie: str = "", accept: str = "*/*", agent: str = BROWSER, extra=None) -> Answer:
    headers = {
        "Host": "madgrades.test",
        "Accept": accept,
        "User-Agent": agent,
        "CF-Connecting-IP": "203.0.113.7",
        **(extra or {}),
    }
    if cookie:
        headers["Cookie"] = cookie
    request = urllib.request.Request(f"http://127.0.0.1:{PORT}{path}", headers=headers)
    try:
        with OPENER.open(request, timeout=10) as response:
            return Answer(response.status, response.headers, response.read().decode())
    except urllib.error.HTTPError as error:
        return Answer(error.code, error.headers, error.read().decode())


class AtTenPercent(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        start("10")

    def test_new_visitors_split_at_the_percent_and_get_an_id(self):
        n = 2000
        new = 0
        for _ in range(n):
            answer = get("/", accept=PAGE)
            self.assertEqual(answer.status, 200)
            vid = answer.cookies().get("mg_vid", "")
            self.assertRegex(vid, r"^[0-9a-f]{32}$")
            self.assertEqual(answer.headers["X-Madgrades-Variant"], answer.variant)
            new += answer.variant == "new"
        share = new / n
        tolerance = 5 * math.sqrt(0.1 * 0.9 / n)
        self.assertLess(abs(share - 0.1), tolerance, f"new share {share}")

    def test_a_visitor_stays_on_their_variant(self):
        for _ in range(20):
            first = get("/", accept=PAGE)
            cookie = f"mg_vid={first.cookies()['mg_vid']}"
            for path in ["/search?query=math", "/courses/abc", "/", "/about"]:
                again = get(path, cookie=cookie, accept=PAGE)
                self.assertEqual(again.variant, first.variant, path)
                self.assertNotIn("mg_vid", again.cookies())

    def test_the_choice_redirects_and_beats_the_bucket(self):
        answer = get("/search?query=x&variant=new&page=2", accept=PAGE)
        self.assertEqual(answer.status, 302)
        self.assertEqual(answer.headers["Location"], "/search?query=x&page=2")
        self.assertEqual(answer.headers["Cache-Control"], "no-store")
        self.assertEqual(answer.cookies(), {"mg_variant": "new"})
        for _ in range(20):
            vid = get("/", accept=PAGE).cookies()["mg_vid"]
            for choice in ["new", "classic"]:
                got = get("/", cookie=f"mg_vid={vid}; mg_variant={choice}", accept=PAGE)
                self.assertEqual(got.variant, choice)
        cleared = get("/?variant=", accept=PAGE)
        self.assertEqual(cleared.status, 302)
        self.assertEqual(cleared.cookies(), {"mg_variant": ""})

    def test_crawlers_get_classic_and_no_id(self):
        for agent in ["Mozilla/5.0 (compatible; Googlebot/2.1)", "Mozilla/5.0 (compatible; bingbot/2.0)", "GPTBot/1.2"]:
            for _ in range(30):
                answer = get("/", accept=PAGE, agent=agent)
                self.assertEqual(answer.variant, "classic")
                self.assertEqual(answer.cookies(), {})

    def test_each_variants_own_paths_skip_the_decider(self):
        self.assertEqual(get("/_astro/page.js").variant, "new")
        self.assertEqual(get("/og/courses/gxsj.png").variant, "new")
        self.assertEqual(get("/assets/index.js").variant, "classic")
        # Not a page and no id yet: classic, and no id is made.
        answer = get("/favicon.ico")
        self.assertEqual((answer.variant, answer.cookies()), ("classic", {}))

    def test_shared_paths_are_private_and_own_paths_keep_their_caching(self):
        new = get("/", cookie="mg_variant=new", accept=PAGE)
        self.assertEqual(new.headers["Cache-Control"], "private, max-age=0, stale-while-revalidate=60")
        self.assertIn("Cookie", new.headers.get_all("Vary"))
        classic = get("/", cookie="mg_variant=classic", accept=PAGE)
        self.assertEqual(classic.headers["Cache-Control"], "private, max-age=0, must-revalidate")
        self.assertIn("Cookie", classic.headers.get_all("Vary"))
        asset = get("/_astro/page.js")
        self.assertEqual(asset.headers["Cache-Control"], "public, max-age=0, s-maxage=300, stale-while-revalidate=60")

    def test_a_visitor_cannot_send_the_deciders_answer(self):
        for _ in range(50):
            answer = get("/", accept=PAGE, extra={"X-Rollout-Variant": "new", "X-Rollout-Set-Cookie": "x=1"})
            self.assertNotIn("x", answer.cookies())
            if answer.variant == "new":
                break
        classic = [get("/", accept=PAGE, extra={"X-Rollout-Variant": "new"}).variant for _ in range(40)]
        self.assertIn("classic", classic)

    def test_the_log_marks_our_checks_and_pages_without_the_cookie_value(self):
        get("/about?log=check", cookie="madgrades_check=not-a-real-key", accept=PAGE)
        get("/about?log=visitor", accept=PAGE)
        get("/_astro/log.js?log=asset")
        lines = {}
        deadline = time.monotonic() + 10
        while len(lines) < 3 and time.monotonic() < deadline:
            log = subprocess.run(
                ["docker", "compose", "exec", "-T", "caddy", "cat", "/data/logs/split.log"],
                cwd=HERE,
                check=True,
                capture_output=True,
                text=True,
            ).stdout
            self.assertNotIn("not-a-real-key", log)
            for line in log.splitlines():
                entry = json.loads(line)
                uri = entry.get("request", {}).get("uri", "")
                if "log=" in uri:
                    lines[uri.split("log=")[1]] = entry
            time.sleep(0.2)
        self.assertEqual((lines["check"].get("check"), lines["check"].get("page")), ("yes", "yes"))
        self.assertEqual((lines["visitor"].get("check"), lines["visitor"].get("page")), (None, "yes"))
        self.assertEqual((lines["asset"].get("check"), lines["asset"].get("page")), (None, None))


class Forced(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        start("100", force="classic")

    def test_everyone_gets_classic_but_an_explicit_choice(self):
        for _ in range(50):
            self.assertEqual(get("/", accept=PAGE).variant, "classic")
        self.assertEqual(get("/", cookie="mg_variant=new", accept=PAGE).variant, "new")


class AtHundredPercent(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        start("100")

    def test_everyone_and_crawlers_get_new_but_classic_choosers(self):
        for _ in range(50):
            self.assertEqual(get("/", accept=PAGE).variant, "new")
        self.assertEqual(get("/", accept=PAGE, agent="Googlebot/2.1").variant, "new")
        self.assertEqual(get("/", cookie="mg_variant=classic", accept=PAGE).variant, "classic")


class DeciderDown(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        start("100")
        compose("stop", "split")

    @classmethod
    def tearDownClass(cls):
        compose("start", "split")

    def test_everyone_gets_classic(self):
        answer = get("/", cookie="mg_variant=new", accept=PAGE)
        self.assertEqual((answer.status, answer.variant), (200, "classic"))
        self.assertEqual(answer.headers["X-Madgrades-Variant"], "classic")


if __name__ == "__main__":
    try:
        unittest.main(verbosity=2)
    finally:
        compose("down", "--remove-orphans")
