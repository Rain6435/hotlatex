"""Inserts calls to the hooks of host.c into the C code that was generated from XeTeX's WEB source.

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


# Location of `XeTeX_default_input_mode`.
source = (directory / "xetex0.c").read_text(encoding="latin-1")
input_mode = re.search(
    r"getencodingmodeandinfo \( addressof \( j \) \) ;\s+(eqtb \[\d+L \]\.cint )= i ;", source
).group(1)

edit(
    "xetex0.c",
    (r"\Z", "\n"),
    # With `\XeTeXdefaultencoding "bytes"`, characters are bytes of UTF-8 in output files as well.
    (
        r"(\nzprintchar \( integer s \).*?return ;\s+\} \n)",
        rf"\1  if ( ( s >= 128 ) && ( s < 256 ) && ( {input_mode} == RAW ) )\n  {{\n"
        r"    printrawchar ( s , true ) ;\n    return ;\n  }\n",
    ),
    (
        r'(#include "xetexd.h")',
        r"\1\nint hlx_is_resumed ( void ) ;\nvoid hlx_safe_point ( void ) ;\n"
        r"void hlx_page_shipped ( void ) ;\nvoid hlx_expansion ( void ) ;\n",
    ),
    # `\everyjob` only runs once.
    (
        r"(maincontrol_regmem\s+integer t  ;\s+if \()( eqtb \[\d+L \]\.hh \.v\.RH != -268435455L )(\))",
        r"\1 ! hlx_is_resumed () &&\2\3",
    ),
    (r"(\nmacrocall \( void \).*?macrocall_regmem)", r"\1  hlx_expansion () ;"),
    # Every command starts here.
    (r"(\nmaincontrol \( void \).*?lab60: )(getxtoken \(\) ;)", r"\1hlx_safe_point () ; \2"),
    (r"(\nzshipout \( halfword p \).*?\n)\} \n", r"\1  hlx_page_shipped () ;\n} \n"),
)
edit(
    "XeTeX_ext.c",
    (
        r"(\ninput_line\(UFILE\* f\)\n.*?)(\n    return true;\n)",
        r"\1\n    hlx_line_read(f->f);\2",
    ),
    (r"(#include <w2c/config.h>)", r"\1\n#include <stdio.h>\nvoid hlx_line_read(FILE *file);"),
)
edit(
    "XeTeXFontMgr_FC.cpp",
    # The last resort is to open every font for its PostScript name, which would download them all.
    # `pack.py` has put those names into the list of fonts.
    (r"(if \(found \|\| cachedAll\)\s+break;\s+)cachedAll = true;", r"\1break;"),
)
