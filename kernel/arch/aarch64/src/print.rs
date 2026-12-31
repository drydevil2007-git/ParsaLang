//! Print pipeline (Milestone 27): render a text file (Latin and
//! Persian, shaped + bidi-ordered with the vendored RTL module and
//! the font_fa glyph atlas) to a real PDF 1.4 document saved in
//! ramfs. Each page is rasterized into a 612x792 RGB bitmap and
//! embedded as an uncompressed Image XObject; this sidesteps printer
//! drivers (docs/COMPAT.md's render-to-PDF path) and gives an
//! artifact any browser or PDF viewer can open. Honest limit: no
//! printer hardware driver yet; output is a PDF file on ParsaFS.

use crate::font_fa;
use crate::rtl;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

pub const PAGE_W: usize = 612;
pub const PAGE_H: usize = 792;
const MARGIN: usize = 48;
const LINE_H: usize = 30;
const LINES_PER_PAGE: usize = 21;

pub struct PrintStats {
    pub pages: usize,
    pub lines: usize,
    pub persian_lines: usize,
    pub text_lines: usize,
    pub bytes: usize,
}

/// Escape a Latin line for a PDF literal string; non-ASCII lines are
/// skipped (Persian pages stay raster images, Latin pages also get an
/// invisible selectable text layer).
fn pdf_latin_text(line: &str) -> String {
    if !line.is_ascii() {
        return String::new();
    }
    let mut out = String::new();
    for ch in line.chars() {
        match ch {
            '\t' => out.push(' '),
            ' '..='~' => {
                if ch == '(' || ch == ')' || ch == '\\' {
                    out.push('\\');
                }
                out.push(ch);
            }
            _ => {}
        }
    }
    out.trim_end().to_string()
}

fn scale23(v: i32) -> i32 {
    (v * 2).div_euclid(3)
}

fn glyph_advance(ch: char) -> i32 {
    font_fa::glyph(ch).map_or(8, |g| scale23(g.advance as i32).max(1))
}

fn line_width(line: &str) -> i32 {
    if rtl::has(line) {
        rtl::line(line).iter().map(|s| glyph_advance(s.ch)).sum()
    } else {
        line.chars().filter(|&c| c >= ' ').map(glyph_advance).sum()
    }
}

struct Canvas {
    px: Vec<u8>,
}

impl Canvas {
    fn new() -> Self {
        let mut px = vec![0u8; PAGE_W * PAGE_H * 3];
        for chunk in px.chunks_mut(3) {
            chunk[0] = 252;
            chunk[1] = 251;
            chunk[2] = 247;
        }
        Canvas { px }
    }

    fn blend(&mut self, x: i32, y: i32, a: u8, ink: [u8; 3]) {
        if x < 0 || y < 0 || x as usize >= PAGE_W || y as usize >= PAGE_H || a == 0 {
            return;
        }
        let idx = ((y as usize) * PAGE_W + x as usize) * 3;
        let a = a as u32;
        for c in 0..3 {
            let d = self.px[idx + c] as u32;
            self.px[idx + c] = ((d * (15 - a) + ink[c] as u32 * a) / 15) as u8;
        }
    }

    fn draw_glyph(&mut self, x: i32, baseline: i32, ch: char, ink: [u8; 3]) -> i32 {
        let Some(g) = font_fa::glyph(ch) else {
            return 8;
        };
        let gx = x + scale23(g.x_off as i32);
        let gy = baseline + scale23(g.y_off as i32);
        let dw = scale23(g.w as i32).max(0);
        let dh = scale23(g.h as i32).max(0);
        for dy in 0..dh {
            let row = (dy * 3 / 2) as usize;
            for dx in 0..dw {
                let col = (dx * 3 / 2) as usize;
                let a = font_fa::alpha(g, col, row);
                if a > 0 {
                    self.blend(gx + dx, gy + dy, a, ink);
                }
            }
        }
        glyph_advance(ch)
    }

