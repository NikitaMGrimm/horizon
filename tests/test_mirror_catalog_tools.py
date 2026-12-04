"""tools/mirror's publishing tools take the previous catalog only from the signer's own record: never a
catalog the mirror answers with, whatever it is signed with."""
import base64
import hashlib
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

TOOLS = Path(__file__).resolve().parent.parent / "tools" / "mirror"
OBJECT = "https://github.com/horizon-rust/horizon-mods/releases/download/test-1.0.0/test-{}.hmod"


def run(tool, *args):
    return subprocess.run([sys.executable, "-I", str(TOOLS / tool), *map(str, args)], capture_output=True,
                          text=True)


class PublishingTools(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp())
        self.addCleanup(__import__("shutil").rmtree, self.tmp, True)
        self.key = self.tmp / "test.key"
        subprocess.run(["openssl", "genpkey", "-algorithm", "ed25519", "-outform", "DER", "-out", str(self.key)],
                       check=True, capture_output=True)
        public = subprocess.run(["openssl", "pkey", "-inform", "DER", "-in", str(self.key), "-pubout", "-outform",
                                 "DER"], check=True, capture_output=True).stdout[-32:]
        self.keys = self.tmp / "keys.txt"
        self.keys.write_text(base64.b64encode(public).decode() + "\n")
        self.keep = self.tmp / "keep"
        self.keep.mkdir()
        self.state = self.keep / "record"
        self.files = self.tmp / "files"
        self.files.mkdir()

    def objects(self, *names):
        tsv = self.tmp / "objects.tsv"
        lines = []
        for name in names:
            (self.files / name).write_bytes(f"mod {name}\n".encode())
            lines.append(f"{OBJECT.format(name)}\t{self.files / name}\n")
        tsv.write_text("".join(lines))
        return tsv

    def sign(self, catalog):
        message = self.tmp / "message"
        message.write_bytes(b"horizon mirror catalog v1\n" + Path(catalog).read_bytes())
        signature = self.tmp / "signature"
        subprocess.run(["openssl", "pkeyutl", "-sign", "-rawin", "-inkey", str(self.key), "-keyform", "DER", "-in",
                        str(message), "-out", str(signature)], check=True, capture_output=True)
        with open(f"{catalog}.sig", "a") as f:
            f.write(base64.b64encode(signature.read_bytes()).decode() + "\n")

    def make(self, stage, *args):
        return run("make_catalog.py", "--stage", stage, "--state", self.state, "--keys", self.keys, *args)

    def verify(self, catalog, *args):
        return run("verify_catalog.py", catalog, "--state", self.state, "--keys", self.keys, *args)

    def publish(self, name, *args):
        """A catalog made, signed, checked and recorded in `name`'s stage."""
        stage = self.tmp / name
        made = self.make(stage, *args)
        self.assertEqual(made.returncode, 0, made.stdout + made.stderr)
        self.sign(stage / "catalog.json")
        before = ["--first"] if "--first" in args else ["--previous", self.keep / "catalog.json"]
        checked = self.verify(stage / "catalog.json", "--stage", stage, *before, "--record")
        self.assertEqual(checked.returncode, 0, checked.stdout + checked.stderr)
        return stage

    def refused(self, result, text):
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn(text, result.stdout + result.stderr)

    def test_the_record_carries_the_seq_and_inherited_files(self):
        self.publish("one", "--first", "--objects", self.objects("a"))
        digest = hashlib.sha256((self.tmp / "one/catalog.json").read_bytes()).hexdigest()
        self.assertEqual(self.state.read_text(), f"1 {digest}\n")
        self.assertEqual((self.keep / "catalog.json").read_bytes(), (self.tmp / "one/catalog.json").read_bytes())
        two = self.publish("two", "--previous", self.keep / "catalog.json", "--objects", self.objects("b"))
        catalog = json.loads((two / "catalog.json").read_text())
        self.assertEqual(catalog["seq"], 2)
        self.assertEqual(sorted(o["url"] for o in catalog["objects"]), [OBJECT.format("a"), OBJECT.format("b")])
        # a's file was published with seq 1: listed, not staged again.
        self.assertFalse((two / "objects" / hashlib.sha256(b"mod a\n").hexdigest()).exists())
        self.assertIn("1 in the recorded previous catalog", self.verify(
            two / "catalog.json", "--stage", two, "--previous", self.keep / "catalog.json").stdout)
        # Recording it again changes nothing; another catalog at the recorded seq is refused.
        again = self.verify(two / "catalog.json", "--stage", two, "--previous", self.keep / "catalog.json", "--record")
        self.assertIn("recorded already", again.stdout)
        other = self.tmp / "other"
        self.make(other, "--previous", self.keep / "catalog.json", "--objects", self.objects("c"))
        doc = json.loads((other / "catalog.json").read_text())
        doc["seq"] = 2
        (other / "catalog.json").write_text(json.dumps(doc, indent=1) + "\n")
        self.sign(other / "catalog.json")
        self.refused(self.verify(other / "catalog.json", "--stage", other, "--previous", self.keep / "catalog.json",
                                 "--record"), "seq 2 is recorded with other bytes")
        # --seq only goes above the record.
        self.refused(self.make(self.tmp / "low", "--previous", self.keep / "catalog.json", "--seq", 2),
                     "--seq 2 is not above the recorded seq 2")

    def test_a_tampered_predecessor_is_refused(self):
        self.publish("one", "--first", "--objects", self.objects("a"))
        kept = self.keep / "catalog.json"
        doc = json.loads(kept.read_text())
        doc["objects"][0]["sha256"] = "0" * 64
        kept.write_text(json.dumps(doc, indent=1) + "\n")
        # The record names the tampered bytes, so only the signature can refuse them.
        self.state.write_text(f"1 {hashlib.sha256(kept.read_bytes()).hexdigest()}\n")
        self.refused(self.make(self.tmp / "two", "--previous", kept), "is not signed by a key in the list")
        self.refused(self.verify(self.tmp / "one/catalog.json", "--stage", self.tmp / "one", "--previous", kept),
                     "is not signed by a key in the list")

    def test_a_replayed_older_predecessor_is_refused(self):
        one = self.publish("one", "--first", "--objects", self.objects("a"))
        self.publish("two", "--previous", self.keep / "catalog.json", "--drop", "unused")
        # seq 1 is signed with a listed key, but the record says seq 2 was published since.
        made = self.make(self.tmp / "three", "--previous", one / "catalog.json")
        self.refused(made, "not the recorded seq 2")
        self.assertFalse((self.tmp / "three" / "catalog.json").exists())

    def test_a_missing_record_is_refused(self):
        one = self.publish("one", "--first", "--objects", self.objects("a"))
        self.state.unlink()
        self.refused(self.make(self.tmp / "two", "--previous", one / "catalog.json"), "no record at")
        self.refused(self.verify(one / "catalog.json", "--stage", one), "no record at")
        # --first never starts over on top of a record.
        self.state.write_text(f"1 {hashlib.sha256((one / 'catalog.json').read_bytes()).hexdigest()}\n")
        self.refused(self.make(self.tmp / "again", "--first"), "records seq 1 already")

    def test_an_unstaged_file_needs_the_recorded_predecessor(self):
        self.publish("one", "--first", "--objects", self.objects("a"))
        two = self.tmp / "two"
        self.assertEqual(self.make(two, "--previous", self.keep / "catalog.json", "--objects",
                                   self.objects("b")).returncode, 0)
        self.sign(two / "catalog.json")
        previous = ["--previous", self.keep / "catalog.json"]
        self.assertEqual(self.verify(two / "catalog.json", "--stage", two, *previous).returncode, 0)
        # Without the authenticated predecessor, a's file left out of the stage is not taken on trust.
        self.refused(self.verify(two / "catalog.json", "--stage", two), "neither staged nor in the recorded")
        # Nor is b's, which the predecessor doesn't list.
        (two / "objects" / hashlib.sha256(b"mod b\n").hexdigest()).unlink()
        self.refused(self.verify(two / "catalog.json", "--stage", two, *previous), "neither staged nor in the recorded")


if __name__ == "__main__":
    unittest.main()
