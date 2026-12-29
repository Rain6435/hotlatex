"""Downloads the papers of corpus.json, checks their hashes and unpacks them.

Usage: python3 -I arxiv_fetch.py CORPUS FOLDER

FOLDER must be outside the repository, since most licences do not allow a copy in it. It receives
`src/` with the files as arXiv sends them, and `docs/` with one folder for each paper, in which a
file `MAIN` names the main file. What is already there and has the right hash is not loaded again.
The papers come from strangers: this script reads them and never runs them.
"""

import hashlib
import io
import json
import pathlib
import re
import shutil
import subprocess
import sys
import tarfile
import time
import zlib

HOST = "https://export.arxiv.org"
CLIENT = "latex-corpus/1.0"
SECONDS_BETWEEN_REQUESTS = 4
SECONDS_AFTER_REFUSAL = 300  # or longer, if arXiv says so
REFUSALS = 3
MAX_DOWNLOAD = 40 * 2**20
MAX_UNPACKED = 300 * 2**20
MAX_FILES = 3000

CLASS = re.compile(rb"^[^%\n]*\\document(?:class|style)\b", re.M)
BEGIN = re.compile(rb"^[^%\n]*\\begin\s*\{document\}", re.M)
PLAIN_END = re.compile(rb"^[^%\n]*\\(?:bye|end|enddocument)\b(?!\s*\{)", re.M)
last_request = 0.0


class Refused(Exception):
    """The paper cannot be used. The message is the reason."""


def get(path, refusals=0):
    """Loads one file, slowly enough for arXiv's rules. Waits when arXiv asks for fewer requests, and
    stops the program when it refuses for good."""
    global last_request
    time.sleep(max(0.0, last_request + SECONDS_BETWEEN_REQUESTS - time.monotonic()))
    command = ["curl", "-sSL", "--proto-redir", "=https", "-m", "180", "--max-filesize", str(MAX_DOWNLOAD)]
    command += ["-A", CLIENT, "-w", "%{stderr}\n%{http_code} %header{retry-after}", HOST + path]
    done = subprocess.run(command, capture_output=True)
    last_request = time.monotonic()
    if done.returncode == 63 or len(done.stdout) > MAX_DOWNLOAD:
        raise Refused("too large")
    status, _, wait = done.stderr.decode(errors="replace").rpartition("\n")[2].partition(" ")
    paper = path.removeprefix("/e-print/")
    if status == "403" and paper != path and f"/src/{paper}".encode() not in get(f"/abs/{paper}"):
        raise Refused("source not public")  # Its page offers none either, so this is not about us.
    if status == "403" or status in ("429", "503") and refusals == REFUSALS:
        sys.exit(f"arXiv refused {path[:80]} with status {status}: stopping. Try again later.")
    if status in ("429", "503"):
        wait = max(SECONDS_AFTER_REFUSAL, int(wait) if wait.isdigit() else 0)
        print(f"arXiv asks for fewer requests ({status}): waiting {wait} s", flush=True)
        time.sleep(wait)
        return get(path, refusals + 1)
    if status == "404":
        raise Refused("not found")
    if done.returncode or status != "200":
        raise ConnectionError(f"{path[:80]}: {done.stderr.decode(errors='replace')}")
    return done.stdout


def folder_name(identifier):
    return identifier.replace("/", "_")


def gunzip(data):
    unpacker = zlib.decompressobj(wbits=31)
    try:
        content = unpacker.decompress(data, MAX_UNPACKED)
    except zlib.error as error:
        raise Refused("damaged archive") from error
    if unpacker.unconsumed_tail:
        raise Refused("too large when unpacked")
    if not unpacker.eof:
        raise Refused("damaged archive")
    return content


