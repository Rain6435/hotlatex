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


# How many loops and calls a lexer of the project may take. Not every host can interrupt a program,
# or gives it a real clock.
LIMIT = 20_000_000


class Endless(BaseException):
    pass


def limit_steps():
    events = sys.monitoring.events
    steps = 0

    def count(*_):
        nonlocal steps
        steps += 1
        if steps == LIMIT:
            raise Endless("the lexer does not come to an end")

    sys.monitoring.use_tool_id(sys.monitoring.DEBUGGER_ID, "limit")
    for event in (events.JUMP, events.PY_START):
        sys.monitoring.register_callback(sys.monitoring.DEBUGGER_ID, event, count)
    sys.monitoring.set_events(sys.monitoring.DEBUGGER_ID, events.JUMP | events.PY_START)


def run(job):
    files = {name: text.encode("latin-1") for name, text in job["files"].items()}
    output = None

    class Output(io.BytesIO):
        def close(self):
            nonlocal output
            output = self.getvalue()
            super().close()

    def open_file(name, mode="r", **options):
        if "w" in mode:
            return Output()
        if name not in files:
            raise FileNotFoundError(2, "No such file", name)
        contents = io.BytesIO(files[name])
        return contents if "b" in mode else io.TextIOWrapper(contents, encoding="utf-8")

    # Only these two modules open files that a call names. The second one hides its variables.
    pygments.cmdline.open = open_file
    pygments.lexers.load_lexer_from_file.__globals__["open"] = open_file
    terminal, errors = Terminal(), Terminal()
    streams = sys.stdout, sys.stderr
    sys.stdout, sys.stderr = terminal, errors
    try:
        if "-x" in job["arguments"]:
            limit_steps()
        status = pygments.cmdline.main(["pygmentize", *job["arguments"]])
    except SystemExit as reason:
        status = reason.code
    except (Exception, Endless) as reason:
        status = 1
        errors.write(f"{type(reason).__name__}: {reason}")
    finally:
        sys.monitoring.free_tool_id(sys.monitoring.DEBUGGER_ID)
        sys.stdout, sys.stderr = streams
    if status:
        return b"1\n" + errors.buffer.getvalue().strip()
    return b"0\n" + (terminal.buffer.getvalue() if output is None else output)


def main():
    for result, job in json.loads(sys.stdin.buffer.read()).items():
        with builtins.open("/work/" + result, "wb") as file:
            file.write(run(job))


if __name__ == "__main__":
    main()
