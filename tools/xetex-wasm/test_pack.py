"""Unit tests for tools/xetex-wasm/pack.py."""

import gzip
import json
import pathlib
import struct
import sys
import tempfile
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import pack  # noqa: E402


def write_file(base: pathlib.Path, rel: str, data: bytes) -> pathlib.Path:
    target = base / rel
    target.parent.mkdir(parents=True, exist_ok=True)
    target.write_bytes(data)
    return target


def read_blob_entries(blob_path: pathlib.Path) -> dict[str, bytes]:
    raw = gzip.decompress(blob_path.read_bytes())
    (header_len,) = struct.unpack_from("<I", raw, 0)
    header = json.loads(raw[4 : 4 + header_len].decode("utf-8"))
    offset = 4 + header_len
    result = {}
    for path, size in header:
        result[path] = raw[offset : offset + size]
        offset += size
    assert offset == len(raw)
    return result


class PackTests(unittest.TestCase):
    def test_max_blobs_merges_and_roundtrips(self):
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = pathlib.Path(tmp)
            root = tmp_path / "texmf-dist"
            out = tmp_path / "site"

            expected = {}
            for i in range(12):
                rel = f"tex/latex/pkg{i:02d}/pkg{i:02d}.sty"
                data = f"\\ProvidesPackage{{pkg{i:02d}}}\n".encode()
                write_file(root, rel, data)
                expected[rel] = data
            for i in range(8):
                rel = f"fonts/type1/public/demo/font{i:02d}.pfb"
                data = b"FONT" + bytes([i]) * 32
                write_file(root, rel, data)
                expected[rel] = data

            # Without merging, this produces 20 blobs; limit to 4.
            pack.main(["--root", str(root), "--max-blobs", "4", str(out)])

            index = json.loads((out / "index.json").read_text(encoding="utf-8"))
            self.assertLessEqual(len(index["blobs"]), 4)
            blobs_on_disk = list((out / "blobs").glob("*.gz"))
            self.assertEqual(len(blobs_on_disk), len(index["blobs"]))

            extracted = {}
            for directory, info in index["directories"].items():
                files = info["files"]
                blob_field = info["blob"]
                for i, name in enumerate(files):
                    blob_idx = blob_field if isinstance(blob_field, int) else blob_field[i]
                    blob_name = index["blobs"][blob_idx]
                    entries = read_blob_entries(out / "blobs" / f"{blob_name}.gz")
                    full = f"{directory}/{name}" if directory else name
                    self.assertIn(full, entries)
                    extracted[full] = entries[full]

            for rel, data in expected.items():
                self.assertEqual(extracted.get(rel), data)

    def test_strict_fallback_merge_respects_tight_max_blobs(self):
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = pathlib.Path(tmp)
            root = tmp_path / "texmf-dist"
            out = tmp_path / "site"

            for i in range(10):
                rel = f"tex/latex/big{i:02d}/big{i:02d}.sty"
                write_file(root, rel, b"x" * 200)

            # Force Pass 2 fallback heap merge by setting merge-limit smaller than two files.
            pack.main(
                [
                    "--root",
                    str(root),
                    "--max-blobs",
                    "3",
                    "--merge-limit",
                    "100",
                    str(out),
                ]
            )
            index = json.loads((out / "index.json").read_text(encoding="utf-8"))
            self.assertEqual(len(index["blobs"]), 3)

    def test_extra_dir_adds_and_overrides_packages(self):
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = pathlib.Path(tmp)
            root = tmp_path / "texmf-dist"
            extra_direct = tmp_path / "extra-direct"
            extra_nested = tmp_path / "extra-nested"
            out = tmp_path / "site"

            # Base TeX Live file that extra-direct should override.
            write_file(root, "tex/latex/base/oldpkg.sty", b"OLD VERSION\n")
            write_file(
                extra_direct,
                "tex/latex/base/oldpkg.sty",
                b"NEW VERSION\n\\RequirePackage{svjour3}\n",
            )
            # Missing class like svjour3.
            svjour = b"\\ProvidesClass{svjour3}\n"
            write_file(extra_direct, "tex/latex/svjour3/svjour3.cls", svjour)
            # Nested texmf/ layout with a custom font file.
            custom_font = b"OTTO" + b"\x00" * 16
            write_file(
                extra_nested,
                "texmf/fonts/opentype/custom/CustomFont.otf",
                custom_font,
            )

            pack.main(
                [
                    "--root",
                    str(root),
                    "--extra-dir",
                    str(extra_direct),
                    "--extra-dir",
                    str(extra_nested),
                    "--max-blobs",
                    "0",
                    str(out),
                ]
            )

            index = json.loads((out / "index.json").read_text(encoding="utf-8"))

            def lookup(path: str) -> tuple[int, bytes]:
                directory, _, name = path.rpartition("/")
                info = index["directories"][directory]
                pos = info["files"].index(name)
                blob_idx = info["blob"] if isinstance(info["blob"], int) else info["blob"][pos]
                entries = read_blob_entries(out / "blobs" / f"{index['blobs'][blob_idx]}.gz")
                return blob_idx, entries[path]

            oldpkg_blob, oldpkg_bytes = lookup("tex/latex/base/oldpkg.sty")
            svjour_blob, svjour_bytes = lookup("tex/latex/svjour3/svjour3.cls")
            _, font_bytes = lookup("fonts/opentype/custom/CustomFont.otf")

            self.assertEqual(oldpkg_bytes, b"NEW VERSION\n\\RequirePackage{svjour3}\n")
            self.assertEqual(svjour_bytes, svjour)
            self.assertEqual(font_bytes, custom_font)
            # oldpkg requires svjour3, so `needs` links them when in separate blobs.
            self.assertNotEqual(oldpkg_blob, svjour_blob)
            self.assertIn(svjour_blob, index["needs"].get(str(oldpkg_blob), []))

            packages_txt = (out / "licenses/PACKAGES.txt").read_text(encoding="utf-8")
            self.assertIn("--extra-dir", packages_txt)

    def test_deterministic_output(self):
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = pathlib.Path(tmp)
            root = tmp_path / "texmf-dist"
            out1 = tmp_path / "site1"
            out2 = tmp_path / "site2"

            for i in range(6):
                write_file(root, f"tex/latex/d{i}/d{i}.sty", f"content-{i}\n".encode())

            pack.main(["--root", str(root), "--max-blobs", "2", str(out1)])
            pack.main(["--root", str(root), "--max-blobs", "2", str(out2)])

            self.assertEqual(
                (out1 / "index.json").read_bytes(),
                (out2 / "index.json").read_bytes(),
            )


if __name__ == "__main__":
    unittest.main()
