from pathlib import Path
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

SCRIPTS = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(SCRIPTS))
from testing import ltp_hang_iterate as ltp
from testing import parse_qemu_test_log as parser
from testing import run_workloads as workloads


class WorkloadTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)

    def fake_make(self, body):
        make = self.root / "make"
        make.write_text("#!/bin/sh\nset -e\nprintf '%s\\n' \"$*\" >> \"$CALLS\"\n" + body)
        make.chmod(0o755)
        return patch.dict(os.environ, PATH=f"{self.root}:{os.environ['PATH']}",
                          CALLS=str(self.root / "calls"))

    def test_phase_selection(self):
        phases = list(workloads.workloads("phases", "rv"))
        self.assertEqual(len(phases), 24)
        self.assertEqual(phases[0], ("P1", "rv", "/glibc/basic_testcode.sh", 0))
        self.assertEqual(phases[-1], ("P6", "rv", "/musl/ltp_testcode.sh", 0))
        perf = list(workloads.workloads("perf", "la"))
        self.assertEqual(len(perf), 23)
        self.assertIn(("p3_ltp", "la", "/glibc/ltp_testcode.sh", 600), perf)
        self.assertIn(("p2_bench", "la", "/musl/lmbench_testcode.sh", 60), perf)
        self.assertEqual(len(list(workloads.workloads("execve", "rv"))), 4)

    def test_operator_run_waits_for_shutdown(self):
        command = [sys.executable, SCRIPTS / "testing/operator_smoke.py", "--mode", "run",
                   "--arch", "rv", "--script", "/test", "--timeout", "2", "--no-build",
                   "--log", self.root / "serial.log"]
        for status in (0, 11):
            with self.fake_make(f'echo "[init] program=/test exit_code={status}"\n'):
                result = subprocess.run(command, capture_output=True, timeout=5)
                self.assertEqual(result.returncode, int(status != 0), result.stderr)
        self.assertIn("boot ARCH=rv", (self.root / "calls").read_text())

    def test_iozone_checks_both_exit_status_and_marker(self):
        for code, text, passed in ((0, "iozone test complete", True),
                                   (1, "iozone test complete", False),
                                   (0, "Kernel panic", False), (0, "", False)):
            with self.fake_make(f'''echo "[init] program=/glibc/iozone_testcode.sh start"
echo "{text}"
echo "[init] program=/glibc/iozone_testcode.sh exit_code={code}"
'''):
                result = subprocess.run([SCRIPTS / "testing/run_iozone_minimal.sh",
                                         self.root / "run.log"], capture_output=True, timeout=5)
            self.assertEqual(result.returncode == 0, passed, result.stdout)
            self.assertEqual((self.root / "run.log").read_text().count("start"), 1)
        for invocation in (self.root / "calls").read_text().splitlines():
            self.assertIn("MODE=run SCRIPT=/glibc/iozone_testcode.sh", invocation)
            self.assertIn("SNAPSHOT=1 WRITE_DISK=0", invocation)

    def test_hang_terminates_only_own_process(self):
        with self.fake_make('echo "[init] program=/test start"\nexec sleep 10\n'):
            result = workloads.run_script("rv", "pre", "/test", self.root / "hang", idle=1)
        self.assertEqual(result.status, "idle")

    def test_parser_keeps_incomplete_and_historical_runs(self):
        output = """[busybox-bringup] script_path = /basic
[busybox-bringup] END path=/basic exit_code=-2
[init] program=/foo start
[init] program=/bar exit_code=0
[init] program=/baz start
[init] program=/baz exit_code=7
"""
        self.assertEqual([(path, code) for path, code, _ in parser.script_blocks(output)],
                         [("/basic", -2), ("/foo", None), ("/baz", 7)])

    def test_ltp_only_resumes_pending_case(self):
        output = "RUN LTP CASE alpha\nFAIL LTP CASE alpha : 2\n"
        self.assertIsNone(ltp.pending_case(output))
        self.assertEqual(ltp.pending_case(output + "RUN LTP CASE beta\n"), "beta")
        self.assertNotIn("SKIP LTP CASE", ltp.runner("glibc", "", False))
        self.assertNotIn("asapi_01)", ltp.runner("glibc", "", True))
        self.assertIn("asapi_01)", ltp.runner("musl", "", True))

    @unittest.skipUnless(shutil.which("mke2fs") and shutil.which("debugfs"), "need e2fsprogs")
    def test_ltp_tools_modify_only_fresh_image_copies(self):
        source = self.root / "root"
        for name in ("glibc", "musl"):
            cases = source / name / "ltp/testcases/bin"
            cases.mkdir(parents=True)
            for test in ("alpha", "beta"):
                (cases / test).write_text("exit 0\n")
            (source / name / "ltp_testcode.sh").write_text("echo OLD\n")
        image = self.root / "base.img"
        subprocess.run(["mke2fs", "-q", "-F", "-t", "ext4", "-d", source, image, "8192"],
                       check=True)
        original = image.read_bytes()
        with patch.object(ltp, "LOG_DIR", self.root / "logs"), patch.object(
                sys, "argv", ["ltp", "--img", str(image), "--inject-only", "--resume-after", "alpha"]):
            self.assertEqual(ltp.main(), 0)
        injected, = self.root.glob("logs/*/sdcard-rv.img")
        self.assertIn(b"resume=alpha", subprocess.check_output(
            ["debugfs", "-R", "cat /glibc/ltp_testcode.sh", injected], stderr=subprocess.DEVNULL))
        # Copy the script and its logger so all output, including pruned images,
        # remains local to the test fixture.
        target = self.root / "scripts"
        for path in ("testing/ltp_prune_sdcard_before.sh", "source/console.bash"):
            (target / path).parent.mkdir(parents=True)
            shutil.copy2(SCRIPTS / path, target / path)
        subprocess.run([target / "testing/ltp_prune_sdcard_before.sh", "--img", image,
                        "--before", "beta"], check=True, capture_output=True)
        copy, = self.root.glob("ltp_log/pruned-*.img")
        names = subprocess.check_output(["debugfs", "-R", "ls /glibc/ltp/testcases/bin", copy],
                                        stderr=subprocess.DEVNULL)
        self.assertNotIn(b"alpha", names)
        self.assertIn(b"beta", names)
        self.assertEqual(image.read_bytes(), original)
