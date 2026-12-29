/* Tells the host of LuaTeX what a finished page needs besides its bytes in the PDF file.
 *
 * LuaTeX writes fonts and the names of link targets at the end of the document. The host learns
 * them from `hlx_page_info` instead, as from the one of ../../pdftex-wasm/src/pages.c.
 *
 * This file is part of the engine and therefore under the GNU GPL, version 2 or later. */
#include "ptexlib.h"
#include "hlx.h"
#include <emscripten.h>
#include <stdarg.h>

static int for_pages = -1;
/* Where the bytes of the last page begin in the PDF file. */
static off_t page_start, page_end;

/* Characters that were set since the last page but one ended, some of them more than once. Those
   before `ended` belong to the last page. */
static struct glyph {
    int font, character;
} *glyphs, seen[1024];
static int glyph_count, glyph_space, ended;

/* Whether the host reads the pages from the PDF file, which it says in the environment. */
int hlx_for_pages(void) {
    if (for_pages < 0)
        for_pages = getenv("HLX_PAGES") != NULL;
    return for_pages;
}

/* Called for every character of the output, with the font that has the resource in the file. */
void hlx_glyph(int font, int character) {
    if (!hlx_for_pages())
        return;
    struct glyph *slot = &seen[(unsigned)(font * 97 + character) % 1024];
    /* No font has the number 0, so that the empty table matches nothing. */
    if (slot->font == font && slot->character == character)
        return;
    slot->font = font;
    slot->character = character;
    if (glyph_count == glyph_space) {
        glyph_space = glyph_space ? 2 * glyph_space : 1024;
        glyphs = xrealloc(glyphs, glyph_space * sizeof *glyphs);
    }
    glyphs[glyph_count++] = *slot;
}

/* Called at the end of `ship_out` for a page. */
void hlx_pdf_page_end(PDF pdf) {
    if (!hlx_for_pages())
        return;
    page_start = page_end;
    page_end = pdf_offset(pdf);
    glyph_count -= ended;
    memmove(glyphs, glyphs + ended, glyph_count * sizeof *glyphs);
    ended = glyph_count;
    memset(seen, 0, sizeof seen);
}

struct writer {
    char *out;
    int capacity, length;
};

static void add(struct writer *w, const char *format, ...) {
    int space = w->length < w->capacity ? w->capacity - w->length : 0;
    va_list arguments;
    va_start(arguments, format);
    w->length += vsnprintf(space ? w->out + w->length : NULL, space, format, arguments);
    va_end(arguments);
}

/* Returns the replacement text of the macro `name`, if it has no parameters and holds only
   characters. */
static int macro_text(const char *name, halfword *text) {
    boolean saved = no_new_control_sequence;
    no_new_control_sequence = true;
    halfword cs = string_lookup(name, strlen(name));
    no_new_control_sequence = saved;
    if (eq_type(cs) < call_cmd || eq_type(cs) > long_outer_call_cmd)
        return 0;
    *text = token_link(token_link(equiv(cs)));
    for (halfword q = *text; q != null; q = token_link(q))
        if (token_info(q) >= cs_token_flag || token_chr(token_info(q)) > 255)
            return 0;
    return 1;
}

static void add_text(struct writer *w, halfword text) {
    for (; text != null; text = token_link(text)) {
        if (w->length < w->capacity)
            w->out[w->length] = token_chr(token_info(text));
        w->length++;
    }
}

/* `pgf` collects the resources of all pages in three objects, which it writes at the very end. */
static void add_shared_resources(struct writer *w) {
    static const char *const tables[][2] = {
        {"pgf@sys@pdf@extgs@objnum", "pgf@sys@pgf@resource@list@extgs"},
        {"pgf@sys@pdf@pattern@objnum", "pgf@sys@pgf@resource@list@patterns"},
        {"pgf@sys@pdf@colrospaces@objnum", "pgf@sys@pgf@resource@list@colorspaces"},
    };
    for (int i = 0; i < 3; i++) {
        halfword object, entries;
        if (!macro_text(tables[i][0], &object) || !macro_text(tables[i][1], &entries))
            continue;
        add(w, "O\t");
        add_text(w, object);
        add(w, "\t<<");
        add_text(w, entries);
        add(w, ">>\n");
    }
}

static const char *text_or_empty(const char *text) { return text ? text : ""; }

