"""Compiles Perl and the modules with C code for WebAssembly.

Usage: python3 -I compile.py WORK JOBS FLAGS

The native build in WORK/native has written all C code of Perl, and noted in WORK/commands how it
compiled it. This repeats these commands with `emcc` and a changed `config.h`. The modules that do
not come with Perl follow. WORK/objects gets the list of object files.
"""

import concurrent.futures
import os
import pathlib
import re
import shlex
import shutil
import subprocess
import sys

WORK, JOBS, FLAGS = pathlib.Path(sys.argv[1]), int(sys.argv[2]), sys.argv[3]
HERE = pathlib.Path(__file__).resolve().parent
NATIVE, PERL, MODULES, SRC = WORK / "native", WORK / "perl", WORK / "modules", WORK / "src"
# Perl and its modules must agree on all of these.
PERL_FLAGS = shlex.split(FLAGS) + shlex.split(
    "-DNO_LOCALE -fno-strict-aliasing -fwrapv -include fcntl.h -Wno-implicit-function-declaration"
    " -Wno-incompatible-pointer-types -Wno-int-conversion"
)

# Types, for 32-bit pointers with 64-bit integers.
TYPES = {
    "LONGSIZE": "4", "PTRSIZE": "4", "Size_t_size": "4", "QUADKIND": "3",
    "IVTYPE": "long long", "UVTYPE": "unsigned long long",
    "I64TYPE": "long long", "U64TYPE": "unsigned long long",
    "IVdf": '"lld"', "UVuf": '"llu"', "UVof": '"llo"', "UVxf": '"llx"', "UVXf": '"llX"',
}  # fmt: skip

# What glibc has, but not Emscripten or a program without an operating system.
MISSING = """HAS_BACKTRACE HAS_CRYPT HAS_CTERMID HAS_DLADDR HAS_DRAND48_PROTO HAS_DUPLOCALE HAS_FORK
    HAS_FREELOCALE HAS_GETSPNAM HAS_GNULIBC HAS_MADVISE HAS_MMAP HAS_MPROTECT HAS_MSG HAS_MSYNC
    HAS_MUNMAP HAS_NEWLOCALE HAS_PRCTL HAS_PRCTL_SET_NAME HAS_PROCSELFEXE HAS_SBRK_PROTO HAS_SEM
    HAS_SHM HAS_SIGACTION HAS_SIGSETJMP HAS_STRTOD_L HAS_STRTOLD_L HAS_STRXFRM_L HAS_SYSCALL
    HAS_USELOCALE I_CRYPT I_DLFCN I_EXECINFO I_SHADOW PROCSELFEXE_PATH""".split()

# Parts of Perl's build that Biber does not need, or that are for the build itself.
LEAVE_OUT = re.compile(
    r"/UU\t|/(Encode/EBCDIC|ext/(re|File-DosGlob|Hash-Util(-FieldHash)?|Opcode|PerlIO-mmap"
    r"|PerlIO-via)|cpan/(Digest-SHA|Time-Piece))\t|-DPERL_IS_MINIPERL|generate_uudmap"
    r"|(perl|perlmini|opmini|universalmini|miniperl)main\.c"
)

