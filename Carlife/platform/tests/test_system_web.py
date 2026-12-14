"""Apply the real external patch and run its Linux Web executable with isolated Unix peers."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import unittest

ROOT=Path(__file__).resolve().parents[1]
FIRMWARE=Path(os.environ.get('P2L_TEST_FIRMWARE',ROOT/'build/src/catplay-firmware'))
SOURCE=FIRMWARE/'meta-carlinkit/recipes-bsp/carlinkit-otalib'
PATCH=ROOT/'yocto/meta-p2l/recipes-bsp/carlinkit-otalib/files/0001-web-add-independent-system-entry-and-CarLife-Unix-bridge.patch'

def patched(destination):
    shutil.copytree(SOURCE,destination)
    result=subprocess.run(['patch','--fuzz=0','--batch','-p1','-i',str(PATCH)],cwd=destination,text=True,capture_output=True)
    if result.returncode: raise RuntimeError(result.stdout+result.stderr)
    return destination

@unittest.skipUnless(SOURCE.exists(),'Pinned official firmware source is required')
class WebPatchTests(unittest.TestCase):
    def test_patch_applies_exactly_and_pure_entry_excludes_flash(self):
        with tempfile.TemporaryDirectory(prefix='p2l-web-patch-') as directory:
            tree=patched(Path(directory)/'source')
            main=(tree/'src/p2l_web_main.rs').read_text()
            self.assertNotIn('carlinkit_otalib::',main)
            self.assertNotIn('Flash::',main)
            self.assertNotIn('Hwid::',main)
            self.assertNotIn('BootUltra',main)
            self.assertIn('server.run_foreground()',main)
            self.assertEqual((tree/'src/main.rs').read_bytes(),(SOURCE/'src/main.rs').read_bytes())
            self.assertEqual((tree/'src/web/props.rs').read_bytes(),(SOURCE/'src/web/props.rs').read_bytes())

@unittest.skipUnless(sys.platform=='linux' and SOURCE.exists(),'Linux plus pinned firmware and cached libc1 alpha required')
class WebIOTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.temp=tempfile.TemporaryDirectory(prefix='p2l-web-io-')
        cls.root=Path(cls.temp.name)
        tree=patched(cls.root/'source')
        # Test-only path substitution; all production HTTP/IO functions remain unchanged.
        module=tree/'src/web/p2l.rs'
        cls.backend=cls.root/'backend.sock'
        cls.helper=cls.root/'app-control'
        cls.helper.write_text('#!/usr/bin/python3\nimport json,sys\nprint(json.dumps({"ok":True,"state":"stopped","command":sys.argv[1]},separators=(",",":")))\n')
        cls.helper.chmod(0o755)
        s=module.read_text().replace('/run/p2l/carlife-web.sock',str(cls.backend)).replace('/usr/sbin/p2l-app',str(cls.helper))
        s=s.replace('/run/p2l/app.log',str(cls.root/'app.log'))
        module.write_text(s)
        props=tree/'src/web/props.rs'
        cls.defs=cls.root/'props.tsv';cls.values=cls.root/'values.tsv'
        cls.defs.write_text('enabled\tbool\t-\ttrue\n')
        s=props.read_text().replace('/etc/carlinkit/props.tsv',str(cls.defs)).replace('/tmp/carlinkit-props.tsv',str(cls.values));props.write_text(s)
        # Isolated manifest compiles the exact new entry + patched Web + original SmallFd.
        # Full OE package/ARM linkage remains a later image build, not claimed by this check.
        (tree/'Cargo.toml').write_text('[package]\nname="p2l-web-io-check"\nversion="0.1.0"\nedition="2024"\n[workspace]\n[dependencies]\nlibc="=1.0.0-alpha.4"\n[profile.release]\npanic="abort"\nlto=true\nopt-level="z"\ncodegen-units=1\n[[bin]]\nname="p2l-system-web"\npath="src/p2l_web_main.rs"\n')
        (tree/'src/lib.rs').unlink()
        env={**os.environ,'CARGO_TARGET_DIR':str(cls.root/'target'),'RUSTFLAGS':'-C link-arg=-lc'}
        result=subprocess.run(['cargo','build','--offline','--release','--bin','p2l-system-web','--manifest-path',str(tree/'Cargo.toml')],env=env,text=True,capture_output=True)
        if result.returncode: raise RuntimeError(result.stdout+result.stderr)
        cls.binary=cls.root/'target/release/p2l-system-web'
        strings=subprocess.run(['strings',str(cls.binary)],check=True,capture_output=True).stdout
        for forbidden in (b'/dev/mtd',b'/dev/mem',b'flash_nosign',b'Performing softbrick'):
            if forbidden in strings: raise AssertionError('Flash path leaked into Web binary: '+repr(forbidden))

    @classmethod
    def tearDownClass(cls): cls.temp.cleanup()
    def setUp(self):
        if self.backend.exists(): self.backend.unlink()
        probe=socket.socket();probe.bind(('127.0.0.1',0));self.port=probe.getsockname()[1];probe.close()
        self.log=(self.root/'web.log').open('wb')
        self.process=subprocess.Popen([str(self.binary),str(self.port)],stdout=self.log,stderr=self.log)
        end=time.monotonic()+3
        while time.monotonic()<end:
            try:
                with socket.create_connection(('127.0.0.1',self.port),timeout=.1): break
            except OSError:
                if self.process.poll() is not None: self.fail((self.root/'web.log').read_text())
                time.sleep(.02)
        else: self.fail('Web listener did not start')
        self.threads=[];self.thread_errors=[]
    def tearDown(self):
        self.process.terminate();self.process.wait(timeout=3);self.log.close()
        for thread in self.threads:
            thread.join(timeout=4)
            self.assertFalse(thread.is_alive(),'backend thread did not exit')
        if self.thread_errors: raise self.thread_errors[0]
    def request(self,data,timeout=4):
        with socket.create_connection(('127.0.0.1',self.port),timeout=timeout) as client:
            client.sendall(data)
            result=bytearray()
            while True:
                block=client.recv(65536)
                if not block: return bytes(result)
                result.extend(block)
    def get(self,path): return self.request(f'GET {path} HTTP/1.1\r\nHost: box\r\nConnection: close\r\n\r\n'.encode())
    def backend_once(self,handler):
        server=socket.socket(socket.AF_UNIX,socket.SOCK_STREAM);server.bind(str(self.backend));server.listen(1);server.settimeout(4)
        def serve():
            try:
                with server:
                    client,_=server.accept()
                    with client: handler(client)
            except Exception as error: self.thread_errors.append(error)
        thread=threading.Thread(target=serve,daemon=True);thread.start();self.threads.append(thread)
    @staticmethod
    def read_request(client):
        received=bytearray()
        while b'\r\n\r\n' not in received: received.extend(client.recv(4096))
        head,body=received.split(b'\r\n\r\n',1)
        length=next((int(line.split(b':',1)[1]) for line in head.split(b'\r\n') if line.lower().startswith(b'content-length:')),0)
        while len(body)<length: body.extend(client.recv(min(4096,length-len(body))))
        return bytes(head)+b'\r\n\r\n'+bytes(body)
    def test_official_pages_and_property_api_remain(self):
        root=self.get('/')
        self.assertIn(b'200 OK',root);self.assertIn(b'href="/carlife/"',root);self.assertIn(b'href="/system/"',root)
        self.assertIn(b'\"name\":\"enabled\"',self.get('/props'))
        updated=self.request(b'PUT /prop/enabled HTTP/1.1\r\nHost: box\r\nContent-Length: 5\r\n\r\nfalse')
        self.assertIn(b'200 OK',updated)
        self.assertTrue(self.get('/prop/enabled').endswith(b'false'))
        self.assertIn(b'200 OK',self.get('/system/'))
        self.assertIn(b'uptime:',self.get('/system/api/status'))
        # A missing name keeps the official 404 API behavior.
        self.assertIn(b'404 Not Found',self.get('/prop/missing'))
    def test_absent_backend_503_system_control_still_works(self):
        self.assertIn(b'503 Service Unavailable',self.get('/carlife/'))
        self.assertIn(b'200 OK',self.get('/system/api/app/status'))
        response=self.request(b'POST /system/api/app/restart HTTP/1.1\r\nHost: box\r\nX-P2L-Control: 1\r\nContent-Length: 0\r\n\r\n')
        self.assertIn(b'202 Accepted',response);self.assertIn(b'"command":"restart"',response)
        self.assertIn(b'400 Bad Request',self.request(b'POST /system/api/app/stop HTTP/1.1\r\nHost: box\r\n\r\n'))
    def test_large_binary_request_and_response_are_exact_and_path_not_rewritten(self):
        body=bytes(range(256))*400
        request=b'POST /carlife/api/config?raw=1 HTTP/1.1\r\nHost: box\r\nX-Trace: unchanged\r\nContent-Length: '+str(len(body)).encode()+b'\r\n\r\n'+body
        payload=bytes(range(256))*4096
        response=b'HTTP/1.1 200 OK\r\nContent-Length: '+str(len(payload)).encode()+b'\r\nConnection: close\r\n\r\n'+payload
        captured=[]
        def backend(client):
            captured.append(self.read_request(client))
            for pos in range(0,len(response),3071): client.sendall(response[pos:pos+3071])
        self.backend_once(backend)
        received=self.request(request)
        self.assertEqual(hashlib.sha256(received).digest(),hashlib.sha256(response).digest())
        self.assertEqual(captured,[request])
    def test_hung_backend_times_out_without_losing_recovery(self):
        def backend(client): self.read_request(client);time.sleep(10.3)
        self.backend_once(backend)
        started=time.monotonic()
        self.assertIn(b'503 Service Unavailable',self.request(b'GET /carlife/ HTTP/1.1\r\nHost: box\r\n\r\n',timeout=12))
        self.assertLess(time.monotonic()-started,11)
        self.assertIn(b'200 OK',self.get('/system/'))
        self.assertIn('proxy /carlife/',(self.root/'web.log').read_text())
    def test_normal_five_second_diagnostic_waits_for_its_first_response(self):
        response=b'HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\ndone'
        def backend(client):
            self.read_request(client);time.sleep(5);client.sendall(response)
        self.backend_once(backend)
        received=self.request(b'GET /carlife/api/diag/record_ch5.wav HTTP/1.1\r\nHost: box\r\nContent-Length: 0\r\n\r\n',timeout=7)
        self.assertEqual(received,response)
    def test_partial_response_is_not_followed_by_second_http_response(self):
        def backend(client):
            self.read_request(client);client.sendall(b'HTTP/1.1 200 OK\r\nContent-Length: 999\r\n\r\npartial');time.sleep(2.3)
        self.backend_once(backend)
        response=self.get('/carlife/export')
        self.assertEqual(response.count(b'HTTP/1.1'),1)
        self.assertNotIn(b'503 Service Unavailable',response)
        self.assertIn(b'200 OK',self.get('/system/api/app/status'))
    def test_framing_errors_do_not_reach_backend(self):
        for headers in (b'Content-Length: 1\r\nContent-Length: 1',b'Transfer-Encoding: chunked',b'Content-Length: nope'):
            with self.subTest(headers=headers):
                response=self.request(b'POST /carlife/api/config HTTP/1.1\r\n'+headers+b'\r\n\r\n')
                self.assertIn(b'400 Bad Request',response)
    def test_bounded_logs_and_helper_failure_do_not_break_system_page(self):
        (self.root/'app.log').write_bytes(b'current\n')
        (self.root/'app.log.1').write_bytes(b'old\n')
        self.assertIn(b'old\ncurrent\n',self.get('/system/api/logs'))
        self.helper.rename(self.root/'app-control.saved')
        try:
            self.assertIn(b'503 Service Unavailable',self.get('/system/api/app/status'))
            self.assertIn(b'200 OK',self.get('/system/'))
        finally: (self.root/'app-control.saved').rename(self.helper)

if __name__=='__main__': unittest.main(verbosity=2)
