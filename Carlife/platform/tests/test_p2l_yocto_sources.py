"""Checks for the host gh boundary of pinned Yocto source preparation."""

import importlib.util
from pathlib import Path
import unittest

ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location("p2l_yocto_github", ROOT / "scripts/p2l-yocto-github.py")
PREFETCH = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(PREFETCH)


class GithubSourceTests(unittest.TestCase):
    def test_openssl_redirect_uses_gh_without_changing_recipe_metadata(self):
        entry = {"url": "http://www.openssl.org/source/openssl-3.5.7.tar.gz",
                 "host": "www.openssl.org", "localpath": "/yocto/downloads/openssl-3.5.7.tar.gz",
                 "sha256": "a8c0d28a529ca480f9f36cf5792e2cd21984552a3c8e4aa11a24aa31aeac98e8"}
        original = entry.copy()
        self.assertEqual(PREFETCH.github_source(entry),
                         "https://github.com/openssl/openssl/releases/download/openssl-3.5.7/openssl-3.5.7.tar.gz")
        self.assertEqual(entry, original)

    def test_direct_github_and_normal_sources_keep_their_fetch_boundaries(self):
        uri = "git://github.com/wolfSSL/wolfssl.git;protocol=https"
        self.assertEqual(PREFETCH.github_source({"url": uri, "host": "github.com"}), uri.split(";", 1)[0])
        self.assertIsNone(PREFETCH.github_source({"url": "https://example.org/source.tar.gz", "host": "example.org"}))

    def test_gitsm_parses_submodules_and_rejects_non_github(self):
        modules = PREFETCH.parse_gitmodules('[submodule "pkcs11-json"]\n\tpath = subprojects/pkcs11-json\n\turl = https://github.com/p11-glue/pkcs11-json.git\n')
        self.assertEqual(modules, {"pkcs11-json": {"path": "subprojects/pkcs11-json", "url": "https://github.com/p11-glue/pkcs11-json.git"}})
        self.assertEqual(PREFETCH.github_source({"url": "gitsm://github.com/p11-glue/p11-kit;branch=master", "host": "github.com"}),
                         "gitsm://github.com/p11-glue/p11-kit")

    def test_container_has_never_skips_gitsm_without_submodule_check(self):
        self.assertFalse(PREFETCH.container_has(
            {"url": "gitsm://github.com/p11-glue/p11-kit", "clonedir": "/yocto/downloads/git2/x", "revision": "abc"},
            "unused-container",
        ))


if __name__ == "__main__":
    unittest.main()