SOMBOK = SRC / "sombok"
BTPARSE = "btparse/src"
# Source package, XS file, file with the version, further flags, further sources
THIRD_PARTY = [
    ("libautovivification-perl", "autovivification.xs", "lib/autovivification.pm", "", []),
    ("libclone-perl", "Clone.xs", "Clone.pm", "", []),
    ("libdatetime-perl", "DateTime.xs", "lib/DateTime.pm", "", []),
    ("liblist-moreutils-xs-perl", "XS.xs", "lib/List/MoreUtils/XS.pm", "", []),
    ("libparams-util-perl", "Util.xs", "lib/Params/Util.pm", "", []),
    ("libparams-validate-perl", "lib/Params/Validate/XS.xs", "lib/Params/Validate/XS.pm", "-Ic", []),
    ("libsort-key-perl", "Key.xs", "lib/Sort/Key.pm", "", []),
    ("libsub-identify-perl", "Identify.xs", "lib/Sub/Identify.pm", "", []),
    ("libsub-name-perl", "Name.xs", "lib/Sub/Name.pm", "", []),
    ("libtext-bibtex-perl", "xscode/BibTeX.xs", "lib/Text/BibTeX.pm",
     f"-I{BTPARSE} -Ibtparse/pccts -Ixscode", ["xscode/btxs_support.c", f"{BTPARSE}/*.c"]),
    ("libtext-csv-xs-perl", "CSV_XS.xs", "CSV_XS.pm", "", []),
    ("libunicode-linebreak-perl", "LineBreak.xs", "lib/Unicode/LineBreak.pm", "-Isombok/include",
     ["sombok/lib/[a-z]*.c", "sombok/lib/8.0.0.c"]),
    ("libvariable-magic-perl", "Magic.xs", "lib/Variable/Magic.pm", "", []),
    ("libxml-libxml-perl", "LibXML.xs", "LibXML.pm",
     f"-DHAVE_UTF8 -DNO_XML_LIBXML_THREADS -I{WORK}/libxml2/include",
     ["Av_CharPtrPtr.c", "dom.c", "perl-libxml-mm.c", "perl-libxml-sax.c", "xpath.c"]),
    ("libxstring-perl", "XString.xs", "lib/XString.pm", "", []),
]  # fmt: skip


def write_config():
    config = (NATIVE / "config.h").read_text(encoding="utf-8")
    for name, value in TYPES.items():
        config, count = re.subn(
            rf"(?m)^#(\s*)define(\s+){name}(\s).*$", rf"#\1define {name} {value}", config
        )
        if count == 0:
            sys.exit(f"config.h does not define {name}")
    # The reentrant functions are for threads.
    names = [*MISSING, *re.findall(r"(?m)^#\s*define\s+(HAS_\w+_R)\b", config)]
    config = re.sub(
        rf"(?m)^#\s*define\s+({'|'.join(map(re.escape, names))})\b.*$", r"#undef \1", config
    )
    config = re.sub(r"(?m)^#\s*define\s+(\w+_R_PROTO)\b.*$", r"#define \1 0", config)
    (PERL / "config.h").write_text(config, encoding="utf-8")


def perl_jobs():
    """Yields the compile commands of Perl, changed for emcc."""
    seen = set()
    for line in (WORK / "commands").read_text(encoding="utf-8").splitlines():
        folder, command = line.split("\t")
        words = shlex.split(command)
        sources = [word for word in words if word.endswith(".c")]
        if LEAVE_OUT.search(line) or len(sources) != 1:
            continue
        folder = PERL / pathlib.Path(folder).relative_to(NATIVE)
        output = words[words.index("-o") + 1] if "-o" in words else sources[0][:-2] + ".o"
        target = folder / output
        if target in seen or not (folder / sources[0]).exists():
            continue
        seen.add(target)
        kept = [
            word
            for word in words
            if word.startswith(("-D", "-I"))
            and not word.startswith(("-I/usr", "-D_LARGEFILE", "-D_FILE_OFFSET"))
        ]
        yield folder, [*kept, "-c", sources[0], "-o", output], target


