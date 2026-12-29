/* Connects XeTeX, pdfTeX, BibTeX, MakeIndex and Biber, compiled to WebAssembly, to a JavaScript host.
 *
 * Files: every libc file operation ends up in one of the `hlx` imports below. The host decides
 * where a file comes from and may fetch it on first use.
 *
 * Checkpoints: TeX keeps its whole state in linear memory, and `main_control` holds nothing on the
 * stack between two commands. At those points (`hlx_safe_point`) the host may copy the memory, or
 * leave by throwing, and later continue with `hlx_resume`. This replaces the `fork()` of the
 * native TeXpresso worker, which browsers do not have.
 */
#include <emscripten.h>
#include <emscripten/heap.h>
#include <emscripten/stack.h>
#include <errno.h>
#include <fcntl.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>
#include <wasm_simd128.h>

#define IMPORT(name) __attribute__((import_module("hlx"), import_name(#name))) extern

/* Opens a file and returns its descriptor, or a negated errno. With `write`, the file is made, and
   without `append` it loses its contents. */
IMPORT(open) int host_open(const char *path, int write, int append);
/* Returns 0 for no file, 1 for a file and 2 for a directory; stores the size of a file. */
IMPORT(stat) int host_stat(const char *path, int *size);
IMPORT(fstat) int host_fstat(int fd);
IMPORT(unlink) int host_unlink(const char *path);

#ifdef HLX_PERL
#include "perl_files.h"
#else
static int open_fd(const char *path, int write, int append) { return host_open(path, write, append); }
static int real_fd(int fd) { return fd; }
static int find_folder(const char *path) { return -1; }
static int make_folder(const char *path) { return -EEXIST; }
static int remove_folder(const char *path) { return -ENOENT; }
#endif

static void fill_stat(struct stat *st, int kind, int size) {
    memset(st, 0, sizeof *st);
    st->st_mode = kind == 2 ? S_IFDIR | 0755 : S_IFREG | 0644;
    st->st_size = size;
    st->st_blksize = 4096;
    st->st_nlink = 1;
}

int __syscall_openat(int dirfd, const char *path, int flags, ...) {
    if ((flags & O_ACCMODE) == O_RDONLY)
        return open_fd(path, 0, 0);
    int size, keeps = !(flags & O_TRUNC);
    if (!(flags & O_CREAT) && host_stat(path, &size) != 1)
        return -ENOENT;
    int fd = open_fd(path, 1, keeps);
    /* The host starts at the end of a file that is kept. */
    if (fd >= 0 && keeps && !(flags & O_APPEND))
        lseek(fd, 0, SEEK_SET);
    return fd;
}

int __syscall_stat64(const char *path, struct stat *st) {
    int size = 0;
    int kind = *path == 0 ? 0 : find_folder(path) >= 0 ? 2 : host_stat(path, &size);
    if (kind == 0)
        return -ENOENT;
    fill_stat(st, kind, size);
    return 0;
}

int __syscall_lstat64(const char *path, struct stat *st) { return __syscall_stat64(path, st); }

int __syscall_newfstatat(int dirfd, const char *path, struct stat *st, int flags) {
    return __syscall_stat64(path, st);
}

int __syscall_fstat64(int fd, struct stat *st) {
    int size = host_fstat(real_fd(fd));
    if (size < 0)
        return -EBADF;
    fill_stat(st, 1, size);
    return 0;
}

int __syscall_faccessat(int dirfd, const char *path, int mode, int flags) {
    int size;
    return find_folder(path) < 0 && host_stat(path, &size) == 0 ? -ENOENT : 0;
}

int __syscall_getcwd(char *buf, size_t size) {
    strcpy(buf, "/work");
    return 6;
}

