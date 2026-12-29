"""Copies sources of LuaTeX and Lua, and inserts calls to the hooks of host.c.

Usage: hooks.py WEB2C LUA OUTPUT_DIRECTORY
"""

import pathlib
import re
import sys

web2c, lua, output = (pathlib.Path(argument) for argument in sys.argv[1:])


def edit(source, target, *replacements):
    text = source.read_text(encoding="latin-1")
    for pattern, replacement in replacements:
        text, count = re.subn(pattern, replacement, text, count=1, flags=re.S)
        if count != 1:
            sys.exit(f"{source}: cannot find {pattern!r}")
    path = output / target
    path.parent.mkdir(parents=True, exist_ok=True)
    if not path.exists() or path.read_text(encoding="latin-1") != text:
        path.write_text(text, encoding="latin-1")


def edit_luatex(name, *replacements):
    declarations = '#include "ptexlib.h"\n#include "hlx.h"\n'
    edit(web2c / "luatexdir" / name, f"luatexdir/{name}", (r'#include "ptexlib.h"\n', declarations), *replacements)


edit_luatex(
    "tex/maincontrol.c",
    # `\everyjob` only runs once.
    (r"(\nvoid main_control\(void\)\n.*?if \()(equiv\(every_job_loc\) != null\))", r"\1!hlx_is_resumed() && \2"),
    # Every command starts here.
    (r"(\nvoid main_control\(void\)\n.*?\} else \{\n)( +get_x_token\(\);)", r"\1            hlx_safe_point();\n\2"),
)
edit_luatex(
    "tex/expand.c",
    (r"(\nvoid macro_call\(void\)\n\{.*?\n)(    [a-z_]+\+\+;|    [a-z_ ]+ = [^;\n]*;\n    [a-z_]+ = [^;\n]*;)", r"\1    hlx_expansion();\n\2"),
)
edit_luatex(
    "tex/inputstack.c",
    # Text from Lua has no file, but the one that was open before at this level is still here.
    (r"(\nvoid begin_file_reading\(void\)\n.*?\n)(    source_filename_stack\[iindex\] = 0;)", r"\1    cur_file = NULL;\n\2"),
)
edit_luatex(
    "pdf/pdfshipout.c",
    # Lua can finish several pages in one command of TeX.
    (r"(\n    ensure_output_state\(pdf, ST_HEADER_WRITTEN\);)", r"\n    if (shipping_mode == SHIPPING_PAGE)\n        hlx_page_begins();\1"),
    (
        r"(\nvoid ship_out\(.*)(\n    global_shipping_mode = NOT_SHIPPING;\n\})",
        r"\1\n    if (shipping_mode == SHIPPING_PAGE) {\n        hlx_pdf_page_end(pdf);\n        hlx_page_shipped();\n    }\2",
    ),
)
# A host that reads the pages gets each object on its own, and the contents of pages and forms
# without compression.
edit_luatex(
    "pdf/pdfgen.c",
    (r"(pdf->objcompresslevel = )(fix_int\(pdf_obj_compress_level, 0, MAX_OBJ_COMPRESS_LEVEL\);)", r"\1hlx_for_pages() ? 0 : \2"),
    # Fonts of included PDF files are copied, since LuaTeX would only write its own at the end.
    (r"(pdf->inclusion_copy_font = )(fix_int\(pdf_inclusion_copy_font, 0, 1\);)", r"\1hlx_for_pages() ? 1 : \2"),
    (
        r"(\nvoid pdf_begin_page\(PDF pdf\)\n\{.*?)(\n    pdf_dict_add_streaminfo\(pdf\);)",
        r"\1\n    int saved_level = pdf->compress_level;\n    if (hlx_for_pages())\n        pdf->compress_level = 0;"
        r"\2\n    pdf->compress_level = saved_level;",
    ),
)
edit_luatex(
    "pdf/pdfglyph.c",
    (r"(\n    pdf_mark_char\(f, c\);)", r"\n    hlx_glyph(p->f_pdf, c);\1"),
)
# The host has the font files, and does not read the fonts in the PDF file.
edit_luatex(
    "font/writefont.c",
    (r"(\nvoid do_pdf_font\(PDF pdf, internal_font_number f\)\n\{.*?if \()(!font_has_subset\(f\))", r"\1hlx_for_pages() || \2"),
)
# The host draws fonts of pictures itself, from the one resolution that make-fonts.py makes. LuaTeX
# would need a file for every size.
edit_luatex(
    "font/writet3.c",
    (r"(\nstatic boolean writepk\(PDF pdf, internal_font_number f\)\n\{.*?    int file_opened = 0;\n)", r"\1    if (hlx_for_pages())\n        return false;\n"),
)
edit(
    web2c / "luatexdir/luatex.c",
    "luatexdir/luatex.c",
    (r"(\nboolean input_line\(FILE \* f\)\n.*?)(\n +return true;\n)", r"\1\n    hlx_line_read(f);\2"),
    (r"\A", '#include "hlx.h"\n'),
)
edit(
    web2c / "luatexdir/lua/luainit.c",
    "luatexdir/lua/luainit.c",
    # Programs in Lua get the libraries that TeX gets.
    (r"(\n\s*)nosocket_option = 0;(\n)", r"\1nosocket_option = 1;\2"),
)

# Loops and calls in Lua, so that the host can end a program that does not stop.
edit(
    lua / "lvm.c",
    "lua53/lvm.c",
    (r"\A", '#include "hlx.h"\n'),
    (r"#define dojump\(ci,i,e\) \\\n  \{ ", r"#define dojump(ci,i,e) \\\n  { hlx_expansion(); "),
    (r"vmcase\(OP_FORLOOP\) \{\n", r"vmcase(OP_FORLOOP) {\n        hlx_expansion();\n"),
)
edit(
    lua / "ldo.c",
    "lua53/ldo.c",
    (r"\A", '#include "hlx.h"\n'),
    (r"(\nint luaD_precall .*?  CallInfo \*ci;\n)", r"\1  hlx_expansion();\n"),
)
# `freopen` needs copies of file descriptors, which the host does not have.
edit(
    lua / "lauxlib.c",
    "lua53/lauxlib.c",
    (r"lf\.f = freopen\(filename, \"rb\", lf\.f\);", 'fclose(lf.f);\n    lf.f = fopen(filename, "rb");'),
)
# The order of tables depends on this, and with it the result of careless programs.
#
# The garbage collector writes to every object, after which a checkpoint takes as much space as all of
# Lua. Documents make little garbage beside their fonts, so it can wait until there is more of it.
edit(lua / "lstate.c", "lua53/lstate.c", (r"\A", "#define luai_makeseed() 1u\n#define LUAI_GCPAUSE 300\n"))

output.joinpath("hlx.h").write_text(
    """/* The hooks of host.c. */
#include <stdio.h>
int hlx_is_resumed(void);
void hlx_safe_point(void);
void hlx_expansion(void);
void hlx_page_shipped(void);
void hlx_line_read(FILE *file);
void hlx_page_begins(void);
int hlx_for_pages(void);
void hlx_glyph(int font, int character);
#ifdef PTEXLIB_H
void hlx_pdf_page_end(PDF pdf);
#endif
"""
)
