#!/usr/bin/env python3
"""Generate the ParsaOS Persian presentation-form glyph atlas.

The kernel's RTL engine (kernel/text/rtl.rs, vendored from justOS)
shapes logical Persian/Arabic text into Unicode presentation forms
(U+FB50..U+FEFC) in visual order. This script renders bitmaps for
exactly the codepoints that engine can emit -- every initial /
medial / final / isolated form in its `forms()` table, the lam-alef
ligatures, vowel marks, Persian and Arabic-Indic digits, the
punctuation the ISIRI 9147 keymap produces -- plus the unshaped base
letters as a fallback and printable ASCII for mixed EN/FA lines.

Font sources (both SIL Open Font License 1.1; see NOTICE.md):
  - Arabic script: Noto Sans Arabic Regular
    (default /usr/share/fonts/truetype/noto/NotoSansArabic-Regular.ttf)
  - Latin / symbols: Liberation Sans Regular
    (default /usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf)

Glyphs are rendered at a fixed pixel size with PIL/FreeType in basic
(unshaped) layout -- the presentation forms are already shaped, so
no further shaping must happen -- and stored as variable-size
4-bit alpha bitmaps with per-glyph advance and ink offsets relative
to the pen position on the baseline. Joining strokes meet because
the advance widths are the font's own.

Output: kernel/arch/aarch64/src/font_fa.rs plus chunk modules in
kernel/arch/aarch64/src/font_fa/ (glyphs.rs, alpha_*.rs), each kept
small (<55KB) so files can be pushed through size-limited tooling
(committed; regenerate with `python3 tools/gen_font.py` from the
repository root).
Requires: python3 + Pillow.
"""
import argparse
import os
import sys

from PIL import Image, ImageDraw, ImageFont

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(HERE)
DEFAULT_OUT = os.path.join(REPO, "kernel/arch/aarch64/src/font_fa.rs")
SIZE = 36  # px em size the atlas is rendered at


def arabic_codepoints():
    """Every codepoint kernel/text/rtl.rs can emit, plus fallbacks."""
    cps = set()
    # Presentation forms from rtl.rs forms(): (join, [iso, final, initial, medial])
    # Join::Right letters emit iso/final; Join::Both emit all four.
    right = [0xFE81, 0xFE83, 0xFE85, 0xFE87, 0xFE8D, 0xFE93, 0xFEA9,
             0xFEAB, 0xFEAD, 0xFEAF, 0xFEED, 0xFB50, 0xFB8A, 0xFBA4]
    for first in right:
        cps.update((first, first + 1))
    both = [0xFE89, 0xFE8F, 0xFE95, 0xFE99, 0xFE9D, 0xFEA1, 0xFEA5,
            0xFEF1, 0xFB56, 0xFB7A, 0xFB8E, 0xFB92, 0xFBFC]
    both += [0xFEB1 + 4 * i for i in range(8)]   # seen..ghain U+0633..U+063A
    both += [0xFED1 + 4 * i for i in range(7)]   # feh..heh    U+0641..U+0647
    for first in both:
        cps.update(range(first, first + 4))
    cps.add(0xFE80)                              # hamza, never joins
    cps.update((0xFEEF, 0xFEF0, 0xFBE8, 0xFBE9))  # alef maksura U+0649
    cps.update(range(0xFEF5, 0xFEFD))            # lam-alef ligatures
    # Passed through unshaped by rtl.rs / produced by the keymap:
    cps.add(0x0640)                              # tatweel
    cps.update(range(0x064B, 0x0660))            # vowel marks
    cps.add(0x0670)                              # superscript alef
    cps.update(range(0x06F0, 0x06FA))            # Persian digits ۰-۹
    cps.update(range(0x0660, 0x066A))            # Arabic-Indic digits ٠-٩
    cps.update((0x060C, 0x061B, 0x061F,          # ، ؛ ؟
                0x066A, 0x066B, 0x066C,          # ٪ ٫ ٬
                0xFD3E, 0xFD3F, 0xFDFC))         # ﴾ ﴿ ﷼
    # Unshaped base letters, as a fallback if one ever reaches the
    # renderer without shaping.
    cps.update(range(0x0621, 0x063B))
    cps.update(range(0x0641, 0x064B))
    cps.update((0x0671, 0x067E, 0x0686, 0x0698,
                0x06A9, 0x06AF, 0x06C0, 0x06CC))
    return sorted(cps)


def latin_codepoints():
    """Printable ASCII plus the symbols the FA keymap can produce."""
    cps = list(range(0x20, 0x7F))
    cps += [0x00AB, 0x00BB, 0x00B0, 0x00D7, 0x00F7,   # « » ° × ÷
            0x2010, 0x2022, 0x2026, 0x20AC, 0x2212]   # ‐ • … € −
    return sorted(cps)


