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
GOOGLEBOT = "Mozilla/5.0 (compatible; Googlebot/2.1; +http://www.google.com/bot.html)"
# A classic course URL: v1 routes /courses/<uuid>.
COURSE_UUID = "/courses/c1cbd1a3-2c37-3b5b-9e44-8f0b5a5a5c10"
# Paths classic has no route for, which new serves whatever the variant.
NEW_ONLY = [
    "/courses/cs-300",
    "/courses/cs-300/programming-ii",
    "/instructors/abc123/jane-doe",
    "/instructors?letter=M",
    "/subjects/266/computer-sciences",
    "/terms/fall-2024",
    "/timeframe?to=recent",
    "/lang?to=zh",
    "/whats-new",
    "/robots.txt",
    "/sitemap.xml",
    "/.well-known/traffic-advice",
]
# The new-only pages Cloudflare may share (the zone's Cache Rule).
EDGE_SHARED = [
    "/courses/cs-300/programming-ii",
    "/courses/cs-300",
    "/subjects/266/computer-sciences",
    "/instructors/abc123/jane-doe",
]
SHARED = "public, max-age=0, s-maxage=300, stale-while-revalidate=60"
PRIVATE = "private, max-age=0, stale-while-revalidate=60"
# Classic's own routes and files.
CLASSIC_ROUTES = [
    "/",
    COURSE_UUID,
    "/explore/courses?page=2",
    "/search?query=math",
    "/about",
    "/toggle_dev",
    "/manifest.json",
]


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


_classic_bucket = []


def classic_bucket_visitor() -> str:
    """A visitor id the split put in classic's bucket at this percent."""
    while not _classic_bucket:
        answer = get("/", accept=PAGE)
        if answer.variant == "classic":
            _classic_bucket.append(answer.cookies()["mg_vid"])
    return _classic_bucket[0]


