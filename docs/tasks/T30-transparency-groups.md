# T30: Transparency groups and blend modes

- **Milestone:** M7: Full LaTeX everywhere
- **Where:** `hlx-scene`, `hlx-pdf-inc`, `hlx-backend-tex`
- **Depends on:** T21, T26

## Objective

Overlapping shapes in a group with an opacity look like one shape, and `blend mode=multiply` mixes
colours, as in the PDF of pdfLaTeX. Until now the overlap was darker and blending was left out.

## Decisions

- A `GroupItem` is a layer if it has an opacity, a blend mode, or is isolated or a knockout group. Its
  children are drawn first, and the result is put onto the page as one picture.
- `hlx-pdf-inc` writes a layer as a form XObject with `/Group`. A layer with a single simple item needs no
  form: a graphics state in the page has the same result and keeps the files small.
- As PDF has it, an opacity set by `gs` goes to each item. Only a form with `/Group` is a layer. A form
  without one passes its opacity on to the items inside.
- In tagged exports, a layer is one piece of marked content, since marks inside forms would need a
  structure tree of their own.

## Requirements

1. `gs` with `/ca`, `/CA` and `/BM` applies to text, paths, images and forms, with XeTeX and pdfTeX.
   `/Isolated` and `/Knockout` of a group are kept.
2. The opacity and the blend mode begin anew inside a group.
3. Edits replace the forms of a page, and the old ones count as unused bytes.
4. Forms can use graphics states and patterns that the page defines, also after the form, as PGF writes
   them for XeTeX.
5. Hashes include all of this, so a changed blend mode is drawn again.

## Out of scope

Soft masks on whole groups, and colour spaces of groups. The renderer of the live preview (`hayro`) treats
all groups as isolated and knows no knockout groups; other viewers draw them.

## Acceptance

- Unit tests for each requirement, and `qpdf --check` on live, edited and exported files.
- TikZ drawings with both engines, compared with TeX Live by pixels.
- No paper of the scoreboard gets worse.