def render_glyph(font, cp):
    """Render one codepoint; return (advance, x_off, y_off, w, h, alpha).

    Offsets are the ink box relative to the pen origin on the
    baseline: x_off right, y_off down (so ascenders are negative).
    alpha is a list of rows of 0..15 values.
    """
    ch = chr(cp)
    advance = round(font.getlength(ch))
    canvas = Image.new("L", (192, 192), 0)
    draw = ImageDraw.Draw(canvas)
    origin = (64, 96)  # pen x, baseline y
    draw.text(origin, ch, font=font, fill=255, anchor="ls")
    bbox = canvas.getbbox()
    if bbox is None:  # space and friends: advance only
        return advance, 0, 0, 0, 0, []
    x0, y0, x1, y1 = bbox
    crop = canvas.crop(bbox)
    px = crop.load()
    alpha = [[px[x, y] >> 4 for x in range(crop.width)]
             for y in range(crop.height)]
    return advance, x0 - origin[0], y0 - origin[1], crop.width, crop.height, alpha


def is_notdef(font, cp):
    """True if the font has no glyph for cp (renders .notdef)."""
    def mask(c):
        img = Image.new("L", (192, 192), 0)
        ImageDraw.Draw(img).text((64, 96), c, font=font, fill=255, anchor="ls")
        return img.tobytes()
    return mask(chr(cp)) == mask("\ue000")  # private use: always .notdef


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--arabic-font",
                    default="/usr/share/fonts/truetype/noto/NotoSansArabic-Regular.ttf")
    ap.add_argument("--latin-font",
                    default="/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf")
    ap.add_argument("--size", type=int, default=SIZE)
    ap.add_argument("--out", default=DEFAULT_OUT)
    args = ap.parse_args()

    fonts = {}
    for label, path in (("arabic", args.arabic_font), ("latin", args.latin_font)):
        if not os.path.exists(path):
            sys.exit(f"font not found: {path}")
        fonts[label] = ImageFont.truetype(
            path, args.size, layout_engine=ImageFont.Layout.BASIC)

    plan = [(cp, "arabic") for cp in arabic_codepoints()]
    plan += [(cp, "latin") for cp in latin_codepoints()]
    plan.sort()

    glyphs = []       # (cp, advance, x_off, y_off, w, h, blob_offset)
    blob = bytearray()
    missing = []
    for cp, label in plan:
        font = fonts[label]
        if cp != 0x20 and is_notdef(font, cp):
            missing.append(cp)
            continue
        advance, x_off, y_off, w, h, alpha = render_glyph(font, cp)
        offset = len(blob)
        flat = [a for row in alpha for a in row]
        if len(flat) % 2:
            flat.append(0)
        for i in range(0, len(flat), 2):
            blob.append((flat[i] << 4) | flat[i + 1])
        glyphs.append((cp, advance, x_off, y_off, w, h, offset))

    if missing:
        sys.exit("missing glyphs: " + " ".join(f"U+{cp:04X}" for cp in missing))

    # Split output: font_fa.rs (types + lookup + alpha assembly) and
    # chunk modules under font_fa/ so every generated file stays
    # under ~55KB (push tooling argument-length limit).
    ALPHA_CHUNK = 6000  # bytes per alpha_*.rs (~36KB of Rust text)
    alpha_chunks = [blob[i:i + ALPHA_CHUNK]
                    for i in range(0, len(blob), ALPHA_CHUNK)]

    glyph_lines = [
        "//! Glyph table chunk, generated by `tools/gen_font.py`",
        "//! -- do not edit by hand. See ../font_fa.rs.",
        "",
        "use super::Glyph;",
        "",
        f"/// {len(glyphs)} glyphs, sorted by codepoint.",
        f"pub(super) static GLYPHS: [Glyph; {len(glyphs)}] = [",
    ]
    for cp, advance, x_off, y_off, w, h, offset in glyphs:
        glyph_lines.append(
            f"    Glyph {{ cp: 0x{cp:04X}, advance: {advance}, x_off: {x_off}, "
            f"y_off: {y_off}, w: {w}, h: {h}, off: {offset} }},")
    glyph_lines.append("];")
    glyph_lines.append("")

    lines = []
    lines.append("//! Persian/Arabic presentation-form glyph atlas + Latin,")
    lines.append("//! generated by `tools/gen_font.py` -- do not edit by hand.")
    lines.append("//!")
    lines.append("//! Glyphs rendered at %dpx from Noto Sans Arabic Regular" % args.size)
    lines.append("//! (Arabic script) and Liberation Sans Regular (Latin),")
    lines.append("//! both under the SIL Open Font License 1.1; see NOTICE.md.")
    lines.append("//! Bitmaps are variable-size 4-bit alpha (high nibble first,")
    lines.append("//! row-major); offsets are the ink box relative to the pen")
    lines.append("//! origin on the baseline (x right, y down).")
    lines.append("//!")
    lines.append("//! The glyph table and alpha bitmaps live in chunk modules")
    lines.append("//! under `font_fa/` (glyphs.rs, alpha_*.rs) so each file")
    lines.append("//! stays small; ALPHA is reassembled here at compile time.")
    lines.append("")
    lines.append("mod glyphs;")
    for i in range(len(alpha_chunks)):
        lines.append(f"mod alpha_{i};")
    lines.append("")
    lines.append("/// One glyph: codepoint, advance width, ink-box offset and")
    lines.append("/// size, and the offset of its alpha bitmap in [`ALPHA`].")
    lines.append("#[derive(Clone, Copy)]")
    lines.append("pub struct Glyph {")
    lines.append("    pub cp: u16,")
    lines.append("    pub advance: u8,")
    lines.append("    pub x_off: i8,")
    lines.append("    pub y_off: i8,")
    lines.append("    pub w: u8,")
    lines.append("    pub h: u8,")
    lines.append("    pub off: u32,")
    lines.append("}")
    lines.append("")
    lines.append(f"/// {len(glyphs)} glyphs, sorted by codepoint.")
    lines.append("pub static GLYPHS: &[Glyph] = &glyphs::GLYPHS;")
    lines.append("")
    lines.append(f"/// Packed 4-bit alpha bitmaps ({len(blob)} bytes total),")
    lines.append("/// reassembled from the alpha_* chunk modules.")
    lines.append(f"static ALPHA_BUF: [u8; {len(blob)}] = {{")
    lines.append(f"    let mut buf = [0u8; {len(blob)}];")
    lines.append("    let mut i = 0;")
    for ci in range(len(alpha_chunks)):
        lines.append(f"    let chunk = &alpha_{ci}::ALPHA;")
        lines.append("    let mut j = 0;")
        lines.append("    while j < chunk.len() { buf[i] = chunk[j]; i += 1; j += 1; }")
    lines.append("    buf")
    lines.append("};")
    lines.append("pub static ALPHA: &[u8] = &ALPHA_BUF;")
    lines.append("")
    lines.append("/// Look up a glyph by character (binary search).")
    lines.append("pub fn glyph(c: char) -> Option<&'static Glyph> {")
    lines.append("    let cp = u16::try_from(c as u32).ok()?;")
    lines.append("    GLYPHS.binary_search_by_key(&cp, |g| g.cp).ok().map(|i| &GLYPHS[i])")
    lines.append("}")
    lines.append("")
    lines.append("/// Alpha (0..=15) of pixel (x, y) of glyph `g`.")
    lines.append("pub fn alpha(g: &Glyph, x: usize, y: usize) -> u8 {")
    lines.append("    let i = y * g.w as usize + x;")
    lines.append("    let byte = ALPHA[g.off as usize + i / 2];")
    lines.append("    if i % 2 == 0 { byte >> 4 } else { byte & 0x0F }")
    lines.append("}")
    lines.append("")

    out_dir = os.path.dirname(args.out)
    chunk_dir = os.path.join(out_dir, "font_fa")
    os.makedirs(chunk_dir, exist_ok=True)
    # Remove stale chunks from previous generations.
    for name in os.listdir(chunk_dir):
        if name == "glyphs.rs" or (name.startswith("alpha_")
                                   and name.endswith(".rs")):
            os.remove(os.path.join(chunk_dir, name))
    with open(args.out, "w", encoding="utf-8") as f:
        f.write("\n".join(lines))
    with open(os.path.join(chunk_dir, "glyphs.rs"), "w",
              encoding="utf-8") as f:
        f.write("\n".join(glyph_lines))
    for ci, chunk in enumerate(alpha_chunks):
        cl = [
            "//! Alpha bitmap chunk, generated by `tools/gen_font.py`",
            "//! -- do not edit by hand. See ../font_fa.rs.",
            "",
            f"pub(super) static ALPHA: [u8; {len(chunk)}] = [",
        ]
        for i in range(0, len(chunk), 16):
            cl.append("    " + " ".join(f"0x{b:02X},"
                                         for b in chunk[i:i + 16]))
        cl.append("];")
        cl.append("")
        with open(os.path.join(chunk_dir, f"alpha_{ci}.rs"), "w",
                  encoding="utf-8") as f:
            f.write("\n".join(cl))
    print(f"{args.out} + font_fa/ ({len(alpha_chunks)} alpha chunks): "
          f"{len(glyphs)} glyphs, {len(blob)} alpha bytes")


if __name__ == "__main__":
    main()
