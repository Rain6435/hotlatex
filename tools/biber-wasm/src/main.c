/* Runs Biber in Perl.
 *
 * Loading Biber's 300 Perl modules takes about as long as its work on a small bibliography. All of
 * that happens while Perl compiles `hlx-biber.pl`, and once it is done nothing is left on the
 * stack. So the host may copy the memory at `hlx_safe_point` and start later runs from there with
 * `hlx_resume`, as it does with TeX.
 */
#include <emscripten.h>
#include <emscripten/stack.h>
#include <stdlib.h>

#include "EXTERN.h"
#include "perl.h"
#include "XSUB.h"

#define IMPORT(module, name) __attribute__((import_module(module), import_name(#name))) extern

IMPORT("hlx", tick) void host_tick(void);
IMPORT("hlx", safe_point) void host_safe_point(int events);
IMPORT("wasi_snapshot_preview1", args_sizes_get) int host_args_sizes(size_t *count, size_t *size);
IMPORT("wasi_snapshot_preview1", args_get) int host_args(char **list, char *buffer);

/* The modules with C code, each with the name that its start function has. */
#define EACH_MODULE(X)                                                                             \
    X("B", boot_B)                                                                                 \
    X("Clone", boot_Clone)                                                                         \
    X("Cwd", boot_Cwd)                                                                             \
    X("Data::Dumper", boot_Data__Dumper)                                                           \
    X("DateTime", boot_DateTime)                                                                   \
    X("Digest::MD5", boot_Digest__MD5)                                                             \
    X("Encode", boot_Encode)                                                                       \
    X("Encode::Byte", boot_Encode__Byte)                                                           \
    X("Encode::CN", boot_Encode__CN)                                                               \
    X("Encode::JP", boot_Encode__JP)                                                               \
    X("Encode::KR", boot_Encode__KR)                                                               \
    X("Encode::Symbol", boot_Encode__Symbol)                                                       \
    X("Encode::TW", boot_Encode__TW)                                                               \
    X("Encode::Unicode", boot_Encode__Unicode)                                                     \
    X("Fcntl", boot_Fcntl)                                                                         \
    X("File::Glob", boot_File__Glob)                                                               \
    X("I18N::Langinfo", boot_I18N__Langinfo)                                                       \
    X("IO", boot_IO)                                                                               \
    X("List::MoreUtils::XS", boot_List__MoreUtils__XS)                                             \
    X("List::Util", boot_List__Util)                                                               \
    X("MIME::Base64", boot_MIME__Base64)                                                           \
    X("Math::BigInt::FastCalc", boot_Math__BigInt__FastCalc)                                       \
    X("POSIX", boot_POSIX)                                                                         \
    X("Params::Util", boot_Params__Util)                                                           \
    X("Params::Validate::XS", boot_Params__Validate__XS)                                           \
    X("PerlIO::encoding", boot_PerlIO__encoding)                                                   \
    X("PerlIO::scalar", boot_PerlIO__scalar)                                                       \
    X("Socket", boot_Socket)                                                                       \
    X("Sort::Key", boot_Sort__Key)                                                                 \
    X("Storable", boot_Storable)                                                                   \
    X("Sub::Identify", boot_Sub__Identify)                                                         \
    X("Sub::Name", boot_Sub__Name)                                                                 \
    X("Sys::Hostname", boot_Sys__Hostname)                                                         \
    X("Text::BibTeX", boot_Text__BibTeX)                                                           \
    X("Text::CSV_XS", boot_Text__CSV_XS)                                                           \
    X("Time::HiRes", boot_Time__HiRes)                                                             \
    X("Unicode::Collate", boot_Unicode__Collate)                                                   \
    X("Unicode::LineBreak", boot_Unicode__LineBreak)                                               \
    X("Unicode::Normalize", boot_Unicode__Normalize)                                               \
    X("Variable::Magic", boot_Variable__Magic)                                                     \
    X("XML::LibXML", boot_XML__LibXML)                                                             \
    X("XString", boot_XString)                                                                     \
    X("attributes", boot_attributes)                                                               \
    X("autovivification", boot_autovivification)                                                   \
    X("mro", boot_mro)                                                                             \
    X("re", boot_re)

#define DECLARE(name, start) XS(start);
EXTERN_C void boot_DynaLoader(pTHX_ CV *cv);
EACH_MODULE(DECLARE)

static void add_modules(pTHX) {
    newXS("DynaLoader::boot_DynaLoader", boot_DynaLoader, __FILE__);
#define ADD(name, start) newXS(name "::bootstrap", start, __FILE__);
    EACH_MODULE(ADD)
}

static PerlInterpreter *my_perl;

/* The loop in which Perl runs a program. The host gets a chance to end it now and then. */
static int run_operations(pTHX) {
    static unsigned count;
    OP *op = PL_op;
    while ((PL_op = op = op->op_ppaddr(aTHX)))
        if ((++count & 0xfffff) == 0)
            host_tick();
    TAINT_NOT;
    return 0;
}

/* Replaces @ARGV with the arguments of this run, which the host may have changed. */
static void take_arguments(void) {
    size_t count = 0, size = 0;
    host_args_sizes(&count, &size);
    char **list = malloc(count * sizeof *list + 1), *buffer = malloc(size + 1);
    if (list == NULL || buffer == NULL)
        abort();
    host_args(list, buffer);
    AV *arguments = GvAVn(PL_argvgv);
    av_clear(arguments);
    for (size_t i = 1; i < count; i++)
        av_push(arguments, newSVpv(list[i], 0));
    free(list);
    free(buffer);
}

EMSCRIPTEN_KEEPALIVE uintptr_t hlx_stack(void) { return emscripten_stack_get_current(); }

void _emscripten_stack_restore(uintptr_t position);
EMSCRIPTEN_KEEPALIVE void hlx_restore_stack(uintptr_t position) {
    _emscripten_stack_restore(position);
}

/* Does the work, with all modules loaded. */
EMSCRIPTEN_KEEPALIVE void hlx_resume(void) {
    take_arguments();
    perl_run(my_perl);
    exit(perl_destruct(my_perl));
}

int main(void) {
    static char *start[] = {"perl", "-I/texmf/perl/lib", "/texmf/perl/bin/hlx-biber.pl", NULL};
    char **arguments = start;
    int count = 3;
    /* The order of Perl's hashes must not depend on the run. */
    setenv("PERL_HASH_SEED", "0", 1);
    setenv("PERL_PERTURB_KEYS", "0", 1);
    PERL_SYS_INIT3(&count, &arguments, &environ);
    my_perl = perl_alloc();
    if (my_perl == NULL)
        return 2;
    perl_construct(my_perl);
    PL_perl_destruct_level = 0;
    PL_runops = run_operations;
    PL_exit_flags |= PERL_EXIT_DESTRUCT_END;
    if (perl_parse(my_perl, add_modules, count, arguments, NULL) != 0)
        return perl_destruct(my_perl);
    host_safe_point(0);
    hlx_resume();
}
