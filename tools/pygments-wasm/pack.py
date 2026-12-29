"""Packs what Pygments needs of Python, compiled, into one file: `python.zip`.

Usage: pack.py LIBRARY PYGMENTS OUTPUT
"""

import marshal
import pathlib
import sys
import zipfile

# Modules that Python starts with, that `highlight.py` and Pygments load, and what those load.
LIBRARY = """
__future__ _collections_abc _py_abc _weakrefset abc argparse ast bisect codecs collections contextlib
copy copyreg datetime _pydatetime dis enum fnmatch functools genericpath gettext glob heapq html importlib
inspect io json keyword linecache locale math opcode _opcode_metadata operator os posixpath pathlib
random re reprlib runpy shutil signal stat string struct subprocess textwrap threading token tokenize
traceback types typing unicodedata urllib warnings weakref zipimport zipfile _colorize hashlib time
""".split()
SKIPPED = ("test", "tests", "__pycache__")


def compiled(source: bytes, name: str) -> bytes:
    """Contents of a `.pyc` file that Python takes without a look at the source."""
    code = compile(source, name, "exec", dont_inherit=True, optimize=2)
    magic = __import__("importlib.util").util.MAGIC_NUMBER
    return magic + (1).to_bytes(4, "little") + bytes(8) + marshal.dumps(code)


def main() -> None:
    library, pygments, output = map(pathlib.Path, sys.argv[1:])
    here = pathlib.Path(__file__).parent
    files = {"__main__.py": here / "highlight.py"}
    for name in [*LIBRARY, "encodings"]:
        path = library / f"{name}.py"
        if path.exists():
            files[path.name] = path
        for path in (library / name).rglob("*.py"):
            files[path.relative_to(library).as_posix()] = path
    for path in pygments.rglob("*.py"):
        files[path.relative_to(pygments.parent).as_posix()] = path
    # Stored as it is, because it is sent with gzip as a whole.
    with zipfile.ZipFile(output, "w", zipfile.ZIP_STORED) as archive:
        for name, path in sorted(files.items()):
            if any(part in SKIPPED for part in path.parts):
                continue
            # The time of files in an archive is always the same.
            entry = zipfile.ZipInfo(name + "c")
            archive.writestr(entry, compiled(path.read_bytes(), name))


if __name__ == "__main__":
    main()
