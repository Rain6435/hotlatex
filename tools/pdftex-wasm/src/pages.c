/* Tells the host of pdfTeX what a finished page needs besides its bytes in the PDF file.
 *
 * pdfTeX writes fonts and the names of link targets at the end of the document. The host learns
 * them from `hlx_page_info` instead.
 *
 * This file is part of the engine and therefore under the GNU GPL, version 2 or later. */
#include "ptexlib.h"
#include <emscripten.h>
#include <stdarg.h>

/* `obj_type_dest` in pdftex.web. */
#define DESTINATIONS 5
/* `call`, `cs_token_flag` and `null` there. */
#define MACRO 113
#define CONTROL_SEQUENCE 4095
#define NO_NODE (-268435455)

static int for_pages = -1;
/* Where the bytes of the last page begin in the PDF file. */
static longinteger page_start, page_end;

/* Whether the host reads the pages from the PDF file, which it says in the environment. */
int hlx_for_pages(void) {
    if (for_pages < 0)
        for_pages = getenv("HLX_PAGES") != NULL;
    return for_pages;
}

/* Called at the end of `pdf_ship_out` for a page. */
void hlx_pdf_page_end(void) {
    page_start = page_end;
    page_end = pdfgone + pdfptr;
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

/* Adds a string of TeX. `makecstring` could move the end of the heap, where the output is. */
static void add_string(struct writer *w, int string) {
    add(w, "%.*s", (int)(strstart[string + 1] - strstart[string]), (char *)&strpool[strstart[string]]);
}

/* Adds the replacement text of the macro `name`, if it has no parameters and holds only characters.
   Without `w`, only says whether that is so. */
static int add_macro(struct writer *w, const char *name) {
    int length = strlen(name), start = bufsize - length - 1;
    boolean saved = nonewcontrolsequence;
    memcpy(&buffer[start], name, length);
    nonewcontrolsequence = true;
    int p = idlookup(start, length);
    nonewcontrolsequence = saved;
    if (zeqtb[p].hh.b0 < MACRO || zeqtb[p].hh.b0 > MACRO + 3)
        return 0;
    for (int q = zmem[zmem[zeqtb[p].hh.v.RH].hh.v.RH].hh.v.RH; q != NO_NODE; q = zmem[q].hh.v.RH) {
        int token = zmem[q].hh.v.LH;
        if (token >= CONTROL_SEQUENCE)
            return 0;
        if (w && w->length < w->capacity)
            w->out[w->length] = token % 256;
        if (w)
            w->length++;
    }
    return 1;
}

/* `pgf` collects the resources of all pages in three objects, which it writes at the very end. */
static void add_shared_resources(struct writer *w) {
    static const char *const tables[][2] = {
        {"pgf@sys@pdf@extgs@objnum", "pgf@sys@pgf@resource@list@extgs"},
        {"pgf@sys@pdf@pattern@objnum", "pgf@sys@pgf@resource@list@patterns"},
        {"pgf@sys@pdf@colrospaces@objnum", "pgf@sys@pgf@resource@list@colorspaces"},
    };
    for (int i = 0; i < 3; i++) {
        if (!add_macro(NULL, tables[i][0]) || !add_macro(NULL, tables[i][1]))
            continue;
        add(w, "O\t");
        add_macro(w, tables[i][0]);
        add(w, "\t<<");
        add_macro(w, tables[i][1]);
        add(w, ">>\n");
    }
}

/* Describes the last page in lines of text with fields between tabs, and returns the length. If that
   is not less than `capacity`, the text is cut off.

   P page_object
   F number tfm_name font_file encoding_file slant extend
   D destination_object name
   O object dictionary

   A page of a DVI file needs no description, so that of one is empty. */
EMSCRIPTEN_KEEPALIVE int hlx_page_info(char *out, int capacity) {
    if (fixedpdfoutputset && fixedpdfoutput <= 0)
        return 0;
    struct writer w = {out, capacity, 0};
    add(&w, "P\t%d\n", (int)pdflastpage);
    for (int f = 1; f <= fontptr; f++) {
        /* Fonts with a negative number share the object of another one. */
        if (!fontused[f] || pdffontnum[f] <= 0)
            continue;
        const char *file = "", *encoding = "";
        int slant = 0, extend = 1000;
        if (hasfmentry(f) && !is_pk((fm_entry *)pdffontmap[f])) {
            fm_entry *entry = (fm_entry *)pdffontmap[f];
            file = entry->ff_name ? entry->ff_name : "";
            encoding = entry->encname ? entry->encname : "";
            slant = entry->slant;
            extend = entry->extend ? entry->extend : 1000;
        }
        add(&w, "F\t%d\t", f);
        add_string(&w, fontname[f]);
        add(&w, "\t%s\t%s\t%d\t%d\n", file, encoding, slant, extend);
    }
    for (int k = headtab[DESTINATIONS]; k != 0; k = objtab[k].int1)
        /* Names are strings, which have negative numbers here. */
        if (objtab[k].int0 < 0 && objtab[k].int2 >= page_start) {
            add(&w, "D\t%d\t", k);
            add_string(&w, -objtab[k].int0);
            add(&w, "\n");
        }
    add_shared_resources(&w);
    return w.length;
}
