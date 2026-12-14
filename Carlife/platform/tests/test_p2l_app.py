"""Compile and exercise the real Linux application owner, with a fake app and USB peer."""
import json
import os
from pathlib import Path
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time
import unittest

ROOT = Path(__file__).resolve().parents[1]

@unittest.skipUnless(sys.platform == 'linux', 'Linux process/socket semantics; run in the documented check container')
class AppOwnerFixture(unittest.TestCase):
    business = False
    persistent_ready = False

    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix='p2l-app-test-')
        self.root = Path(self.temp.name)
        self.binary = self.root / 'p2l-app'
        self.app = self.root / 'app'
        self.app.write_text('#!/usr/bin/python3\nimport os,signal,time\nfrom pathlib import Path\n'
            'mode=Path(__file__).with_name("mode").read_text()\n'
            'if mode=="hung": signal.signal(signal.SIGTERM,signal.SIG_IGN)\n'
            'print("READY",os.getpid(),flush=True)\n'
            'if mode=="noisy": os.write(1,b"x"*300000)\n'
            'if mode=="crash-noisy": os.write(1,b"x"*1048576+b"FINAL-ERROR-TAIL\\n"); raise SystemExit(7)\n'
            'while True: time.sleep(1)\n')
        self.app.chmod(0o755)
        (self.root / 'mode').write_text('normal')
        subprocess.run(['cc', '-std=c11', '-Wall', '-Wextra', '-Werror',
                        '-DAPP_EXEC='+json.dumps(str(self.app)), '-DSTATE_DIR='+json.dumps(str(self.root)),
                        '-DBUSINESS_MARKER='+json.dumps(str(self.root / 'business')),
                        '-DDIAGNOSTIC_DIR='+json.dumps(str(self.root/'diagnostics')),
                        str(ROOT / 'tools/p2l-app/p2l_app.c'), '-o', str(self.binary)], check=True)
        self.usb = socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM)
        self.usb.bind(str(self.root / 'usb-manager.sock'))
        self.usb.settimeout(.1)
        self.usb_ok = True
        self.hold_next = False
        self.held_peer = None
        self.usb_events = []
        self.running = True
        self.thread_error = None
        def respond():
            try:
                while self.running:
                    try: data, peer = self.usb.recvfrom(128)
                    except socket.timeout: continue
                    self.usb_events.append((time.monotonic(), data))
                    if self.hold_next:
                        self.hold_next = False
                        self.held_peer = peer
                        continue
                    self.usb.sendto(json.dumps({'ok':self.usb_ok},separators=(',',':')).encode(),peer)
            except Exception as error:
                self.thread_error = error
        self.thread = threading.Thread(target=respond, daemon=True)
        self.thread.start()
        if self.business: (self.root / 'business').touch()
        if self.persistent_ready:
            (self.root / 'persist-ready').touch()
            (self.root / 'network-ready').touch()
        self.output = (self.root / 'supervisor.log').open('wb')
        self.process = subprocess.Popen([str(self.binary), '--supervise'], stdout=self.output, stderr=self.output)
        self.wait_for(lambda: (self.root / 'app-control.sock').exists())
        self.wait_for(lambda: not self.command('status')['usb_reset_pending'])

    def tearDown(self):
        self.running = False
        self.thread.join(timeout=2)
        if self.process.poll() is None:
            self.process.terminate()
            self.process.wait(timeout=8)
        self.usb.close()
        self.output.close()
        if self.thread_error: raise self.thread_error
        self.temp.cleanup()

    def wait_for(self, predicate, timeout=5):
        end=time.monotonic()+timeout
        while time.monotonic()<end:
            value=predicate()
            if value: return value
            if self.process.poll() is not None: self.fail((self.root/'supervisor.log').read_text())
            time.sleep(.03)
        self.fail('timed out waiting for app owner state: '+(self.root/'supervisor.log').read_text())

    def command(self, command):
        result=subprocess.run([str(self.binary), command],check=True,capture_output=True,timeout=2)
        return json.loads(result.stdout)
    def start(self):
        self.assertTrue(self.command('start')['ok'])
        return self.wait_for(lambda: (s if (s:=self.command('status'))['state']=='running' else None))['pid']


