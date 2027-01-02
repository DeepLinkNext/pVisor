"""Public project identity, sharing assets and GitHub intake contracts."""

import re
import struct
import unittest

import tomllib
import yaml

from tests.fixtures import ROOT


def read(path):
    return (ROOT / path).read_text(encoding="utf-8")


class CommunityTests(unittest.TestCase):
    def test_package_and_site_identity(self):
        project = tomllib.loads(read("pyproject.toml"))["project"]
        cargo = tomllib.loads(read("Cargo.toml"))["workspace"]["package"]
        self.assertEqual(project["description"], cargo["description"])
        package = read(project["readme"])
        self.assertIn(project["description"], package)
        self.assertIn(project["description"], read(".github/launch.md"))
        self.assertIn("Beyond Containers. Built for Agents.", package)
        self.assertTrue(
            all(url.startswith("https://") for url in re.findall(r"\]\(([^)]+)", package))
        )
        for lang, filename in (("en", "README.md"), ("zh", "README.zh-CN.md")):
            site = tomllib.loads(read(f"docs/zensical.{lang}.toml"))["project"]
            if lang == "en":
                self.assertEqual(site["site_description"], project["description"])
                self.assertEqual(site["site_url"], project["urls"]["Homepage"])
                self.assertEqual(site["repo_url"], project["urls"]["Repository"])
            for path in (
                filename,
                f"docs/src/{lang}/index.md",
                f"docs/src/{lang}/community/media-kit.md",
            ):
                self.assertIn(site["site_description"], read(path), path)
                self.assertIn("Beyond Containers. Built for Agents.", read(path), path)

    def test_sharing_assets_match_published_dimensions(self):
        for lang, suffix in (("en", ""), ("zh", "-zh")):
            kit = read(f"docs/src/{lang}/community/media-kit.md")
            for kind, ext in (("social", "png"), ("review", "gif")):
                name = f"pvisor-{kind}{suffix}.{ext}"
                self.assertIn(name, kit)
                self.assertIn(name, read(".github/social-preview.html"))
                data = (ROOT / "docs/overrides/assets/logos" / name).read_bytes()
                if ext == "png":
                    self.assertTrue(data.startswith(b"\x89PNG\r\n\x1a\n"))
                    self.assertEqual(struct.unpack_from(">II", data, 16), (1280, 630))
                else:
                    self.assertTrue(data.startswith(b"GIF89a"))
                    self.assertEqual(struct.unpack_from("<HH", data, 6), (1280, 630))

    def test_issue_forms_and_private_reporting(self):
        directory = ROOT / ".github/ISSUE_TEMPLATE"
        config = yaml.safe_load(read(directory / "config.yml"))
        self.assertIs(config["blank_issues_enabled"], False)
        routes = {item["url"] for item in config["contact_links"]}
        repo = tomllib.loads(read("pyproject.toml"))["project"]["urls"]["Repository"]
        self.assertIn(f"{repo}/security/policy", routes)
        self.assertIn(f"{repo}/discussions", routes)
        forms = sorted(directory.glob("[0-9]*.yml"))
        self.assertGreaterEqual(len(forms), 4)
        for path in forms:
            form = yaml.safe_load(read(path))
            self.assertIn(f"{repo}/security/policy", read(path))
            fields = [f for f in form["body"] if f["type"] != "markdown"]
            self.assertEqual(len(fields), len({f["id"] for f in fields}), path)
            self.assertTrue(any(f.get("validations", {}).get("required") for f in fields))
            for field in fields:
                self.assertRegex(field["id"], r"^[a-zA-Z0-9_-]+$")
                self.assertTrue(field["attributes"]["label"])
        self.assertIn("SECURITY.md", read(".github/PULL_REQUEST_TEMPLATE.md"))
        for path in ("CODE_OF_CONDUCT.md", "SUPPORT.md", "SECURITY.md"):
            self.assertTrue((ROOT / path).is_file())
            self.assertIn(path, read("CONTRIBUTING.md"))
