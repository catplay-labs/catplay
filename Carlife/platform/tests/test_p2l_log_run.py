"""Exercise the real Linux service logger independently of init/hardware."""
import json
from pathlib import Path
import os
import signal
import subprocess
import sys
import tempfile
import time
import unittest

ROOT=Path(__file__).resolve().parents[1]

@unittest.skipUnless(sys.platform=='linux','requires Linux process ownership')
class LogRunTests(unittest.TestCase):
    def setUp(self):
        self.tmp=tempfile.TemporaryDirectory(prefix='p2l-log-test-')
        self.path=Path(self.tmp.name)
        self.binary=self.path/'p2l-log-run'
        subprocess.run(['cc','-std=c11','-Wall','-Wextra','-Werror','-DLOG_DIR='+json.dumps(str(self.path/'logs')),str(ROOT/'tools/p2l-log-run/p2l_log_run.c'),'-o',str(self.binary)],check=True)
    def tearDown(self): self.tmp.cleanup()
    def test_output_rotation_exit_code_and_allowlist(self):
        result=subprocess.run([str(self.binary),'web',sys.executable,'-c','import os;os.write(1,b"x"*1048576);print("FINAL-ERROR-TAIL");raise SystemExit(7)'],capture_output=True,timeout=4)
        self.assertEqual(result.returncode,7,result.stderr)
        for name in ('web.log','web.log.1'):
            self.assertLessEqual((self.path/'logs'/name).stat().st_size,65536)
        self.assertIn(b'FINAL-ERROR-TAIL',(self.path/'logs/web.log').read_bytes())
        invalid=subprocess.run([str(self.binary),'../evil','/bin/true'],capture_output=True)
        self.assertEqual(invalid.returncode,2)
    def test_signal_reaches_service_and_preserves_output(self):
        child=subprocess.Popen([str(self.binary),'adb',sys.executable,'-u','-c','import time;print("ready");time.sleep(30)'],stderr=subprocess.PIPE)
        try:
            end=time.monotonic()+3
            while time.monotonic()<end:
                log=self.path/'logs/adb.log'
                if log.exists() and b'ready' in log.read_bytes(): break
                time.sleep(.02)
            else: self.fail('service did not produce log')
            child.terminate()
            self.assertEqual(child.wait(timeout=3),128+signal.SIGTERM)
        finally:
            if child.poll() is None: child.kill();child.wait()
            child.stderr.close()

if __name__=='__main__': unittest.main()