class AppOwnerTests(AppOwnerFixture):
    def test_start_stop_and_single_owner(self):
        self.assertEqual(self.command('status')['state'],'stopped')
        pid=self.start()
        self.assertEqual(self.command('start')['pid'],pid)
        duplicate=subprocess.run([str(self.binary),'--supervise'],capture_output=True,timeout=2)
        self.assertNotEqual(duplicate.returncode,0)
        self.assertIn(b'lock single app supervisor',duplicate.stderr)
        self.command('stop')
        self.wait_for(lambda: self.command('status')['state']=='stopped')
        self.assertFalse(self.command('status')['desired_running'])
    def test_crash_restores_usb_before_restart(self):
        pid=self.start(); count=len(self.usb_events)
        os.kill(pid,signal.SIGKILL)
        new=self.wait_for(lambda: (s if (s:=self.command('status'))['pid'] not in (0,pid) else None))
        self.assertGreater(len(self.usb_events),count)
        self.assertEqual(new['last_exit'],137)
        self.assertFalse(new['usb_reset_pending'])
        self.assertEqual(new['generation'],2)
        self.assertEqual(new['crash_count'],1)
        self.assertGreater(new['started_monotonic_ms'],new['exited_monotonic_ms'])
    def test_failed_usb_reset_blocks_start_but_keeps_control_responsive(self):
        self.usb_ok=False
        self.command('start')
        self.wait_for(lambda:self.command('status')['usb_reset_pending'])
        self.assertEqual(self.command('status')['pid'],0)
        self.command('stop')
        self.assertFalse(self.command('status')['desired_running'])
        self.usb_ok=True
        self.wait_for(lambda:not self.command('status')['usb_reset_pending'])
        self.assertEqual(self.command('status')['pid'],0)
    def test_timed_out_usb_reply_address_cannot_complete_new_attempt(self):
        self.hold_next=True
        self.command('start')
        self.wait_for(lambda:self.held_peer is not None)
        self.usb_ok=False
        count=len(self.usb_events)
        self.wait_for(lambda:len(self.usb_events)>count,timeout=5)
        with self.assertRaises(ConnectionRefusedError):
            self.usb.sendto(b'{"ok":true}',self.held_peer)
        self.assertEqual(self.command('status')['pid'],0)
        self.assertTrue(self.command('status')['usb_reset_pending'])
        self.usb_ok=True
        self.wait_for(lambda:self.command('status')['pid']>0,timeout=5)

    def test_hung_application_escalation_and_restart(self):
        (self.root/'mode').write_text('hung')
        pid=self.start()
        self.wait_for(lambda:b'READY' in (self.root/'app.log').read_bytes())
        self.command('restart')
        self.wait_for(lambda: self.command('status')['pid'] not in (0,pid),timeout=9)
        self.assertIn('escalating to SIGKILL',(self.root/'supervisor.log').read_text())
    def test_logs_are_bounded_and_available_after_exit(self):
        (self.root/'mode').write_text('noisy')
        self.start()
        self.wait_for(lambda:(self.root/'app.log.1').exists())
        self.command('stop')
        self.wait_for(lambda:self.command('status')['state']=='stopped')
        for name in ('app.log','app.log.1'): self.assertLessEqual((self.root/name).stat().st_size,65536)
    def test_crash_output_drains_to_eof_before_pipe_is_replaced(self):
        (self.root/'mode').write_text('crash-noisy')
        self.assertTrue(self.command('start')['ok'])
        self.wait_for(lambda:b'FINAL-ERROR-TAIL' in (self.root/'app.log').read_bytes())
        self.command('stop')
        self.wait_for(lambda:self.command('status')['state']=='stopped')
        self.assertIn(b'FINAL-ERROR-TAIL',(self.root/'app.log').read_bytes())

    def test_missing_executable_rejected_without_enabling(self):
        self.app.unlink()
        response=self.command('start')
        self.assertFalse(response['ok'])
        self.assertEqual(response['errno'],2)
        self.assertFalse(response['desired_running'])
    def test_supervisor_death_terminates_owned_application(self):
        pid=self.start()
        self.wait_for(lambda:b'READY' in (self.root/'app.log').read_bytes())
        self.process.kill();self.process.wait(timeout=2)
        end=time.monotonic()+2
        while time.monotonic()<end:
            path=Path('/proc')/str(pid)/'stat'
            if not path.exists() or path.read_text().split()[2]=='Z': return
            time.sleep(.02)
        self.fail('application survived supervisor death')

class BusinessAutostartTests(AppOwnerFixture):
    business = True
    persistent_ready = True

    def test_unexpected_exit_is_saved_without_any_web_consumer(self):
        pid=self.wait_for(lambda: self.command('status')['pid'])
        os.kill(pid,signal.SIGKILL)
        record=self.root/'diagnostics/app-last-exit.json'
        self.wait_for(record.exists)
        summary=json.loads(record.read_text())
        self.assertEqual(summary['pid'],pid)
        self.assertEqual(summary['last_exit'],137)
        self.assertEqual(summary['generation'],1)
        self.assertEqual(record.stat().st_mode & 0o777,0o600)
        next_pid=self.wait_for(lambda: (s if (s:=self.command('status'))['pid'] not in (0,pid) else None))['pid']
        os.kill(next_pid,signal.SIGKILL)
        previous=self.root/'diagnostics/app-previous-exit.json'
        self.wait_for(previous.exists)
        self.assertEqual(json.loads(previous.read_text())['pid'],pid)
        self.assertEqual(json.loads(record.read_text())['pid'],next_pid)

    def test_missing_network_keeps_controls_usable_and_delays_business(self):
        self.command('stop')
        self.wait_for(lambda: self.command('status')['state']=='stopped')
        (self.root/'network-ready').unlink()
        self.command('start')
        state=self.command('status')
        self.assertEqual(state['state'],'waiting_network')
        self.assertEqual(state['pid'],0)
        (self.root/'network-ready').touch()
        self.wait_for(lambda: self.command('status')['pid']>0)

    def test_business_autostarts_after_usb_baseline_and_stop_remains_stopped(self):
        state = self.wait_for(lambda: (s if (s:=self.command('status'))['pid'] > 0 else None))
        self.assertTrue(state['desired_running'])
        self.assertTrue(self.usb_events)
        log = (self.root / 'supervisor.log').read_text()
        self.assertLess(log.index('USB baseline restored'), log.index('application started'))
        self.command('stop')
        self.wait_for(lambda: self.command('status')['state'] == 'stopped')
        self.assertFalse(self.command('status')['desired_running'])
        self.assertFalse((self.root/'diagnostics/app-last-exit.json').exists())


class BusinessPersistFailureTests(AppOwnerFixture):
    business = True

    def test_missing_persistence_blocks_autostart_and_manual_start(self):
        self.assertEqual(self.command('status')['state'], 'stopped')
        for action in ('start', 'restart'):
            response = self.command(action)
            self.assertFalse(response['ok'])
            self.assertFalse(response['desired_running'])
            self.assertEqual(response['pid'], 0)
        self.assertIn('persistent state not ready', (self.root / 'supervisor.log').read_text())


if __name__=='__main__': unittest.main(verbosity=2)
