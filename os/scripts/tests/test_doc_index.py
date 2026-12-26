"""Check the two maintained indexes with isolated fixtures."""

from pathlib import Path
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from maintenance import check_offline_docs as docs


class IndexTests(unittest.TestCase):
    def test_symbol_rename_is_detected_while_source_path_still_exists(self):
        with TemporaryDirectory() as directory:
            root = Path(directory)
            guide = root / "README.md"
            source = root / "module.rs"
            source.write_text("// fn gone() {}\npub(crate) fn live() {}\n")
            with patch.object(docs, "OS_ROOT", root), patch.object(docs, "AGENT_INDEX", guide):
                issues = []
                docs.check_index(guide, "[`live`](module.rs)", issues)
                self.assertFalse(issues)
                docs.check_index(guide, "[`gone`](module.rs)", issues)
                self.assertIn("gone", issues[0].message)

    def test_smoke_case_index_rejects_omissions_duplicates_and_mislabelling(self):
        with TemporaryDirectory() as directory:
            root = Path(directory)
            guide = root / "README.md"
            (root / "fd.c").touch()
            good = "[`fd`](fd.c)"
            with patch.object(docs, "SMOKE_CASES", root), patch.object(docs, "SMOKE_INDEX", guide):
                issues = []
                docs.check_index(guide, good, issues)
                self.assertFalse(issues)
                for bad in ("", good + good, "[`ipc`](fd.c)"):
                    issues = []
                    docs.check_index(guide, bad, issues)
                    self.assertEqual(len(issues), 1)

    def test_target_is_excluded_at_every_depth(self):
        with TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "component/target/package").mkdir(parents=True)
            (root / "component/target/package/README.md").touch()
            real = root / "component/README.md"
            real.touch()
            with patch.object(docs, "COMPONENTS", root):
                self.assertEqual(list(docs.component_files(docs.README_NAMES)), [real])
