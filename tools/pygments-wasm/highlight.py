"""Runs the calls of `pygmentize` that a pass of TeX has left open.

The standard input is a JSON object with a job for each result file. Text stands for bytes, with one
character for each. A result starts with the exit status in a line of its own, and goes on with the
output, or with what went wrong.
"""

import builtins
import io
import json
import sys

import pygments
import pygments.cmdline
import pygments.formatters
import pygments.lexers
import pygments.plugin
import pygments.util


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


def parse_minted_data(text):
    """Parses JSON data from a `latexminted` job payload."""
    try:
        parsed = json.loads(text)
    except ValueError:
        return None
    return parsed if isinstance(parsed, dict) else None


def lexer_error(lexer_name):
    return (
        f"no lexer for alias '{lexer_name}' found; "
        "external Python lexer packages are not installed in the sandbox"
    )


def highlight_latexminted_item(item, files):
    """Handles a single `highlight` or `styledef` request and returns (output_path, text)."""
    command = item.get("command")
    output = item.get("output")
    if not output:
        raise ValueError("missing output path in latexminted request")
    prefix = item.get("commandprefix", "PYG")
    style = item.get("style", "default")
    formatter = pygments.formatters.LatexFormatter(style=style, commandprefix=prefix)
    if command == "styledef":
        return output, formatter.get_style_defs()
    if command == "highlight":
        lexer_name = item.get("lexer", "text")
        try:
            lexer = pygments.lexers.get_lexer_by_name(lexer_name)
        except pygments.util.ClassNotFound:
            raise pygments.util.ClassNotFound(lexer_error(lexer_name)) from None
        filename = item.get("filename")
        if filename is not None:
            if filename not in files:
                raise FileNotFoundError(2, "No such file", filename)
            code = files[filename].decode("utf-8", "replace")
        else:
            code = item.get("code", "")
        return output, pygments.highlight(code, lexer, formatter)
    raise ValueError(f"unsupported latexminted command: {command}")


def run_latexminted(job):
    """Handles a `latexminted` batch, highlight, or styledef job inside the sandbox."""
    files = {name: text.encode("latin-1") for name, text in job.get("files", {}).items()}
    data = parse_minted_data(job.get("data", ""))
    if data is None:
        return b"1\nError: invalid or unsupported latexminted data payload"
    command = job.get("command")
    results = {}
    try:
        if command == "batch":
            items = data.get("requests", [])
            if not isinstance(items, list):
                return b"1\nError: latexminted batch 'requests' must be a list"
            for item in items:
                if not isinstance(item, dict):
                    continue
                if item.get("command") in ("highlight", "styledef"):
                    path, text = highlight_latexminted_item(item, files)
                    results[path] = text
        elif command in ("highlight", "styledef"):
            item = dict(data)
            item.setdefault("command", command)
            path, text = highlight_latexminted_item(item, files)
            results[path] = text
        else:
            return f"1\nError: unsupported latexminted command: {command}".encode("utf-8")
    except pygments.util.ClassNotFound as reason:
        return f"1\nError: {reason}".encode("utf-8")
    except (Exception, Endless) as reason:
        return f"1\n{type(reason).__name__}: {reason}".encode("utf-8")
    return b"0\n" + json.dumps(results).encode("utf-8")


def run(job):
    if job.get("kind") == "latexminted":
        return run_latexminted(job)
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
    limited = False
    try:
        if "-x" in job["arguments"]:
            limit_steps()
            limited = True
        status = pygments.cmdline.main(["pygmentize", *job["arguments"]])
    except SystemExit as reason:
        status = reason.code
    except (Exception, Endless) as reason:
        status = 1
        errors.write(f"{type(reason).__name__}: {reason}")
    finally:
        if limited:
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
