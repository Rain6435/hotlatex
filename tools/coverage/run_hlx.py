"""Compiles the documents with the command line `hlx compile`, beside run.mjs for the web page.

Usage: python3 -I run_hlx.py DOCUMENTS OUTPUT HLX TEX_DIR [PATTERN]

HLX is the program and TEX_DIR its TeX files. Writes `OUTPUT/wasmtex/*.pdf` and
`OUTPUT/wasmtex.json`, with the date of the references. Folders run in the sandbox of `sandbox.py`.
"""

import concurrent.futures
import pathlib
import re
import shutil
import subprocess
import sys
import tempfile
import time

HERE = pathlib.Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))  # `python3 -I` leaves it out.

import reference  # noqa: E402
import sandbox  # noqa: E402

SECONDS = 120
MESSAGE = re.compile(r"^(error|warning)(?:\[(\w+)\])?: (.*)$", re.M)


def compile_document(documents, output, hlx, tex_dir, cache, name):
    source = documents / name
    target = output / "wasmtex" / (name.removesuffix(".tex") + ".pdf")
    target.parent.mkdir(parents=True, exist_ok=True)
    target.unlink(missing_ok=True)
    with tempfile.TemporaryDirectory() as temporary:
        folder = pathlib.Path(temporary) / "work"
        if source.is_dir():
            shutil.copytree(source, folder)
            main = (source / "MAIN").read_text().strip()
        else:
            folder.mkdir()
            main = "doc.tex"
            shutil.copy(source, folder / main)
            (folder / "part.tex").write_text("Included text.\n")
        pdf = pathlib.Path(temporary) / "out.pdf"
        pathlib.Path(temporary).chmod(0o755)
        sandbox.give(temporary)
        command = [str(hlx), "compile", str(folder / main), "-o", str(pdf)]
        command += ["--backend", "wasmtex", "--tex-dir", str(tex_dir)]
        start = time.monotonic()
        try:
            status, log = sandbox.run(command, temporary, cache, SECONDS)
        except sandbox.Timeout:
            return {"document": name, "status": "timeout", "messages": []}
        seconds = round(time.monotonic() - start, 1)
        if status == 0 and pdf.exists():
            shutil.copyfile(pdf, target)
            result = "ok"
        else:
            result = "crash" if status < 0 or status >= 100 or "panicked at" in log else "error"
        log = log.replace(str(folder) + "/", "").replace(temporary, "")
        (target.with_suffix(".log")).write_text(log)
    messages = [f"{level}: {text[:200]}" for level, _, text in MESSAGE.findall(log)]
    messages = list(dict.fromkeys(messages))[:40]
    return {"document": name, "status": result, "seconds": seconds, "messages": messages}


def main():
    documents, output, hlx, tex_dir = (pathlib.Path(argument).resolve() for argument in sys.argv[1:5])
    names = reference.names_of(documents, sys.argv[5] if len(sys.argv) > 5 else "")
    with tempfile.TemporaryDirectory() as cache:
        # The engine compiles itself once, as root. Later runs can read that and not change it.
        pathlib.Path(cache).chmod(0o755)
        warm_up(hlx, tex_dir, cache)
        with concurrent.futures.ThreadPoolExecutor(reference.AT_ONCE) as pool:
            jobs = [
                pool.submit(compile_document, documents, output, hlx, tex_dir, cache, name) for name in names
            ]
            results = [job.result() for job in jobs]
    reference.save(output / "wasmtex.json", results)
    print({status: sum(r["status"] == status for r in results) for status in ("ok", "error", "timeout", "crash")})


def warm_up(hlx, tex_dir, cache):
    with tempfile.TemporaryDirectory() as folder:
        path = pathlib.Path(folder) / "a.tex"
        path.write_text("\\documentclass{article}\\begin{document}a\\end{document}\n")
        command = [hlx, "compile", path, "-o", path.with_suffix(".pdf"), "--backend", "wasmtex"]
        subprocess.run([*command, "--tex-dir", tex_dir], env=sandbox.environment(cache), check=True)


if __name__ == "__main__":
    main()