    fn draw_line(&mut self, baseline: i32, line: &str, ink: [u8; 3]) {
        let width = line_width(line);
        let rtl_line = rtl::starts_rtl(line)
            || (rtl::has(line) && !line.chars().any(|c| c.is_ascii_alphabetic()));
        let mut cx = if rtl_line {
            (PAGE_W - MARGIN) as i32 - width
        } else {
            MARGIN as i32
        };
        if rtl::has(line) {
            for seen in rtl::line(line) {
                cx += self.draw_glyph(cx, baseline, seen.ch, ink);
            }
        } else {
            for ch in line.chars() {
                if ch == '\t' {
                    cx += 24;
                } else if ch >= ' ' {
                    cx += self.draw_glyph(cx, baseline, ch, ink);
                }
            }
        }
    }

    fn draw_rule(&mut self, y: usize) {
        for x in MARGIN..(PAGE_W - MARGIN) {
            self.blend(x as i32, y as i32, 15, [120, 120, 130]);
        }
    }
}

fn write_obj(out: &mut Vec<u8>, offsets: &mut Vec<usize>, id: usize, body: &[u8]) {
    if offsets.len() <= id {
        offsets.resize(id + 1, 0);
    }
    offsets[id] = out.len();
    out.extend_from_slice(format!("{} 0 obj\n", id).as_bytes());
    out.extend_from_slice(body);
    out.extend_from_slice(b"\nendobj\n");
}

