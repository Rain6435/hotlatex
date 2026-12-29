"""Collects the Perl files that Biber may load.

Usage: python3 -I pack-perl.py PERL_LIB OUT DIRECTORY...

PERL_LIB is the `lib` folder of the Perl that the engine was built from, and each DIRECTORY another
folder with Perl modules, such as /usr/share/perl5 with the packages that Biber depends on. OUT gets
`lib`, which `biber.wasm` reads at /texmf/perl/lib, and `bin` with Biber itself. `origins.txt` lists
where the files come from, for their licences.
"""

import os
import re
import shutil
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
# Modules for the network, for other systems and for other programs' output.
LEAVE_OUT = re.compile(
    r"(LWP|HTTP|Win32|XML/LibXSLT|MacOS|VMS|Mac|CPAN|Test|Test2|Module/Build|ExtUtils|TAP|App|"
    r"Gtk|Net|DBI|Apache|Mojo|PPI|threads|IO/Socket|IO/Compress|IO/Uncompress|Compress|Archive|"
    r"Win32API|DateTime/TimeZone/(?!Catalog|Floating|Local|OffsetOnly|OlsonDB|UTC)|Encode/EBCDIC|"
    r"Pod/Perldoc|Module/CoreList|Term/ReadLine|Unicode/CharName)(/|\.pm$)"
)
# Files that are read by name.
DATA = [
    "auto/Data",
    "Biber",
    "Business/ISBN",
    "DateTime/Locale",
    "Encode",
    "Log/Log4perl",
    "Specio",
    "Unicode/Collate",
    "XML/LibXML",
    "unicore/To",
    "unicore/lib",
    "unicore/Blocks.txt",
    "unicore/CombiningClass.pl",
    "unicore/Decomposition.pl",
    "unicore/Name.pl",
    "unicore/Name.pm",
    "unicore/NamedSequences.txt",
    "unicore/SpecialCasing.txt",
    "unicore/UCD.pl",
    "unicore/version",
]
STARTS = ["Config.pm", "Config_heavy.pl", "utf8.pm", "feature.pm", "PerlIO/scalar.pm",
          "PerlIO/encoding.pm", "Tie/Hash/NamedCapture.pm", "bytes_heavy.pl",
          # These are named in variables.
          "Pod/Text.pm", "B/Hooks/EndOfScope/XS.pm", "Variable/Magic.pm", "Params/Validate/XS.pm",
          "Text/CSV_XS.pm", "List/SomeUtils/PP.pm", "Regexp/Common/balanced.pm"]
LOADS = re.compile(r"\b(?:use|no|require|base|parent|load_class|load)\b([^;]*)", re.S)
NAME = re.compile(r"\b([A-Za-z_]\w*(?:(?:::|/)\w+)*)(?:\.pm)?\b")


def main():
    perl_lib, out, *others = sys.argv[1:]
    roots = [perl_lib, *others]
    done = set()
    # The files of Perl itself come from its source package.
    origins = {"/usr/bin/perl", "/usr/bin/biber"}

    def find(name):
        return next((r for r in roots if os.path.isfile(os.path.join(r, name))), None)

    def add(name):
        if name in done or LEAVE_OUT.match(name):
            return
        root = find(name)
        if root is None:
            return
        done.add(name)
        if root != perl_lib:
            origins.add(os.path.join(root, name))
        target = os.path.join(out, "lib", name)
        os.makedirs(os.path.dirname(target), exist_ok=True)
        with open(os.path.join(root, name), "rb") as file:
            contents = file.read()
        code = contents
        if name.endswith(".pm"):
            # What follows is documentation, unless the module reads it.
            code = re.sub(rb"(?ms)^=[a-zA-Z].*?(^=cut\b[^\n]*\n|\Z)", keep_lines, contents)
            if not re.search(rb"\bDATA\b", contents):
                code = re.split(rb"(?m)^__END__\b", code)[0]
            if not re.search(rb"(?m)^__(DATA|END)__", code):
                contents = code
        with open(target, "wb") as file:
            file.write(contents)
        if name.endswith((".pm", ".pl")) and not name.startswith("unicore/"):
            scan(code.decode("utf-8", "replace"))

    def scan(code):
        code = re.sub(r"(?m)^\s*#.*$", "", code)
        for load in LOADS.finditer(code):
            for module in NAME.findall(load[1]):
                add(module.replace("::", "/") + ".pm")

    shutil.rmtree(out, ignore_errors=True)
    os.makedirs(os.path.join(out, "bin"))
    for start in STARTS:
        add(start)
    for entry in DATA:
        for root in roots:
            path = os.path.join(root, entry)
            if os.path.isfile(path):
                add(entry)
            for folder, _, files in os.walk(path):
                for file in sorted(files):
                    if not file.endswith((".pod", ".so", ".bs", ".e2x", ".h")):
                        add(os.path.relpath(os.path.join(folder, file), root))
    for source in ["/usr/bin/biber", os.path.join(HERE, "src/hlx-biber.pl")]:
        with open(source, encoding="utf-8") as file:
            scan(file.read())
        shutil.copy(source, os.path.join(out, "bin"))
    with open(os.path.join(out, "origins.txt"), "w", encoding="utf-8") as file:
        file.writelines(f"{origin}\n" for origin in sorted(origins))
    print(f"{len(done)} files, {sum(os.path.getsize(os.path.join(out, 'lib', n)) for n in done) >> 10} KB")


def keep_lines(match):
    """Error messages give line numbers."""
    return b"\n" * match[0].count(b"\n")


main()
