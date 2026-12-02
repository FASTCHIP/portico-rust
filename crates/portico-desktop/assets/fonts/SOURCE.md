# Interface font asset

`Cantarell-VF.otf` — Cantarell, version 0.311 (`CantarellVF`, family name `Cantarell`).

- Upstream: <https://gitlab.gnome.org/GNOME/cantarell-fonts>
- Copyright: `Copyright 2019 The Cantarell Project Authors`
- License: SIL Open Font License 1.1 — full text in `LICENSE-OFL-1.1.txt`
- Variability: single `wght` axis, 100..800, default 400. Named instances:
  Thin 100, Light 300, Regular 400, Bold 700, ExtraBold 800.
- Coverage: 1223 glyphs — Latin, Cyrillic (А-я, Ё/ё, Ґ/ґ, Ў/ў), typographic
  punctuation (`№ « » — – …`).
- Format: OpenType/CFF2 (`OTTO`), units per em 1000, hhea ascender 983,
  descender -217, line gap 0.

`sha256: 9e144c48e9d9acb43ebd5085001b83e6b6843e60e1dff3ddcb702fe40c7bd4e4`

The file is shipped unmodified and embedded with `include_bytes!` from
`crates/portico-desktop/src/ui_fonts.rs`, so nothing is read from the system at
runtime and no Windows font file is redistributed. Weight selection passes
`wght` 300/400/700 as a variation coordinate (`FontTweak::coords`), which makes
`epaint`/`harfrust` instance the real outlines at one and the same font size —
no scaling, no colour change, no synthetic emboldening.

`LICENSE-OFL-1.1.txt` is the verbatim OFL 1.1 text that ships with the
`epaint_default_fonts` crate (`fonts/OFL.txt`), i.e. the same license body the
font declares in its `name` table (`ID 13`/`ID 14` -> <http://scripts.sil.org/OFL>).