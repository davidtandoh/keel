import subprocess
import sys
import tempfile
import unittest
from pathlib import Path


CHECK = Path(__file__).resolve().parents[1] / "scripts" / "check_markdown_links.py"
CELL = "[ADR-0001](../../../adr/0001-example.md)"
HEADER = "| # | Specification | Linked ADR | Focus | Status |\n|---|---|---|---|---|\n"
ROW = f"| 01 | [Guide](01-guide.md) | {CELL} | Scope | Approved |\n"


class StandaloneLinks(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.skill = self.root / "SKILL.md"
        self.skill.write_text("# Install Keel\n")
        self.index = self.root / "docs/specs/README.md"
        self.index.parent.mkdir(parents=True)

    def check(self, *args):
        extra = (
            []
            if any(a in ("--standalone", "--prepare-export") for a in args)
            else ["--root", str(self.root)]
        )
        return subprocess.run(
            [sys.executable, str(CHECK), *extra, *args],
            cwd=self.root,
            capture_output=True,
            text=True,
        )

    def test_only_the_linked_adr_cells_are_exempt(self):
        roadmap = "## Ordered Roadmap\n\n" + HEADER + ROW
        self.index.write_text(roadmap)
        self.assertEqual(self.check().returncode, 0)
        self.assertEqual(self.check("--standalone").returncode, 1)
        for text in (
            roadmap + CELL,
            roadmap.replace("Scope", CELL),
            roadmap.replace("0001-example", "0002-example"),
            "## Shared Invariants\n" + roadmap,
        ):
            self.index.write_text(text)
            self.assertEqual(self.check().returncode, 1, text)

    def test_export_removes_only_the_intended_links(self):
        intro = "In the full checkout, [infra decisions](../../../adr/README.md) govern the\n"
        self.index.write_text(intro + "## Phase 1 review status\n" + HEADER + ROW)
        self.assertEqual(self.check().returncode, 1)
        self.assertEqual(self.check("--prepare-export").returncode, 0)
        text = self.index.read_text()
        self.assertIn("infra decisions govern", text)
        self.assertIn("| [Guide](01-guide.md) |  | Scope |", text)
        self.assertEqual(self.check("--standalone").returncode, 0)

    def test_export_requires_the_root_install_skill(self):
        self.index.write_text("## Ordered Roadmap\n" + HEADER + ROW)
        (self.root / "docs/SKILL.md").write_text("# Nested skill\n")
        self.skill.unlink()
        for mode in ("--prepare-export", "--standalone"):
            result = self.check(mode)
            self.assertEqual(result.returncode, 1)
            self.assertIn("SKILL.md", result.stderr)
        self.skill.touch()
        self.assertEqual(self.check("--prepare-export").returncode, 1)
        self.skill.write_text("# Install Keel\n")
        self.assertEqual(self.check("--prepare-export").returncode, 0)
        self.assertEqual(self.skill.read_text(), "# Install Keel\n")

    def test_link_destinations(self):
        guide = self.root / "docs/guide.md"
        for link in (
            '[label](../../secret.md#section "title")',
            "![](\n<../../outside image.png>)",
            "[see][id]\n\n[id]:\n  %2e%2e/%2e%2e/outside",
            "[example](dir(with)/../../../outside)",
            "> [multi\n> line]:\n>   ../../outside",
            "[image](&period;&period;/../outside)",
        ):
            guide.write_text(link)
            result = self.check("--standalone")
            self.assertEqual(result.returncode, 1, link)
            self.assertIn("docs/guide.md:", result.stderr)
        guide.write_text(
            "[home](../README.md) [here](#section) [site](https://example.org)"
        )
        self.assertEqual(self.check("--standalone").returncode, 0)


if __name__ == "__main__":
    unittest.main()