/// Render `text` (with a header `title`) into a PDF 1.4 document.
pub fn render_pdf(text: &str, title: &str) -> (Vec<u8>, PrintStats) {
    let lines: Vec<&str> = text.lines().collect();
    let pages_count = ((lines.len() + LINES_PER_PAGE - 1) / LINES_PER_PAGE).max(1);
    let persian_lines = lines.iter().filter(|l| rtl::has(l)).count();
    let text_lines = lines.iter().filter(|l| !pdf_latin_text(l).is_empty()).count();
    let mut canvases: Vec<Canvas> = Vec::new();
    let ink = [24u8, 26u8, 34u8];
    let muted = [110u8, 112u8, 122u8];
    for p in 0..pages_count {
        let mut c = Canvas::new();
        c.draw_line(62, title, ink);
        c.draw_rule(72);
        let start = p * LINES_PER_PAGE;
        let end = (start + LINES_PER_PAGE).min(lines.len());
        for (i, line) in lines[start..end].iter().enumerate() {
            c.draw_line(104 + (i as i32) * (LINE_H as i32), line, ink);
        }
        let footer = format!("ParsaOS print - page {} of {}", p + 1, pages_count);
        c.draw_line(PAGE_H as i32 - 32, &footer, muted);
        canvases.push(c);
    }

    let mut out: Vec<u8> = Vec::new();
    out.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");
    let mut offsets: Vec<usize> = Vec::new();
    let page_id = |i: usize| 3 + i * 3;
    let content_id = |i: usize| 4 + i * 3;
    let image_id = |i: usize| 5 + i * 3;

    write_obj(&mut out, &mut offsets, 1, b"<< /Type /Catalog /Pages 2 0 R >>");
    let mut kids = String::new();
    for i in 0..pages_count {
        kids.push_str(&format!("{} 0 R ", page_id(i)));
    }
    write_obj(
        &mut out,
        &mut offsets,
        2,
        format!("<< /Type /Pages /Kids [{}] /Count {} >>", kids.trim(), pages_count).as_bytes(),
    );
    for (i, c) in canvases.iter().enumerate() {
        let page_body = format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {} {}] /Resources << /XObject << /Im0 {} 0 R >> /Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >> >> >> /Contents {} 0 R >>",
            PAGE_W, PAGE_H, image_id(i), content_id(i)
        );
        write_obj(&mut out, &mut offsets, page_id(i), page_body.as_bytes());
        let mut content = format!("q {} 0 0 {} 0 0 cm /Im0 Do Q\n", PAGE_W, PAGE_H);
        let title_txt = pdf_latin_text(title);
        if !title_txt.is_empty() {
            content.push_str(&format!(
                "BT /F1 12 Tf 3 Tr 1 0 0 1 {} {} Tm ({}) Tj ET\n",
                MARGIN,
                PAGE_H as i32 - 62,
                title_txt
            ));
        }
        let start = i * LINES_PER_PAGE;
        let end = (start + LINES_PER_PAGE).min(lines.len());
        for (li, line) in lines[start..end].iter().enumerate() {
            let t = pdf_latin_text(line);
            if t.is_empty() {
                continue;
            }
            let baseline = 104 + li * LINE_H;
            content.push_str(&format!(
                "BT /F1 12 Tf 3 Tr 1 0 0 1 {} {} Tm ({}) Tj ET\n",
                MARGIN,
                PAGE_H as i32 - baseline as i32,
                t
            ));
        }
        let footer_txt = format!("ParsaOS print - page {} of {}", i + 1, pages_count);
        content.push_str(&format!(
            "BT /F1 10 Tf 3 Tr 1 0 0 1 {} {} Tm ({}) Tj ET\n",
            MARGIN,
            PAGE_H as i32 - (PAGE_H as i32 - 32),
            footer_txt
        ));
        let mut cbody = Vec::new();
        cbody.extend_from_slice(
            format!("<< /Length {} >>\nstream\n", content.len()).as_bytes(),
        );
        cbody.extend_from_slice(content.as_bytes());
        cbody.extend_from_slice(b"endstream");
        write_obj(&mut out, &mut offsets, content_id(i), &cbody);
        let mut ibody = Vec::new();
        ibody.extend_from_slice(
            format!(
                "<< /Type /XObject /Subtype /Image /Width {} /Height {} /ColorSpace /DeviceRGB /BitsPerComponent 8 /Length {} >>\nstream\n",
                PAGE_W, PAGE_H, c.px.len()
            )
            .as_bytes(),
        );
        ibody.extend_from_slice(&c.px);
        ibody.extend_from_slice(b"\nendstream");
        write_obj(&mut out, &mut offsets, image_id(i), &ibody);
    }
    let obj_count = 2 + pages_count * 3;
    let xref_off = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n", obj_count + 1).as_bytes());
    out.extend_from_slice(b"0000000000 65535 f \n");
    for id in 1..=obj_count {
        out.extend_from_slice(format!("{:010} 00000 n \n", offsets[id]).as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{}\n%%EOF\n",
            obj_count + 1, xref_off
        )
        .as_bytes(),
    );
    let bytes = out.len();
    (
        out,
        PrintStats {
            pages: pages_count,
            lines: lines.len(),
            persian_lines,
            text_lines,
            bytes,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pdf_structure() {
        let text = "Hello print\nسلام دنیا\nline 3";
        let (pdf, st) = render_pdf(text, "Test Document");
        assert_eq!(st.pages, 1);
        assert_eq!(st.lines, 3);
        assert_eq!(st.persian_lines, 1);
        assert_eq!(st.text_lines, 2);
        assert_eq!(st.bytes, pdf.len());
        assert!(pdf.starts_with(b"%PDF-1.4\n"));
        assert!(pdf.ends_with(b"%%EOF\n"));
        let s = String::from_utf8_lossy(&pdf[..2000.min(pdf.len())]);
        assert!(s.contains("/Type /Catalog"));
        assert!(s.contains("/Subtype /Image"));
        assert!(s.contains("/Width 612 /Height 792"));
        let full = String::from_utf8_lossy(&pdf);
        assert!(full.contains("/BaseFont /Helvetica"));
        assert!(full.contains("3 Tr"));
        assert!(full.contains("(Hello print) Tj"));
        assert!(full.contains("(line 3) Tj"));
        let tail = String::from_utf8_lossy(&pdf[pdf.len() - 400..]);
        assert!(tail.contains("startxref"));
        assert!(tail.contains("/Root 1 0 R"));
    }

    #[test]
    fn paginates_long_text() {
        let text: String = (0..45).map(|i| format!("line {}\n", i)).collect();
        let (_, st) = render_pdf(&text, "Long");
        assert_eq!(st.pages, 3);
        assert_eq!(st.lines, 45);
    }
}
