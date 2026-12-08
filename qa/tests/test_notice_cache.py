"""A pinned license blob is published once, never replaced underneath a reader."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
from hashlib import sha1
from pathlib import Path
import runpy
import tempfile
import threading
import unittest

PACK = runpy.run_path(str(Path(__file__).resolve().parents[1] / 'package-windows-preview.py'))
DATA = b'QA notice cache fixture\n'
BLOB = sha1(f'blob {len(DATA)}\0'.encode() + DATA).hexdigest()


class NoticeCache(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.cache = Path(tmp.name)
        self.target = self.cache / (BLOB + '.txt')

    def load(self, fetch):
        return PACK['cached_notice'](self.cache, BLOB, fetch)

    def test_concurrent_misses_publish_complete_verified_bytes(self):
        barrier = threading.Barrier(5)

        def fetch():
            barrier.wait(timeout=10)
            return DATA

        with ThreadPoolExecutor(5) as pool:
            self.assertEqual(list(pool.map(lambda _: self.load(fetch), range(5))), [DATA] * 5)
        self.assertEqual(list(self.cache.iterdir()), [self.target])
        self.assertEqual(self.load(lambda: self.fail('warm cache must be offline')), DATA)

    def test_another_writer_wins_while_its_file_is_open(self):
        with ExitStack() as cleanup:
            def fetch():
                self.target.write_bytes(DATA)
                reader = cleanup.enter_context(self.target.open('rb'))
                return reader.read()

            self.assertEqual(self.load(fetch), DATA)
        self.assertEqual(list(self.cache.iterdir()), [self.target])

    def test_corrupt_download_or_cached_winner_fails_closed(self):
        with self.assertRaises(ValueError):
            self.load(lambda: b'wrong download')
        self.assertEqual(list(self.cache.iterdir()), [])

        def racing_fetch():
            self.target.write_bytes(b'wrong winner')
            return DATA

        with self.assertRaises(ValueError):
            self.load(racing_fetch)
        with self.assertRaises(ValueError):
            self.load(lambda: self.fail('do not silently repair a corrupt cache'))
        self.assertEqual(self.target.read_bytes(), b'wrong winner')
        self.assertEqual(list(self.cache.iterdir()), [self.target])