int __syscall_ioctl(int fd, int op, ...) { return -ENOTTY; }
int __syscall_fcntl64(int fd, int cmd, ...) {
#ifdef HLX_PERL
    if (cmd == F_DUPFD || cmd == F_DUPFD_CLOEXEC) {
        va_list arguments;
        va_start(arguments, cmd);
        int from = va_arg(arguments, int);
        va_end(arguments);
        return real_fd(fd) < 0 ? -EBADF : new_fd(real_fd(fd), from);
    }
    if (cmd == F_GETFL)
        return real_fd(fd) < 0 ? -EBADF : O_RDWR;
#endif
    return 0;
}
int __syscall_mkdirat(int dirfd, const char *path, mode_t mode) { return make_folder(path); }
int __syscall_rmdir(const char *path) { return remove_folder(path); }
int __syscall_unlinkat(int dirfd, const char *path, int flags) {
    return flags & AT_REMOVEDIR ? remove_folder(path) : host_unlink(path);
}
int __syscall_renameat(int d1, const char *from, int d2, const char *to) { return -EPERM; }
ssize_t __syscall_readlinkat(int d, const char *path, char *buf, size_t n) { return -EINVAL; }
int __syscall_getdents64(int fd, void *dirp, size_t count) { return 0; }

/* The heap, which must end before the copy of the memory that the host may keep above it. */

extern unsigned char __heap_base;
static uintptr_t heap_end = (uintptr_t)&__heap_base;
static uintptr_t heap_limit = 0x7fff0000u;

uintptr_t *emscripten_get_sbrk_ptr(void) { return &heap_end; }

/* Copy of the memory from the first checkpoint, see `hlx_keep_copy`, or 0. */
static uintptr_t saved_copy;

/* Moves the copy, so that the heap can reach `end`. If there is no room for that, the copy is lost
   and the heap takes its place. */
static void make_room(int64_t end) {
    const int64_t headroom = 64 << 20, lists = 4 << 20;
    int64_t address = (end + headroom) & ~(int64_t)0xffff;
    if (2 * address + lists < 0x7fff0000 && emscripten_resize_heap(2 * address + lists)) {
        memmove((void *)(uintptr_t)address, (void *)saved_copy, heap_end);
        heap_limit = saved_copy = address;
    } else {
        saved_copy = 0;
        heap_limit = 0x7fff0000u;
    }
}

/* Grows the memory by more than needed, since hosts take about a millisecond each time. */
static int grow_memory(int64_t end) {
    const int64_t step = 16 << 20;
    return (end + step < 0x7fff0000 && emscripten_resize_heap((size_t)(end + step))) ||
           emscripten_resize_heap((size_t)end);
}

void *_sbrk64(int64_t increment) {
    uintptr_t old = heap_end;
    int64_t end = (int64_t)old + ((increment + 15) & ~(int64_t)15);
    if (saved_copy && end > (int64_t)heap_limit)
        make_room(end);
    if (end < (int64_t)(uintptr_t)&__heap_base || end > (int64_t)heap_limit ||
        (end > (int64_t)emscripten_get_heap_size() && !grow_memory(end))) {
        errno = ENOMEM;
        return (void *)-1;
    }
    heap_end = (uintptr_t)end;
    return (void *)old;
}

void *sbrk(intptr_t increment) { return _sbrk64(increment); }

#if defined HLX_XETEX || defined HLX_PDFTEX || defined HLX_LUATEX

#define EXTERN extern
#ifdef HLX_LUATEX
#include "ptexlib.h"
#define FILE_OF(input) (input)
#define EQTB eqtb
#define inopen in_open
#define inputfile input_file
#define readopen read_open
#define readfile read_file
#elif defined HLX_XETEX
#include "xetexd.h"
#define FILE_OF(input) ((input)->f)
#define EQTB zeqtb
#else
#include "pdftexd.h"
#define FILE_OF(input) (input)
#define EQTB zeqtb
#endif

/* Something that the host wants to know about happened since the last safe point. */
enum {
    EVENT_LINE = 1,
    EVENT_PAGE = 2,
    /* Instead of `EVENT_PAGE`, if this is no safe point. */
    EVENT_PAGE_ONLY = 4
};

IMPORT(watched) int host_watched(int fd);
IMPORT(safe_point) void host_safe_point(int events);
IMPORT(position) void host_position(int fd, int position);
IMPORT(tick) void host_tick(void);

static int events;
static int resumed;
static unsigned commands;
static unsigned expansions;

int hlx_is_resumed(void) { return resumed; }

/* Called after a line was read from `file`. */
void hlx_line_read(FILE *file) {
    if (!(events & EVENT_LINE) && host_watched(fileno(file)))
        events |= EVENT_LINE;
}

