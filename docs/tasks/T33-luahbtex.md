# T33: LuaLaTeX documents

- **Milestone:** M7: Full LaTeX everywhere
- **Where:** `hlx-backend-wasmtex`, `hlx-backend-tex`, `hlx-pdf-inc`, `web/`, `tools/luatex-wasm` (new), `tools/xetex-wasm`
- **Depends on:** T26, T28, T29, T32

## Objective

A document for LuaLaTeX looks as with TeX Live's `lualatex`, on the command line and in the web page, and
edits show as fast as with the other engines. Until now XeLaTeX typeset such documents, and everything that
runs Lua code failed.

## Decisions

- The real LuaHBTeX runs, compiled to WebAssembly like the other engines. Its file is a TeX file, and not part
  of the repository.
- As with pdfTeX, the pages come from the PDF that the engine is still writing. LuaTeX does not embed
  fonts in it, because `hlx` does that itself.
- Documents with `fontspec` alone still use XeLaTeX. It starts faster, needs less memory, and gives nearly the same
  pages. A comment like `% !TeX program = lualatex`, a package or class that needs Lua, `\directlua` in the
  preamble, or an error that asks for LuaTeX choose LuaLaTeX.
- `luaotfload` needs between half a second and a minute to read a font. This is done when the TeX files are
  packed, for all fonts of TeX Live. Fonts of a project are read once per session.
- LuaTeX fills much of its memory after the first checkpoint. A checkpoint that differs much from the full copy
  replaces it, and keeps what was there for the ones before.
- Lua may change what is already in a file, unlike TeX. A file goes on as a copy when a checkpoint needs its old contents.
- Where the text of glyphs is not what the font's `/ToUnicode` says, the PDF has an `/ActualText`.

## Requirements

1. Pages are the same as those of TeX Live's `lualatex`.
2. Text can be copied and searched, also for glyphs that Unicode has no character for.
3. An edited document is the same as a new one, also if a font of the project is replaced.
4. Lua code sees the project and the TeX tree only, and starts no programs. The limits for time, memory and output hold.
5. Without the files of LuaHBTeX, XeLaTeX typesets these documents, as before.
6. The web page downloads LuaHBTeX only for documents that use it.

## Out of scope

Plain LuaTeX, ConTeXt, `luajithbtex`, and loading of C libraries (`ffi`).

## Acceptance

- 25 documents that cover Lua code, node callbacks, fonts, mathematics, scripts from Arabic to Devanagari, Chinese,
  Japanese, `luamplib`, `microtype`, `beamer`, `pgfplots`, link annotations and attachments look like those of
  TeX Live, in both places.
- Tests with the real engine on the command line and in the web page.
- No paper of the scoreboard gets worse.
