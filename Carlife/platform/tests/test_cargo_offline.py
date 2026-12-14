"""Run the real cache preparation hook: use public caches, preserve generated Cargo config."""
from pathlib import Path
import tempfile
import textwrap
import unittest

ROOT=Path(__file__).resolve().parents[1]
CLASS=ROOT/'yocto/meta-p2l/classes/p2l-cargo-offline.bbclass'

class CargoCacheTests(unittest.TestCase):
    def prepare(self,source,target):
        text=CLASS.read_text();body=text.split('python p2l_seed_public_cargo_cache() {\n',1)[1].split('\n}',1)[0]
        values={'P2L_CARGO_CACHE_DIR':str(source),'CARGO_HOME':str(target),'PN':'catplay-p2l'}
        class Data:
            def getVar(self,name): return values[name]
        class BB:
            @staticmethod
            def fatal(message): raise RuntimeError(message)
        exec(compile(textwrap.dedent(body),str(CLASS),'exec'),{'d':Data(),'bb':BB})
    def test_copies_only_public_caches_and_preserves_class_config(self):
        with tempfile.TemporaryDirectory(prefix='p2l-cargo-cache-') as directory:
            root=Path(directory);source=root/'input';target=root/'home'
            for part in ('registry','git'):
                (source/part).mkdir(parents=True);(source/part/'entry').write_text('public dependency')
            (source/'credentials.toml').write_text('must not copy')
            (source/'config.toml').write_text('must not replace target linker')
            target.mkdir();(target/'config.toml').write_text('generated target linker')
            self.prepare(source,target)
            self.assertEqual((target/'config.toml').read_text(),'generated target linker')
            self.assertFalse((target/'credentials.toml').exists())
            self.assertEqual((target/'git/entry').read_text(),'public dependency')
            (target/'git/entry').write_text('recipe-local lock/change')
            self.assertEqual((source/'git/entry').read_text(),'public dependency')
            (source/'registry/new').write_text('newly prefetched dependency')
            self.prepare(source,target)
            self.assertTrue((target/'registry/new').exists())
    def test_missing_cache_is_explicit_not_online_fallback(self):
        with tempfile.TemporaryDirectory(prefix='p2l-cargo-cache-') as directory:
            root=Path(directory)
            with self.assertRaisesRegex(RuntimeError,'Prepare the public Cargo cache'): self.prepare(root/'missing',root/'home')
        text=CLASS.read_text()
        self.assertIn('export CARGO_NET_OFFLINE = "true"',text)
        self.assertIn('do_compile[network] = "0"',text)
        self.assertIn(' --offline --locked',text)

if __name__=='__main__':unittest.main()