void hlx_page_shipped(void) { events |= EVENT_PAGE; }

/* Called before a page of LuaTeX, in case there was no safe point since the page before. */
void hlx_page_begins(void) {
    if (events & EVENT_PAGE) {
        events &= ~EVENT_PAGE;
        host_safe_point(EVENT_PAGE_ONLY);
    }
}

/* Called for every macro, so that the host can end a loop that never reaches a safe point. */
void hlx_expansion(void) {
    if ((++expansions & 0xfffff) == 0)
        host_tick();
}

/* Called before every command of `main_control`. */
void hlx_safe_point(void) {
    if (events != 0 || (++commands & 0x3fff) == 0) {
        int pending = events;
        events = 0;
        host_safe_point(pending);
    }
}

static void each_input(void (*visit)(FILE *)) {
    for (int i = 1; i <= inopen; i++)
        if (inputfile[i] != NULL)
            visit(FILE_OF(inputfile[i]));
    for (int i = 0; i < 16; i++)
        if (readopen[i] != 2 && readfile[i] != NULL)
            visit(FILE_OF(readfile[i]));
}

static void report_position(FILE *file) { host_position(fileno(file), (int)ftello(file)); }

/* Tells the host how far each open input was read. */
EMSCRIPTEN_KEEPALIVE void hlx_positions(void) { each_input(report_position); }

/* Hands buffered output to the host, except the DVI or PDF bytes that TeX still holds. */
EMSCRIPTEN_KEEPALIVE void hlx_flush(void) { fflush(NULL); }

#ifdef HLX_XETEX

/* Describes the DVI bytes that are not written yet, as two (address, length) pairs. */
EMSCRIPTEN_KEEPALIVE void hlx_pending_dvi(int *out) {
    int wrapped = dvilimit == halfbuf;
    out[0] = (int)(intptr_t)(dvibuf + halfbuf);
    out[1] = wrapped ? dvibufsize - halfbuf : 0;
    out[2] = (int)(intptr_t)dvibuf;
    out[3] = dviptr;
}

#elif defined HLX_LUATEX

/* The same for the bytes of the PDF file. */
EMSCRIPTEN_KEEPALIVE void hlx_pending_dvi(int *out) {
    PDF pdf = static_pdf;
    strbuf_s *buffer = pdf != NULL && pdf->os != NULL ? pdf->os->buf[PDFOUT_BUF] : NULL;
    out[0] = buffer ? (int)(intptr_t)buffer->data : 0;
    out[1] = buffer ? (int)strbuf_offset(buffer) : 0;
    out[2] = out[3] = 0;
}

#else

/* The same for the bytes of the PDF file, or of the DVI file if the document wants that. */
EMSCRIPTEN_KEEPALIVE void hlx_pending_dvi(int *out) {
    if (fixedpdfoutputset && fixedpdfoutput <= 0) {
        int wrapped = dvilimit == halfbuf;
        out[0] = (int)(intptr_t)(dvibuf + halfbuf);
        out[1] = wrapped ? dvibufsize - halfbuf : 0;
        out[2] = (int)(intptr_t)dvibuf;
        out[3] = dviptr;
        return;
    }
    out[0] = (int)(intptr_t)pdfopbuf;
    out[1] = pdfosmode ? pdfopptr : pdfptr;
    out[2] = out[3] = 0;
}

#endif

/* Leaving by throwing skips the code that gives stack space back, so the host does it. */
EMSCRIPTEN_KEEPALIVE uintptr_t hlx_stack(void) { return emscripten_stack_get_current(); }

void _emscripten_stack_restore(uintptr_t position);
EMSCRIPTEN_KEEPALIVE void hlx_restore_stack(uintptr_t position) {
    _emscripten_stack_restore(position);
}

static void drop_read_ahead(FILE *file) { fseeko(file, ftello(file), SEEK_SET); }

