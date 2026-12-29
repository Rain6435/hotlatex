"""Runs the calls of `pygmentize` that a pass of TeX has left open.

The standard input is a JSON object with a job for each result file. Text stands for bytes, with one
character for each. A result starts with the exit status in a line of its own, and goes on with the
output, or with what went wrong.
"""

import builtins
import io
import json
import sys

import pygments.cmdline
import pygments.lexers
import pygments.plugin


class Terminal:
    """Standard output or error, of which programs also use the `buffer`."""

    encoding = "utf-8"

    def __init__(self):
        self.buffer = io.BytesIO()

    def write(self, text):
        self.buffer.write(text.encode("utf-8", "replace"))

    def flush(self):
        pass


# There are no installed packages to look for.
pygments.plugin.iter_entry_points = lambda group: []


def run(job):
    files = {name: text.encode("latin-1") for name, text in job["files"].items()}

    def open_file(name, mode="r", **options):
        if name not in files:
            raise FileNotFoundError(2, "No such file", name)
        contents = io.BytesIO(files[name])
        return contents if "b" in mode else io.TextIOWrapper(contents, encoding="utf-8")

    # Only these two modules open files that a call names.
    pygments.cmdline.open = pygments.lexers.open = open_file
    terminal, errors = Terminal(), Terminal()
    streams = sys.stdout, sys.stderr
    sys.stdout, sys.stderr = terminal, errors
    try:
        status = pygments.cmdline.main(["pygmentize", *job["arguments"]])
    except SystemExit as reason:
        status = reason.code
    except Exception as reason:
        status = 1
        errors.write(f"{type(reason).__name__}: {reason}")
    finally:
        sys.stdout, sys.stderr = streams
    if status:
        return b"1\n" + errors.buffer.getvalue().strip()
    return b"0\n" + terminal.buffer.getvalue()


def main():
    for result, job in json.loads(sys.stdin.buffer.read()).items():
        with builtins.open("/work/" + result, "wb") as file:
            file.write(run(job))


if __name__ == "__main__":
    main()