def logged(uri: str) -> dict:
    """The split access log's entry for the request to this URI."""
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        log = subprocess.run(
            ["docker", "compose", "exec", "-T", "caddy", "cat", "/data/logs/split.log"],
            cwd=HERE,
            check=True,
            capture_output=True,
            text=True,
        ).stdout
        for line in log.splitlines():
            entry = json.loads(line)
            if entry.get("request", {}).get("uri") == uri:
                return entry
        time.sleep(0.2)
    raise AssertionError(f"no log entry for {uri}")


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

    def test_blocked_addresses_get_403_and_others_do_not(self):
        for address in ["192.0.2.66", "2001:db8::66"]:
            for path in ["/", "/courses/cs-300", "/_astro/app.js", "/assets/app.js"]:
                answer = get(path, accept=PAGE, extra={"CF-Connecting-IP": address})
                self.assertEqual(answer.status, 403, f"{address} {path}")
        self.assertEqual(get("/", accept=PAGE, extra={"CF-Connecting-IP": "192.0.2.67"}).status, 200)

    def test_a_visitor_stays_on_their_variant(self):
        for _ in range(20):
            first = get("/", accept=PAGE)
            cookie = f"mg_vid={first.cookies()['mg_vid']}"
            for path in ["/search?query=math", COURSE_UUID, "/", "/about"]:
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

    def test_new_only_paths_get_new_whatever_the_variant(self):
        vid = get("/", cookie="mg_variant=classic", accept=PAGE).cookies()["mg_vid"]
        visitors = {
            "classic choice": dict(cookie=f"mg_vid={vid}; mg_variant=classic"),
            "classic bucket": dict(cookie=f"mg_vid={classic_bucket_visitor()}"),
            "crawler": dict(agent=GOOGLEBOT),
        }
        for who, how in visitors.items():
            for path in NEW_ONLY:
                answer = get(path, accept=PAGE, **how)
                self.assertEqual((answer.status, answer.variant), (200, "new"), f"{who} {path}")
                self.assertEqual(answer.headers["X-Madgrades-Variant"], "new", f"{who} {path}")
                self.assertNotIn("mg_vid", answer.cookies(), f"{who} {path}")

    def test_classic_routes_stay_classic_for_classic_visitors(self):
        for how in [
            dict(cookie="mg_variant=classic"),
            dict(cookie=f"mg_vid={classic_bucket_visitor()}"),
            dict(agent=GOOGLEBOT),
        ]:
            for path in CLASSIC_ROUTES:
                answer = get(path, accept=PAGE, **how)
                self.assertEqual(answer.variant, "classic", f"{how} {path}")

    def test_the_choice_still_redirects_on_a_new_only_path(self):
        answer = get("/instructors?letter=M&variant=classic", accept=PAGE)
        self.assertEqual(answer.status, 302)
        self.assertEqual(answer.headers["Location"], "/instructors?letter=M")
        self.assertEqual(answer.cookies(), {"mg_variant": "classic"})
        answer = get("/about?variant=new", accept=PAGE)
        self.assertEqual((answer.status, answer.headers["Location"]), (302, "/about"))
        self.assertEqual(get("/about", cookie="mg_variant=new", accept=PAGE).variant, "new")

    def test_new_only_requests_are_logged_with_their_own_reason(self):
        marker = "/timeframe?log-check=" + str(time.time_ns())
        get(marker, cookie=f"mg_vid={classic_bucket_visitor()}", accept=PAGE)
        entry = logged(marker)
        self.assertEqual((entry["variant"], entry["reason"]), ("new", "v2_only"))
        marker = COURSE_UUID + "?log-check=" + str(time.time_ns())
        get(marker, cookie=f"mg_vid={classic_bucket_visitor()}", accept=PAGE)
        entry = logged(marker)
        self.assertEqual((entry["variant"], entry["reason"]), ("classic", "bucket"))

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

    def test_course_subject_and_instructor_pages_keep_the_sites_caching(self):
        vid = classic_bucket_visitor()
        visitors = {
            "returning": dict(cookie=f"mg_vid={vid}", accept=PAGE),
            "classic choice": dict(cookie=f"mg_vid={vid}; mg_variant=classic", accept=PAGE),
            "no id, not a page": dict(),
            "crawler": dict(accept=PAGE, agent=GOOGLEBOT),
            "English browser": dict(cookie=f"mg_vid={vid}", accept=PAGE, extra={"Accept-Language": "en-US,en;q=0.9"}),
        }
        for who, how in visitors.items():
            for path in EDGE_SHARED:
                answer = get(path, **how)
                self.assertEqual(answer.variant, "new", f"{who} {path}")
                self.assertEqual(answer.headers["Cache-Control"], SHARED, f"{who} {path}")
                self.assertNotIn("Cookie", answer.headers.get_all("Vary") or [], f"{who} {path}")
                self.assertEqual(answer.cookies(), {}, f"{who} {path}")

    def test_pages_that_differ_by_visitor_stay_private(self):
        vid = classic_bucket_visitor()
        cases = {
            "first visit": dict(accept=PAGE),
            "check cookie": dict(cookie=f"mg_vid={vid}; madgrades_check=x", accept=PAGE),
            "Chinese cookie": dict(cookie=f"mg_vid={vid}; lang=zh-CN", accept=PAGE),
            "Spanish cookie": dict(cookie=f"lang=es; mg_vid={vid}", accept=PAGE),
            "English cookie": dict(cookie=f"mg_vid={vid}; lang=en", accept=PAGE),
            "timeframe": dict(cookie=f"mg_vid={vid}; mg_range=5y", accept=PAGE),
            "Labs": dict(cookie=f"mg_vid={vid}; mg_labs=prereqs", accept=PAGE),
            "owner flags": dict(cookie=f"mg_vid={vid}; mg_flags=x.y", accept=PAGE),
            "Chinese browser": dict(cookie=f"mg_vid={vid}", accept=PAGE, extra={"Accept-Language": "zh-CN,zh;q=0.9"}),
            "Spanish browser": dict(cookie=f"mg_vid={vid}", accept=PAGE, extra={"Accept-Language": "es-ES"}),
            "Chinese second": dict(cookie=f"mg_vid={vid}", accept=PAGE, extra={"Accept-Language": "fr, ZH;q=0.5"}),
        }
        for who, how in cases.items():
            for path in EDGE_SHARED:
                answer = get(path, **how)
                self.assertEqual(answer.variant, "new", f"{who} {path}")
                self.assertEqual(answer.headers["Cache-Control"], PRIVATE, f"{who} {path}")
                self.assertIn("Cookie", answer.headers.get_all("Vary"), f"{who} {path}")
        first = get(EDGE_SHARED[0], accept=PAGE)
        self.assertIn("mg_vid", first.cookies())
        cookie = f"mg_vid={vid}"
        for path in [EDGE_SHARED[0] + "?staging=1", EDGE_SHARED[0] + "?sets-cookie=1"]:
            answer = get(path, cookie=cookie, accept=PAGE)
            self.assertEqual(answer.headers["Cache-Control"], PRIVATE, path)
        # Other new-only paths and shared paths stay private.
        for path in ["/whats-new", "/terms/fall-2024", "/", COURSE_UUID]:
            answer = get(path, cookie=f"mg_vid={vid}; mg_variant=new", accept=PAGE)
            self.assertEqual(answer.headers["Cache-Control"], PRIVATE, path)

    def test_no_store_passes_through(self):
        vid = classic_bucket_visitor()
        for path in [EDGE_SHARED[0], EDGE_SHARED[1], "/whats-new", "/"]:
            for cookie in [f"mg_vid={vid}; mg_variant=new", f"mg_vid={vid}; lang=zh-CN"]:
                answer = get(path + "?degraded=1", cookie=cookie, accept=PAGE)
                self.assertEqual(answer.headers["Cache-Control"], "private, no-store", f"{cookie} {path}")

    def test_a_visitor_cannot_send_the_deciders_answer(self):
        for _ in range(50):
            answer = get("/", accept=PAGE, extra={"X-Rollout-Variant": "new", "X-Rollout-Set-Cookie": "x=1"})
            self.assertNotIn("x", answer.cookies())
            if answer.variant == "new":
                break
        classic = [get("/", accept=PAGE, extra={"X-Rollout-Variant": "new"}).variant for _ in range(40)]
        self.assertIn("classic", classic)
        spoofed = get(COURSE_UUID, cookie=f"mg_vid={classic_bucket_visitor()}", accept=PAGE, extra={"X-Rollout-Reason": "v2_only"})
        self.assertEqual((spoofed.variant, spoofed.headers["Cache-Control"]), ("classic", "private, max-age=0, must-revalidate"))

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
        # Forcing classic is the rollback, so it covers new-only paths too.
        for path in NEW_ONLY:
            answer = get(path, accept=PAGE)
            self.assertEqual(answer.variant, "classic", path)
            self.assertIn("private", answer.headers["Cache-Control"], path)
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
        # Never shared, even on the paths the Cache Rule covers.
        for path in EDGE_SHARED:
            answer = get(path, accept=PAGE)
            self.assertEqual((answer.variant, answer.headers["Cache-Control"]), ("classic", "private, no-store"), path)


if __name__ == "__main__":
    try:
        unittest.main(verbosity=2)
    finally:
        compose("down", "--remove-orphans")
