"""Runs a program on files from strangers with few rights.

The program has no network, cannot get more rights, and is stopped after a time or with too much
output. As root it runs as the user `nobody`, who can write only to the folder of the document.
Without root there is no other user, so use a container then.
"""

import os
import shutil
import signal
import subprocess

DATE = "1700000000"
MAX_FILE = 500 * 2**20
NOBODY = 65534


class Timeout(Exception):
    pass


def environment(home):
    """The variables for a program. TeX may read and write only below the current directory, and only
    TeX Live's own files besides."""
    return {
        "PATH": os.environ["PATH"],
        "HOME": str(home),
        "TEXMFHOME": f"{home}/texmf",
        "TEXMFVAR": f"{home}/texmf-var",
        "TEXMFCONFIG": f"{home}/texmf-config",
        "openin_any": "p",
        "openout_any": "p",
        "SOURCE_DATE_EPOCH": DATE,
        "FORCE_SOURCE_DATE": "1",
        "LC_ALL": "C.UTF-8",
    }


def give(folder):
    """Lets the sandboxed programs write to a folder."""
    if os.geteuid() == 0:
        for path, _, files in os.walk(folder):
            for name in [path, *(os.path.join(path, file) for file in files)]:
                os.chown(name, NOBODY, NOBODY, follow_symlinks=False)


def run(command, folder, home, seconds):
    """Returns the exit status, negative for a signal, and the output of both streams."""
    limits = ["prlimit", f"--fsize={MAX_FILE}", f"--cpu={seconds * 4}", "--core=0"]
    prefix = []
    if os.geteuid() == 0:
        prefix = ["unshare", "-n", "setpriv", f"--reuid={NOBODY}", f"--regid={NOBODY}"]
        prefix += ["--clear-groups", "--no-new-privs"]
    elif shutil.which("unshare"):
        prefix = ["unshare", "-rn"]
    process = subprocess.Popen(
        prefix + limits + command,
        cwd=folder,
        env=environment(home),
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        start_new_session=True,
    )
    try:
        output, _ = process.communicate(timeout=seconds)
    except subprocess.TimeoutExpired as error:
        os.killpg(process.pid, signal.SIGKILL)
        process.communicate()
        raise Timeout from error
    return process.returncode, output.decode("utf-8", "replace")