/* Continues after the host left a safe point by throwing or put back an older memory. */
EMSCRIPTEN_KEEPALIVE void hlx_resume(void) {
    resumed = 1;
    each_input(drop_read_ahead);
#ifdef HLX_LUATEX
    main_control();
    flush_node(text_dir_ptr);
    final_cleanup();
    close_files_and_terminate();
    do_final_end();
#else
    maincontrol();
    finalcleanup();
    closefilesandterminate();
    fflush(stdout);
    uexit(history == 0 || history == 1 ? 0 : 1);
#endif
}

/* Saved memory: a copy of the memory above the heap, against which later states are compared.

   Most of XeTeX's memory is unused or hardly ever written, so looking at all of it would take most
   of the time of an edit. Unused parts of its arrays are left out, and the tables with an entry for
   every Unicode character keep a list of the pages that were written. */

#define PAGE 4096u

EMSCRIPTEN_KEEPALIVE uint32_t hlx_heap_end(void) { return (uint32_t)heap_end; }

/* Where the copy is now. */
EMSCRIPTEN_KEEPALIVE uint32_t hlx_copy_address(void) { return (uint32_t)saved_copy; }

/* Tells an engine whose memory is from an earlier checkpoint where the copy is now. */
EMSCRIPTEN_KEEPALIVE void hlx_copy_moved(uint32_t address) { heap_limit = saved_copy = address; }

#ifdef HLX_LUATEX

/* LuaTeX takes most of its memory from the heap as it needs it. */
#define TABLE_COUNT 0
static unsigned char written[1];

#elif defined HLX_PDFTEX

/* pdfTeX has no table that is large enough for the list of written pages. */
#define TABLE_COUNT 0
#define EQTB_SIZE 30190
#define UNDEFINED_COMMAND 26627
static unsigned char written[1];

#else

/* First entry and end of the large tables in `eqtb`. `hooks.py` checks that only assignments that
   call `hlx_eqtb_write` change them. */
static const int tables[][2] = {
    {1, 2228225},       /* active characters and one-letter commands */
    {2256168, 8940840}, /* category, lower case, upper case, space factor and math codes */
    {8941183, 10055295} /* delimiter codes */
};
#define TABLE_COUNT 3
#define EQTB_SIZE 10055573
#define HASH_BASE 2228226
/* End of the names of commands outside `hash_extra`, which come before those of the fonts. */
#define FONT_ID_BASE 2245338
#define UNDEFINED_COMMAND 2254339

static unsigned char written[EQTB_SIZE / (PAGE / sizeof(memoryword)) + 2];

#endif

static uintptr_t page_up(const void *address) {
    return ((uintptr_t)address + PAGE - 1) & ~(uintptr_t)(PAGE - 1);
}
static uintptr_t page_down(const void *address) { return (uintptr_t)address & ~(uintptr_t)(PAGE - 1); }

#ifdef HLX_XETEX

/* Called before `eqtb[p]` changes. The first change of a page in the tables saves it. */
void hlx_eqtb_write(int p) {
    if (!saved_copy)
        return;
    uintptr_t page = page_down(&zeqtb[p]);
    for (int i = 0; i < TABLE_COUNT; i++) {
        /* The page at either end of a table has other entries, too, and counts as used memory. */
        if (page < page_up(&zeqtb[tables[i][0]]) || page >= page_down(&zeqtb[tables[i][1]]))
            continue;
        unsigned char *flag = &written[(page - page_down(zeqtb)) / PAGE];
        if (!*flag) {
            *flag = 1;
            memcpy((void *)(saved_copy + page), (void *)page, PAGE);
        }
    }
}

#endif

#ifndef HLX_LUATEX

/* Called for the `n`th command in `hash_extra`. What is behind the last one is not put back with
   older memory, so it may hold a later command. */
void hlx_new_command(int n) {
    memset(&hash[EQTB_SIZE + n], 0, sizeof *hash);
    zeqtb[EQTB_SIZE + n] = zeqtb[UNDEFINED_COMMAND];
}

#endif

/* Prepares for a copy of the memory at `address`. The heap moves it when it gets there. */
EMSCRIPTEN_KEEPALIVE void hlx_keep_copy(uint32_t address) {
    heap_limit = saved_copy = address;
    memset(written, 0, sizeof written);
}

