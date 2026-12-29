"""Inserts calls to the hooks of host.c into the C code that was generated from pdfTeX's WEB source.

Usage: hooks.py DIRECTORY
"""

import pathlib
import re
import sys

directory = pathlib.Path(sys.argv[1])


def edit(name, *replacements):
    path = directory / name
    text = path.read_text(encoding="latin-1")
    for pattern, replacement in replacements:
        text, count = re.subn(pattern, replacement, text, count=1, flags=re.S)
        if count != 1:
            sys.exit(f"{name}: cannot find {pattern!r}")
    path.write_text(text, encoding="latin-1")


edit(
    "pdftex0.c",
    (
        r'(#include "pdftexd.h")',
        r"\1\nint hlx_is_resumed ( void ) ;\nvoid hlx_safe_point ( void ) ;\n"
        r"void hlx_page_shipped ( void ) ;\nvoid hlx_expansion ( void ) ;\n"
        r"void hlx_new_command ( int ) ;\n",
    ),
    (
        r"(\nzidlookup \( integer j .*?incr \( hashhigh \) ;)",
        r"\1\n hlx_new_command ( hashhigh ) ;",
    ),
    # `\everyjob` only runs once.
    (
        r"(maincontrol_regmem\s+integer t  ;\s+halfword [^;]*;\s+if \()"
        r"( eqtb \[\d+ \]\.hh \.v\.RH != -268435455L )(\))",
        r"\1 ! hlx_is_resumed () &&\2\3",
    ),
    (r"(\nmacrocall \( void \).*?\n  halfword refcount  ;.*?;\n)(  [a-z]+ = )", r"\1  hlx_expansion () ;\n\2"),
    # Every command starts here.
    (r"(\nmaincontrol \( void \).*?lab60: )(getxtoken \(\) ;)", r"\1hlx_safe_point () ; \2"),
    (r"(\nzshipout \( halfword p \).*?\n)\} \n", r"\1  hlx_page_shipped () ;\n} \n"),
)

# host.c knows where these tables are.
host = (pathlib.Path(__file__).parent / "../xetex-wasm/src/host.c").read_text()
pdftex = host[host.index("#ifdef HLX_PDFTEX") :]
size = re.search(r"#define EQTB_SIZE (\d+)", pdftex)[1]
undefined = re.search(r"#define UNDEFINED_COMMAND (\d+)", pdftex)[1]
source = (directory / "pdftex0.c").read_text(encoding="latin-1")
if (
    f"p = hashhigh + {size} ;" not in source
    or not re.search(rf"nonewcontrolsequence \) \s*p = {undefined} ;", source)
):
    sys.exit("pdftex0.c: EQTB_SIZE or UNDEFINED_COMMAND in host.c is wrong")

edit(
    "lib/texmfmp.c",
    (
        r"(\ninput_line \(FILE \*f\)\n.*?)(\n  return true;\n)",
        r"\1\n  hlx_line_read (f);\2",
    ),
    (r"\A", "#include <stdio.h>\nvoid hlx_line_read (FILE *file);\n"),
)
