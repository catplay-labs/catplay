"""Source snapshots must contain real WIP code and exclude platform/download artifacts."""
import hashlib
import importlib.util
import json
from pathlib import Path
import subprocess
import tarfile
import tempfile
import unittest
ROOT=Path(__file__).resolve().parents[1]
SPEC=importlib.util.spec_from_file_location('p2l_source_bundle',ROOT/'scripts/p2l-source-bundle.py')
MODULE=importlib.util.module_from_spec(SPEC);SPEC.loader.exec_module(MODULE)

class SourceBundleTests(unittest.TestCase):
    def setUp(self):
        self.temp=tempfile.TemporaryDirectory(prefix='p2l-bundle-');self.addCleanup(self.temp.cleanup)
        self.root=Path(self.temp.name)/'repo';self.root.mkdir()
        self.git('init','-q')
        (self.root/'Cargo.toml').write_text('[workspace]\nmembers=["Carlife/app"]\n')
        (self.root/'Cargo.lock').write_text('version=4\n')
        (self.root/'LICENSE').write_text('source notice\n')
        (self.root/'Carlife/app/src').mkdir(parents=True)
        (self.root/'Carlife/app/src/lib.rs').write_text('pub fn initial() {}\n')
        self.git('add','.');self.git('-c','user.name=Snapshot Test','-c','user.email=snapshot@example.invalid','commit','-qm','base')
    def git(self,*args): return subprocess.check_output(['git','-C',str(self.root),*args])
    def snapshot(self,name='source'):
        out=Path(self.temp.name)/(name+'.tar.gz');manifest=Path(self.temp.name)/(name+'.json')
        record=MODULE.snapshot(self.root,out,manifest,True)
        with tarfile.open(out) as archive: names=archive.getnames(); contents={item.name:archive.extractfile(item).read() for item in archive.getmembers() if item.isfile()}
        return out,record,names,contents
    def test_wip_and_assets_included_cache_and_root_untracked_noise_excluded(self):
        (self.root/'Carlife/app/src/lib.rs').write_text('pub fn changed() {}\n')
        (self.root/'Carlife/app/src/new.rs').write_text('pub const VALUE:u8=1;\n')
        for name in ('Carlife/platform/build/cache.bin','Carlife/platform/README.md','Carlife/app/target/binary','build/huge','target/app','out/image'):
            path=self.root/name;path.parent.mkdir(parents=True,exist_ok=True);path.write_bytes(b'artifact')
        (self.root/'.env').write_text('not application source\n')
        archive,record,names,contents=self.snapshot()
        self.assertIn('LICENSE',names);self.assertIn('Carlife/app/src/new.rs',names)
        self.assertEqual(contents['Carlife/app/src/lib.rs'],b'pub fn changed() {}\n')
        self.assertEqual(len(names),5)
        self.assertEqual(record['snapshot_kind'],'git-working-tree')
        self.assertEqual(record['archive_sha256'],hashlib.sha256(archive.read_bytes()).hexdigest())
    def test_normalized_archive_is_repeatable_and_content_changes_hash(self):
        first,record,_,_=self.snapshot('first')
        second,again,_,_=self.snapshot('second')
        self.assertEqual(first.read_bytes(),second.read_bytes())
        self.assertEqual(record,again)
        (self.root/'Carlife/app/src/lib.rs').write_text('pub fn different() {}\n')
        _,changed,_,_=self.snapshot('changed')
        self.assertNotEqual(record['source_fingerprint_sha256'],changed['source_fingerprint_sha256'])
    def test_worktree_deletion_is_reflected_and_external_symlink_rejected(self):
        (self.root/'LICENSE').unlink()
        _,_,names,_=self.snapshot()
        self.assertNotIn('LICENSE',names)
        (self.root/'Carlife/app/src/escape').symlink_to('/etc/hosts')
        with self.assertRaisesRegex(ValueError,'escapes allowed tree'): self.snapshot('invalid')
    def test_official_archive_metadata_bundle_needs_no_git(self):
        root=Path(self.temp.name)/'archive';root.mkdir()
        (root/'Cargo.toml').write_text('[workspace]\nmembers=[]\n');(root/'Cargo.lock').write_text('version=4\n')
        record=MODULE.snapshot(root,Path(self.temp.name)/'upstream.tar.gz',Path(self.temp.name)/'upstream.json',False)
        self.assertIsNone(record['git_head']);self.assertEqual(record['snapshot_kind'],'verified-upstream-archive')

if __name__=='__main__':unittest.main()