def module_jobs():
    """Translates the other modules to C and yields their compile commands."""
    for package, xs, versioned, flags, sources in THIRD_PARTY:
        folder = MODULES / package
        shutil.copytree(SRC / package, folder)
        if package == "libtext-bibtex-perl":
            write_btparse_config(folder / BTPARSE)
        if package == "libunicode-linebreak-perl":
            shutil.rmtree(folder / "sombok", ignore_errors=True)
            shutil.copytree(SOMBOK, folder / "sombok")
            write_sombok_header(folder / "sombok/include")
        if package == "liblist-moreutils-xs-perl":
            known = ["TIME_H", "STDLIB_H", "STRING_H", "STDINT_H", "INTTYPES_H", "LONG_LONG",
                     "SIZE_T", "SSIZE_T"]
            text = "".join(f"#define HAVE_{name} 1\n" for name in known)
            (folder / "LMUconfig.h").write_text(text, encoding="utf-8")

        library = NATIVE / "lib"
        typemaps = ["-typemap", str(library / "ExtUtils/typemap")]
        if (folder / "typemap").exists():
            typemaps += ["-typemap", str(folder / "typemap")]
        translated = subprocess.run(
            [NATIVE / "perl", f"-I{library}", library / "ExtUtils/xsubpp", *typemaps,
             os.path.basename(xs)],
            cwd=(folder / xs).parent, capture_output=True, check=True,
        )  # fmt: skip
        code = xs[:-3] + ".c"
        (folder / code).write_bytes(translated.stdout)

        module = (folder / versioned).read_text(encoding="utf-8")
        version = re.search(r"VERSION\s*=\s*['\"]?([0-9._]+)", module)[1]
        defines = [f'-DVERSION="{version}"', f'-DXS_VERSION="{version}"', f"-I{PERL}"]
        found = [str(p.relative_to(folder)) for name in sources for p in sorted(folder.glob(name))]
        for source in [code, *found]:
            output = source[:-2] + ".o"
            command = [*defines, *shlex.split(flags), "-c", source, "-o", output]
            yield folder, command, folder / output


def write_btparse_config(folder):
    config = (folder / "bt_config.h.in").read_text(encoding="utf-8")
    config = re.sub(r"(?m)^#\[%.*$", "", config)
    config = re.sub(r"\[%\s*F?PACKAGE\s*%\]", '"btparse"', config)
    config = re.sub(r"\[%\s*VERSION\s*%\]", '"btparse"', config)
    for name in ["ALLOCA_H", "VSNPRINTF", "STRLCAT"]:
        config += f"#define HAVE_{name} 1\n"
    (folder / "bt_config.h").write_text(config, encoding="utf-8")


def write_sombok_header(folder):
    header = (folder / "sombok.h.in").read_text(encoding="utf-8")
    header = header.replace("@PACKAGE_VERSION@", "2.4.0")
    header = header.replace("@SOMBOK_UNICHAR_T@", "unsigned int")
    header = header.replace(
        "@SOMBOK_UNICHAR_T_IS_UNSIGNED_INT@", "#define SOMBOK_UNICHAR_T_IS_UNSIGNED_INT"
    )
    header = re.sub(r"(?m)^@SOMBOK_UNICHAR_T_IS_\w+@$", "", header)
    (folder / "sombok.h").write_text(header, encoding="utf-8")


def own_jobs():
    folder = WORK / "own"
    folder.mkdir(exist_ok=True)
    host = HERE.parent / "xetex-wasm/src/host.c"
    yield folder, ["-DHLX_PERL", f"-I{HERE}/src", "-c", str(host), "-o", "host.o"], folder / "host.o"
    for name in ["main", "stubs"]:
        command = ["-DPERL_CORE", f"-I{PERL}", "-c", f"{HERE}/src/{name}.c", "-o", f"{name}.o"]
        yield folder, command, folder / f"{name}.o"


def run(job):
    folder, command, _ = job
    done = subprocess.run(
        ["emcc", *PERL_FLAGS, *command], cwd=folder, capture_output=True, text=True, check=False
    )
    if done.returncode != 0:
        sys.stderr.write(f"{folder}: {shlex.join(command)}\n{done.stderr}\n")
    return done.returncode


def main():
    for folder in [PERL, MODULES]:
        shutil.rmtree(folder, ignore_errors=True)
    shutil.copytree(NATIVE, PERL, ignore=shutil.ignore_patterns("*.o", "*.a", "perl", "miniperl", "t"))
    write_config()
    jobs = [*perl_jobs(), *module_jobs(), *own_jobs()]
    print(f"compiling {len(jobs)} files")
    with concurrent.futures.ThreadPoolExecutor(JOBS) as pool:
        if any(pool.map(run, jobs)):
            sys.exit("some files did not compile")
    (WORK / "objects").write_text("\n".join(str(job[2]) for job in jobs) + "\n", encoding="utf-8")


main()
