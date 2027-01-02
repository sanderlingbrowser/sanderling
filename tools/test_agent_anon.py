import base64
import unittest

from agent_anon import digest, maps


def mapping(name='', size=64, flags='rd wr', perms='rw-p', anon=12):
    return f"""1000-2000 {perms} 00000000 00:00 0 {name}
Size: {size} kB
Pss: 16 kB
Anonymous: {anon} kB
VmFlags: {flags}
"""


class AnonymousTests(unittest.TestCase):
    def test_separate_proportional_and_anonymous_counts(self):
        regions = (mapping('/usr/lib/libgallium.so', anon=4) + mapping('[heap]') +
                   mapping('[stack]') + mapping(perms='rwxp') + mapping('/lib/libLLVM.so', anon=0))
        totals, top = maps(regions.splitlines())
        self.assertEqual(totals, dict(pss=80, driver_pss=32, file_cow=4,
                                      libc_heap=12, special=12, executable=12,
                                      libc_heap_pss=16, executable_pss=16))
        self.assertEqual(top, [])

    def test_reservation_requires_both_size_and_noreserve(self):
        large = 512 * 1024 * 1024
        regions = (mapping(size=large, flags='rd nr') + mapping(size=large) +
                   mapping(flags='rd nr') + mapping('[anon:arena]'))
        totals, top = maps(regions.splitlines())
        self.assertEqual(totals, dict(pss=64, large_reservation=12, other_anon=36,
                                      large_reservation_pss=16, other_anon_pss=48))
        self.assertEqual(top, [(64, 24), (large, 12)])

    def test_capture_checks(self):
        def image(value):
            return [{'type': 'image', 'data': base64.b64encode(value).decode()}]
        with self.assertRaises(RuntimeError):
            digest([{'type': 'text'}])
        with self.assertRaises(RuntimeError):
            digest(image(b'short'))
        self.assertNotEqual(digest(image(b'a' * 800)), digest(image(b'b' * 800)))