static void add_font(struct writer *w, int f) {
    if (font_encodingbytes(f) == 2) {
        int units = 1000;
        /* The outlines are written for 1000 units per em. */
        if ((font_format(f) == opentype_format || font_format(f) == type1_format) && font_units_per_em(f) > 0)
            units = font_units_per_em(f);
        /* luaotfload marks the files that HarfBuzz reads. */
        const char *file = text_or_empty(font_filename(f)), *mark = "harfloaded:";
        if (strncmp(file, mark, strlen(mark)) == 0)
            file += strlen(mark);
        add(w, "W\t%d\t%s\t%d\t%d\t%d\n", f, file,
            font_subfont(f) > 0 ? font_subfont(f) - 1 : 0, units, font_writingmode(f) == vertical_writingmode);
        return;
    }
    const char *file = "", *encoding = "";
    fm_entry *entry = font_map(f);
    if (font_psname(f) != NULL && strstr(font_psname(f), "none")) {
        add(w, "U\t%d\t%s\n", f, text_or_empty(font_name(f)));
        return;
    }
    if (entry != NULL) {
        file = text_or_empty(entry->ff_name);
        encoding = text_or_empty(entry->encname);
    }
    /* Slant and extension are in the text matrix. */
    add(w, "F\t%d\t%s\t%s\t%s\t0\t1000\n", f, text_or_empty(font_name(f)), file, encoding);
}

/* Fonts of luaotfload's HarfBuzz mode get the texts of their glyphs at the end of the document. This
   looks one up in the tables that it keeps until then, see `set_tounicode` in
   luaotfload-harf-plug.lua. */
static const char find_text[] =
    "local f, g = ... "
    "local data = font.getfont(f) "
    "local shared = type(data) == 'table' and type(data.hb) == 'table' and data.hb.shared "
    "if type(shared) ~= 'table' then return end "
    "local glyph = shared.glyphs and shared.glyphs[g] "
    "local text = glyph and glyph.tounicode or shared.nominals and shared.nominals[g] "
    "if type(text) ~= 'number' then return text end "
    "if text < 0x10000 then return string.format('%04X', text) end "
    "return string.format('%04X%04X', 0xD7C0 + (text >> 10), 0xDC00 + (text & 0x3FF))";

static int text_finder = LUA_NOREF;

/* Writes the text of a glyph that LuaTeX itself does not know. */
static void add_late_text(struct writer *w, int f, int code) {
    int top = lua_gettop(Luas);
    if (text_finder == LUA_NOREF) {
        if (luaL_loadstring(Luas, find_text) != LUA_OK) {
            lua_settop(Luas, top);
            return;
        }
        text_finder = luaL_ref(Luas, LUA_REGISTRYINDEX);
    }
    lua_rawgeti(Luas, LUA_REGISTRYINDEX, text_finder);
    lua_pushinteger(Luas, f);
    lua_pushinteger(Luas, code);
    if (lua_pcall(Luas, 2, 1, 0) == LUA_OK && lua_type(Luas, -1) == LUA_TSTRING)
        add(w, "%s", lua_tostring(Luas, -1));
    lua_settop(Luas, top);
}

static void add_glyph(struct writer *w, struct glyph glyph) {
    int f = glyph.font, c = glyph.character;
    if (!char_exists(f, c))
        return;
    int code = font_encodingbytes(f) == 2 ? char_index(f, c) : c;
    /* As in the `/Widths` of the font. */
    long long width = i64round((double)char_width(f, c) / font_size(f) * 1e4);
    add(w, "G\t%d\t%d\t%lld\t", f, code, width);
    if (font_tounicode(f)) {
        const char *text = text_or_empty(get_charinfo_tounicode(char_info(f, c)));
        if (*text == 0 && font_encodingbytes(f) == 2)
            add_late_text(w, f, code);
        add(w, "%s\n", text);
    }
    else if (font_encodingbytes(f) != 2)
        add(w, "\n");
    else if (c > 0xFFFF && c <= 0x10FFFF)
        add(w, "%04X%04X\n", 0xD7C0 + (c >> 10), 0xDC00 + (c & 0x3FF));
    else
        add(w, "%04X\n", c & 0xFFFF);
}

/* Describes the last page in lines of text with fields between tabs, and returns the length. If that
   is not less than `capacity`, the text is cut off. Besides the lines of pdfTeX's, there are:

   W number path index_in_collection units is_vertical    font with 16-bit codes, which are glyphs
   U number name                                          font whose glyphs come from Lua
   G font code width_in_em/10000 utf16                    character of a font on this page */
EMSCRIPTEN_KEEPALIVE int hlx_page_info(char *out, int capacity) {
    struct writer w = {out, capacity, 0};
    PDF pdf = static_pdf;
    if (pdf == NULL)
        return 0;
    add(&w, "P\t%d\n", pdf->last_page);
    for (int f = 1; f <= max_font_id(); f++)
        /* Fonts with a negative number share the object of another one. */
        if (font_used(f) && pdf_font_num(f) > 0)
            add_font(&w, f);
    for (int i = 0; i < ended; i++)
        add_glyph(&w, glyphs[i]);
    for (int k = pdf->head_tab[obj_type_dest]; k != 0; k = obj_link(pdf, k))
        /* Names are strings, which have negative numbers here. */
        if (obj_info(pdf, k) < 0 && obj_offset(pdf, k) >= page_start) {
            char *name = makecstring(-obj_info(pdf, k));
            add(&w, "D\t%d\t%s\n", k, name);
            free(name);
        }
    add_shared_resources(&w);
    return w.length;
}
