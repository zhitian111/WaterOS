"""依赖方向检查只读取临时清单，包含宿主未启用的目标。"""

import sys
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from maintenance.check_dependencies import CORE, SCHEDULER, check, violation


class DependencyTests(unittest.TestCase):
    def test_api_exception_is_one_edge(self):
        self.assertIsNone(violation(SCHEDULER, CORE))
        self.assertIsNotNone(violation(Path("wateros-task/task-api/api-v0"), CORE))
        self.assertIsNotNone(violation(SCHEDULER, CORE.with_name("impl-other")))

    def test_upper_layer_exposes_only_contract(self):
        source = Path("wateros-task")
        self.assertIsNone(violation(source, Path("wateros-syscall/syscall-api/api-v0")))
        self.assertIsNotNone(violation(source, Path("wateros-syscall")))
        self.assertIsNotNone(violation(Path("wateros-base"), source))

    def test_target_optional_alias_is_checked_even_when_disabled(self):
        with TemporaryDirectory() as tmp:
            components = Path(tmp) / "components"
            backend = components / "wateros-mm/mm-impl/impl-sv39"
            backend.mkdir(parents=True)
            (backend / "Cargo.toml").touch()
            source = components / "wateros-syscall"
            source.mkdir()
            (source / "Cargo.toml").write_text(
                """[target.'cfg(target_arch = "riscv64")'.dependencies]
renamed = { package = "mm", path = "../wateros-mm/mm-impl/impl-sv39", optional = true }
""")
            count, errors = check(Path(tmp))
            self.assertEqual(count, 2)
            self.assertEqual(len(errors), 1)
            self.assertIn("renamed", errors[0])
            self.assertIn("跨组件", errors[0])
