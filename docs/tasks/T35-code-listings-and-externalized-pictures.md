# T35: Code listings and externalized pictures

- **Milestone:** M7: Full LaTeX everywhere
- **Where:** `hlx-shell` (new), `hlx-backend-wasmtex`, `hlx-wasm`, `web/`, `tools/pygments-wasm` (new), `tools/xetex-wasm`,
  `tools/pdftex-wasm`, `tools/luatex-wasm`
- **Depends on:** T29, T32, T34

## Objective

Documents that need `-shell-escape` for `minted` or for TikZ externalization look as they do with TeX Live, on the command line
and in the web page. Both ended with an error until now.

## Decisions

- The engines run with `-shell-escape`, which `minted` asks for. This is safe, since they are in a sandbox where `system` is a
  function of the host. No command of a document ever starts a program.
- `hlx-shell` reads the commands and carries out the few that `minted` needs, on the files of the run: `mkdir`, `rm`, `mv`,
  `cp`, `touch`, `command -v`, `uname`, `pygmentize`, and the Python code for the option `autogobble`. Everything else fails like
  a program that is not installed. The command line and the web page share this code.
- Pygments itself highlights the code, in Python for WebAssembly. Any other highlighter would give other colours.
- A run of Python takes about 0.3 s, so TeX does not wait for it. The code first gets the form that Pygments gives it,
  but no colours. After the pass, one run of Python does all listings that are missing, and TeX goes on from the first of
  them. So edits show as fast as before.
- A result belongs to the options and the code, and is a file of the project that the pass has looked for. The usual rules for
  changed files then decide what has to be typeset again.
- Files that commands write are not kept for the next pass, which gives the commands again.
- A command whose output TeX reads (`\input{|...}`, `\openin`, `io.popen`) goes the same way. `popen` of the engines writes the
  output to a file first. The output of an unknown command is empty, as in TeX Live. `svg` and `hardwrap` rely on that.
- Pictures that TikZ would let another run of LaTeX make are typeset in place. They look the same, edits to them show at once,
  and `\ref` works in them. Only pictures that are placed relative to the page (`remember picture, overlay`) can differ.
- A finished picture that comes with the project is used if its `.md5` file fits the source. The data that it was made of may
  be missing. Without an `.md5` file, nothing tells whether the source has changed, and the picture is used, too.
- A lexer in the project (`pygmentize -x`) is a program. It runs in the sandbox, sees no other file of the project, and is
  stopped after a fixed number of steps, which is the same on all hosts.

## Requirements

1. Pages are the same as those of TeX Live with Pygments of the same version, with all four engines.
2. An edited document is the same as a new one.
3. An unknown language is a warning that names it, besides the error of `minted`.
4. Without the files of Pygments, code has no colours, and a warning says so.
5. The project's own files are never changed or removed.

## Out of scope

`minted` 3 with its own program `latexminted`, and other programs such as Inkscape and gnuplot.

## Acceptance

- Documents with `minted` and `\tikzexternalize` have the same pixels as with TeX Live.
- Tests with the real engines on the command line and in the web page.
- No paper of the scoreboard gets worse.
