#!/usr/bin/env python3
"""Check that a published release matches the exact qualified main attempt."""
from copy import deepcopy
from hashlib import sha256
from io import BytesIO
from pathlib import Path
import runpy
import unittest
from unittest.mock import patch
from zipfile import ZipFile

source = Path(__file__).resolve().parents[1] / "scripts" / "release-manifest.py"
verify = runpy.run_path(str(source))["verify_published"]
release_tools = verify.__globals__
REPO = "soulsteads/soulsteads-acp"
COMMIT = "1" * 40
TAG = "v0.2.0"
RELEASE = 14
RUN = 23
ATTEMPT = 2
WORKFLOW = 9
ARTIFACT = 5
REPO_ID = 17
BASE = f"repos/{REPO}"
RUN_PATH = f"{BASE}/actions/runs/{RUN}"
RELEASE_PATH = f"{BASE}/releases/{RELEASE}"
WORKFLOW_PATH = ".github/workflows/release.yml"


def publishable(payloads):
    return {**payloads, "SHA256SUMS": "".join(
        f"{sha256(data).hexdigest()}  {name}\n" for name, data in sorted(payloads.items())
    ).encode("ascii")}


def digested(data):
    return "sha256:" + sha256(data).hexdigest()


class PublishedChecks(unittest.TestCase):
    def setUp(self):
        self.names = release_tools["expected_names"](TAG)
        self.qualified = publishable({name: f"test bytes for {name}".encode() for name in self.names})
        self.published = self.qualified.copy()
        self.downloads = []
        response = BytesIO()
        with ZipFile(response, "w") as zipped:
            for name, data in self.qualified.items():
                zipped.writestr(name, data)
        self.aggregate = response.getvalue()
        info = {"id": REPO_ID, "full_name": REPO}
        run = {
            "id": RUN, "run_attempt": ATTEMPT, "workflow_id": WORKFLOW, "path": WORKFLOW_PATH,
            "event": "workflow_dispatch", "head_branch": "main", "head_sha": COMMIT,
            "status": "completed", "conclusion": "success", "repository": info, "head_repository": info,
        }
        self.artifact = {
            "id": ARTIFACT, "name": f"acp-verified-{COMMIT}-attempt-{ATTEMPT}", "expired": False,
            "size_in_bytes": len(self.aggregate), "digest": digested(self.aggregate),
            "workflow_run": {"id": RUN, "head_sha": COMMIT, "head_branch": "main",
                             "repository_id": REPO_ID, "head_repository_id": REPO_ID},
        }
        self.responses = {
            RELEASE_PATH: {"id": RELEASE, "draft": False, "prerelease": False, "tag_name": TAG,
                           "body": f"Release notes\n\nACP qualification: run {RUN} attempt {ATTEMPT}"},
            f"{BASE}/actions/workflows/release.yml": {"id": WORKFLOW, "path": WORKFLOW_PATH},
            RUN_PATH: deepcopy(run),
            f"{RUN_PATH}/attempts/{ATTEMPT}": deepcopy(run),
            f"{RUN_PATH}/artifacts?per_page=100&name={self.artifact['name']}": {"total_count": 1, "artifacts": [self.artifact]},
        }
        hooks = (
            patch.dict(release_tools, {"get_json": self.api}),
            patch.object(release_tools["subprocess"], "check_output", self.tag),
            patch.object(release_tools["subprocess"], "run", self.download),
        )
        for hook in hooks:
            hook.start()
            self.addCleanup(hook.stop)

    def api(self, path):
        if path == f"{RELEASE_PATH}/assets?per_page=100":
            assets = [{"name": name, "size": len(data), "state": "uploaded", "digest": digested(data),
                       "browser_download_url": f"https://github.com/{REPO}/releases/download/{TAG}/{name}"}
                      for name, data in self.published.items()]
            return assets
        return self.responses[path]

    def tag(self, args, **options):
        self.assertEqual(args[:2], ["git", "ls-remote"])
        return f"{'2' * 40}\trefs/tags/{TAG}\n{COMMIT}\trefs/tags/{TAG}^{{}}\n"

    def download(self, args, *, stdout, **options):
        if args[0] == "gh":
            self.assertEqual(args[-1], f"{BASE}/actions/artifacts/{ARTIFACT}/zip")
            stdout.write(self.aggregate)
        else:
            self.assertEqual(args[0], "curl")
            name = args[-1].rsplit("/", 1)[1]
            self.downloads.append(name)
            stdout.write(self.published[name])

    def check_release(self):
        verify(TAG, REPO, str(RELEASE), COMMIT)

    def test_exact_run_and_seven_public_downloads(self):
        self.check_release()
        self.assertEqual(self.downloads, ["SHA256SUMS", *self.names])

    def test_wrong_but_internally_consistent_build(self):
        alternate = {name: data.lower().replace(b"test", b"fake") for name, data in self.qualified.items()
                     if name != "SHA256SUMS"}
        self.published = publishable(alternate)
        with self.assertRaisesRegex(ValueError, "Published digest differs from the qualified build"):
            self.check_release()
        self.assertEqual(self.downloads, [])

    def test_mismatched_receipt_run_and_attempt(self):
        for field, value in (("head_sha", "2" * 40), ("head_branch", "feature"), ("event", "pull_request"),
                             ("workflow_id", WORKFLOW + 1), ("run_attempt", ATTEMPT + 1),
                             ("conclusion", "failure"), ("id", RUN + 1)):
            for endpoint in (RUN_PATH, f"{RUN_PATH}/attempts/{ATTEMPT}"):
                with self.subTest(field=field, endpoint=endpoint), patch.dict(self.responses[endpoint], {field: value}):
                    with self.assertRaisesRegex(ValueError, "selected successful main release run"):
                        self.check_release()

    def test_other_repository(self):
        other = {"id": REPO_ID + 1, "full_name": "someone/else"}
        with patch.dict(self.responses[RUN_PATH], {"head_repository": other}):
            with self.assertRaisesRegex(ValueError, "selected successful main release run"):
                self.check_release()

    def test_missing_malformed_or_duplicate_receipt(self):
        for value in ("Ordinary notes only", "ACP qualification: run 0 attempt 2",
                      f"ACP qualification: run {RUN} attempt {ATTEMPT}\n"
                      f"ACP qualification: run {RUN} attempt {ATTEMPT}"):
            with self.subTest(value=value), patch.dict(self.responses[RELEASE_PATH], {"body": value}):
                with self.assertRaisesRegex(ValueError, "must identify one ACP qualification"):
                    self.check_release()

    def test_missing_or_expired_aggregate(self):
        with patch.dict(self.artifact, {"expired": True}):
            with self.assertRaisesRegex(ValueError, "expired or has a mismatched origin"):
                self.check_release()
        with patch.dict(self.artifact, {"name": f"acp-verified-{COMMIT}-attempt-1"}):
            with self.assertRaisesRegex(ValueError, "one exact qualified release aggregate"):
                self.check_release()

    def test_other_aggregate_origin(self):
        with patch.dict(self.artifact["workflow_run"], {"id": RUN + 1}):
            with self.assertRaisesRegex(ValueError, "mismatched origin"):
                self.check_release()

    def test_wrong_aggregate_zip_bytes(self):
        self.aggregate = bytes([self.aggregate[0] ^ 1]) + self.aggregate[1:]
        with self.assertRaisesRegex(ValueError, "aggregate checksum"):
            self.check_release()

    def test_corrupt_qualified_payload_with_correct_zip_receipt(self):
        wrong = self.qualified.copy()
        wrong[self.names[0]] = wrong[self.names[0]].replace(b"test", b"fake")
        response = BytesIO()
        with ZipFile(response, "w") as zipped:
            for name, data in wrong.items():
                zipped.writestr(name, data)
        self.aggregate = response.getvalue()
        self.artifact["digest"] = digested(self.aggregate)
        self.artifact["size_in_bytes"] = len(self.aggregate)
        with self.assertRaisesRegex(ValueError, "Qualified payload checksum differs from its manifest"):
            self.check_release()

    def test_wrong_public_bytes_even_when_api_digest_matches(self):
        original = self.download

        def stale_download(args, *, stdout, **options):
            if args[0] == "curl" and args[-1].endswith(self.names[0]):
                stdout.write(self.published[self.names[0]].replace(b"test", b"fake"))
            else:
                original(args, stdout=stdout, **options)

        with patch.object(release_tools["subprocess"], "run", stale_download):
            with self.assertRaisesRegex(ValueError, "Published download digest differs"):
                self.check_release()


if __name__ == "__main__":
    unittest.main()
