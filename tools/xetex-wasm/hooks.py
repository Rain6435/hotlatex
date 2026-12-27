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
        r"void hlx_page_shipped ( void ) ;\nvoid hlx_expansion ( void ) ;\n"
        r"void hlx_eqtb_write ( int ) ;\nvoid hlx_new_command ( int ) ;\n",
    ),
    (
        r"(\nzidlookup \( integer j .*?incr \( hashhigh \) ;)",
        r"\1\n hlx_new_command ( hashhigh ) ;",
    ),
    # Every assignment to a character's entry in `eqtb`.
    *(
        (rf"(\n{name} \( halfword p .*?{name[1:]}_regmem)", r"\1  hlx_eqtb_write ( p ) ;")
        for name in ("zeqdefine", "zeqworddefine", "zgeqdefine", "zgeqworddefine")
    ),
    (
        r"(\nunsave \( void \).*?\n)(\s+eqtb \[p \]= .*?\n)(\s+eqtb \[p \]= )",
        r"\1 hlx_eqtb_write ( p ) ;\n\2 hlx_eqtb_write ( p ) ;\n\3",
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

def check_eqtb_writes():
    """Makes sure that nothing but the places above can change the tables in host.c."""
    host = (pathlib.Path(__file__).parent / "src/host.c").read_text()
    tables = [(int(a), int(b)) for a, b in re.findall(r"\{(\d+), (\d+)\}", host)]
    text = re.sub(r"\s+", " ", (directory / "xetex0.c").read_text(encoding="latin-1"))
    writes = re.findall(r"eqtb \[([^\[\]]*?) ?\](?: ?\.\w+(?: ?\.\w+)*)? ?= ", text)
    if len(tables) != 3 or writes.count("p") != 10:
        sys.exit("xetex0.c: unexpected assignments to eqtb")
    for index in set(writes) - {"p"}:
        first = re.fullmatch(r"(\d+)L(?: \+ (?:n|curval|f))?", index)
        if not first or any(a <= int(first[1]) < b for a, b in tables):
            sys.exit(f"xetex0.c: eqtb [{index}] is assigned without hlx_eqtb_write")


check_eqtb_writes()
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