def read_archive(data):
    """Returns the files as {path: bytes}. Accepts a tar file or one TeX file, both with gzip."""
    if data[:4] == b"%PDF":
        raise Refused("PDF only")
    if data[:2] == b"\x1f\x8b":
        data = gunzip(data)
    if data[:4] == b"%PDF":
        raise Refused("PDF only")
    if data[257:262] != b"ustar":
        try:
            tarfile.open(fileobj=io.BytesIO(data), mode="r:").close()
        except tarfile.TarError:
            return {"paper.tex": data}
    files, total = {}, 0
    try:
        with tarfile.open(fileobj=io.BytesIO(data), mode="r:") as archive:
            for member in archive:
                path = pathlib.PurePosixPath(member.name)
                if member.isdir():
                    continue
                if not member.isreg():
                    raise Refused("archive with a link or device")
                if path.is_absolute() or ".." in path.parts or "\\" in member.name or "\0" in member.name:
                    raise Refused("archive with an unsafe path")
                total += member.size
                if total > MAX_UNPACKED or len(files) >= MAX_FILES:
                    raise Refused("too large when unpacked")
                files[path.as_posix()] = archive.extractfile(member).read()
    except (tarfile.TarError, EOFError) as error:
        raise Refused("damaged archive") from error
    return files


def main_file(files):
    """Picks the main file by a fixed rule: what arXiv's own 00README names, else the only or likeliest
    file with \\documentclass, else the only or largest plain TeX file."""
    for name in ("00README.json", "00README"):
        try:
            sources = json.loads(files.get(name, b"{}")).get("sources", [])
        except (ValueError, AttributeError):
            continue
        for source in sources:
            if source.get("usage") == "toplevel" and source.get("filename") in files:
                return source["filename"]
    for line in files.get("00README.XXX", b"").decode("latin1").splitlines():
        words = line.split()
        if len(words) == 2 and words[1] == "toplevelfile" and words[0] in files:
            return words[0]

    texts = {
        name: content.replace(b"\r\n", b"\n").replace(b"\r", b"\n")
        for name, content in files.items()
        if pathlib.PurePosixPath(name).suffix.lower() in (".tex", ".ltx", ".latex", ".txt", "")
        and b"\0" not in content[:4096]
    }
    found = [name for name, text in texts.items() if CLASS.search(text)]
    found = [name for name in found if BEGIN.search(texts[name])] or found
    if not found:
        found = [
            name
            for name, text in texts.items()
            if PLAIN_END.search(text) and not name.lower().endswith(".txt")
        ]
    if not found:
        raise Refused("no TeX source")
    stems = ("ms", "main", "paper", "article", "manuscript")

    def order(name):
        stem = pathlib.PurePosixPath(name).stem.lower()
        return name.count("/"), stem not in stems, -len(texts[name]), name

    return min(found, key=order)


def unpack(files, main, target):
    """Writes plain files with fixed permissions into a new folder. Names were checked before."""
    shutil.rmtree(target, ignore_errors=True)
    for name, content in files.items():
        path = target / name
        try:
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(content)
        except OSError as error:
            raise Refused("names that clash") from error
    (target / "MAIN").write_text(main + "\n")


def source(folder, identifier, sha256=None):
    """Returns the bytes that arXiv has for a paper, from the disk if they are there."""
    path = folder / "src" / (folder_name(identifier) + ".gz")
    if not path.exists() or sha256 and hashlib.sha256(path.read_bytes()).hexdigest() != sha256:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(get(f"/e-print/{identifier}"))
    return path.read_bytes()


def outside_repository(folder):
    folder = folder.resolve()
    if any((parent / ".git").exists() for parent in (folder, *folder.parents)):
        sys.exit("The papers must stay outside of a repository.")
    return folder


def main():
    corpus = json.loads(pathlib.Path(sys.argv[1]).read_text())
    folder = outside_repository(pathlib.Path(sys.argv[2]))
    problems = 0
    for paper in corpus["documents"]:
        try:
            data = source(folder, paper["id"], paper["sha256"])
            if hashlib.sha256(data).hexdigest() != paper["sha256"]:
                raise Refused("another hash than in the corpus")
            unpack(read_archive(data), paper["main"], folder / "docs" / folder_name(paper["id"]))
        except (Refused, ConnectionError) as error:
            problems += 1
            print(f"{paper['id']}: {error}")
    print(f"{len(corpus['documents']) - problems} papers ready, {problems} not")
    sys.exit(problems > 0)


if __name__ == "__main__":
    main()
