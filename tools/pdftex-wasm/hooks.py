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
        r"void hlx_new_command ( int ) ;\nint hlx_for_pages ( void ) ;\n"
        r"void hlx_pdf_page_end ( void ) ;\nstatic int hlx_plain_stream ;\n",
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
    (r"(\nzshipout \( halfword p \).*?\n)\} \n", r"\1  hlx_pdf_page_end () ;\n  hlx_page_shipped () ;\n} \n"),
    # A host that reads the pages gets each object on its own, and the contents of pages and forms
    # without compression.
    (
        r"(fixedpdfobjcompresslevel = )(fixint \( eqtb \[\d+ \]\.cint , 0 , 3 \) ;)",
        r"\1 hlx_for_pages () ? 0 : \2",
    ),
    # Fonts of included PDF files are copied, since pdfTeX would only write its own at the end.
    (
        r"(fixedinclusioncopyfont = )(fixint \( eqtb \[\d+ \]\.cint , 0 , 1 \) ;)",
        r"\1 hlx_for_pages () ? 1 : \2",
    ),
    (
        r"(\npdfbeginstream \( void \).*?  if \( )(eqtb \[\d+ \]\.cint > 0 \) )",
        r"\1 ! hlx_plain_stream && \2",
    ),
    (
        r"(\nzpdfshipout \( halfword p .*?\n)(  pdfbeginstream \(\) ;\n)",
        r"\1  hlx_plain_stream = hlx_for_pages () ;\n\2  hlx_plain_stream = 0 ;\n",
    ),
)

# host.c knows where these tables are.
host = (pathlib.Path(__file__).parent / "../xetex-wasm/src/host.c").read_text()
pdftex = host[host.index("#elif defined HLX_PDFTEX") :]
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
# The host draws fonts of pictures itself, from the one resolution that make-fonts.py makes. pdfTeX
# would need a file for every size.
edit(
    "writet3.c",
    (r"(#include <kpathsea/magstep.h>)", r"\1\nint hlx_for_pages (void);"),
    (r"(\nstatic boolean writepk\(internalfontnumber f\)\n\{.*?    integer dpi;\n)", r"\1    if (hlx_for_pages ())\n        return false;\n"),
)