static uint32_t *unused(uint32_t *out, const void *from, const void *to) {
    if (page_up(from) < page_down(to)) {
        *out++ = (uint32_t)page_up(from);
        *out++ = (uint32_t)page_down(to);
    }
    return out;
}

static int by_start(const void *a, const void *b) {
    uint32_t x = *(const uint32_t *)a, y = *(const uint32_t *)b;
    return (x > y) - (x < y);
}

/* Lists the [from, to) pairs of memory below `end` that may matter, without the large tables. */
EMSCRIPTEN_KEEPALIVE int hlx_used_ranges(uint32_t end, uint32_t *list) {
    uint32_t gaps[2 * (TABLE_COUNT + 8)], *next = gaps;
#ifdef HLX_XETEX
    for (int i = 0; i < TABLE_COUNT; i++)
        next = unused(next, &zeqtb[tables[i][0]], &zeqtb[tables[i][1]]);
    next = unused(next, &zeqtb[EQTB_SIZE + hashhigh + 1], &zeqtb[eqtbtop]);
    next = unused(next, &hash[hashoffset], &hash[HASH_BASE]);
    next = unused(next, &hash[FONT_ID_BASE + fontmax + 1], &hash[EQTB_SIZE]);
#endif
#ifndef HLX_LUATEX
    next = unused(next, &hash[EQTB_SIZE + hashhigh + 1], &hash[hashtop]);
    next = unused(next, &zmem[lomemmax + 1], &zmem[himemmin]);
    next = unused(next, &fontinfo[fmemptr], &fontinfo[fontmemsize]);
    next = unused(next, &strpool[poolptr], &strpool[poolsize]);
#endif
    qsort(gaps, (next - gaps) / 2, 2 * sizeof *gaps, by_start);

    int count = 0;
    uint32_t from = 0;
    for (uint32_t *gap = gaps; gap < next; gap += 2) {
        list[count++] = from;
        list[count++] = gap[0];
        from = gap[1];
    }
    list[count++] = from;
    list[count++] = end;
    return count / 2;
}

/* Lists the pages of the large tables that were written since the copy was made. */
EMSCRIPTEN_KEEPALIVE int hlx_written_pages(uint32_t *list) {
    int count = 0;
    for (uint32_t i = 0; i < sizeof written; i++)
        if (written[i])
            list[count++] = (uint32_t)page_down(EQTB) + i * PAGE;
    return count;
}

static int differs(uint32_t page) {
    const v128_t *a = (const v128_t *)(uintptr_t)page;
    const v128_t *b = (const v128_t *)(saved_copy + page);
    for (int i = 0; i < 256; i += 8) {
        v128_t d = wasm_v128_xor(a[i], b[i]);
        for (int k = 1; k < 8; k++)
            d = wasm_v128_or(d, wasm_v128_xor(a[i + k], b[i + k]));
        if (wasm_v128_any_true(d))
            return 1;
    }
    return 0;
}

/* Lists the pages in `count` ranges and in the large tables that differ from their copy. */
EMSCRIPTEN_KEEPALIVE int hlx_changed_pages(const uint32_t *ranges, int count, uint32_t *list) {
    int changed = 0;
    for (int i = 0; i < count; i++)
        for (uint32_t page = ranges[2 * i]; page < ranges[2 * i + 1]; page += PAGE)
            if (differs(page))
                list[changed++] = page;
    return changed + hlx_written_pages(list + changed);
}

#endif

#ifndef HLX_PERL
/* Runs a command to its end and gives its output as a file. The host carries out what it knows, and
   the output of any other command is empty, as with a program that is not installed. */
FILE *popen(const char *command, const char *mode) {
    static int count;
    char path[32];
    if (*mode != 'r')
        return fopen("/tmp/hlx-pipe-in", "w");
    size_t size = strlen(command) + sizeof path + 4;
    char *line = malloc(size);
    if (!line)
        return NULL;
    snprintf(path, sizeof path, "/tmp/hlx-pipe-%d", ++count);
    snprintf(line, size, "%s > %s", command, path);
    int status = system(line);
    free(line);
    FILE *output = status < 0 ? NULL : fopen(path, "r");
    return output ? output : fopen("/dev/null", "r");
}

int pclose(FILE *file) { return fclose(file); }
#endif
