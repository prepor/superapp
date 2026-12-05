//! Deterministic writable demo filesystem (`MemDisk`) for headless, GPUI, and JNI tests.
//! Never touches the user's real disk.

use std::io::{Cursor, Write};
use std::sync::Arc;

use crate::disk::{Disk, MemDisk};

/// Builds a rich deterministic writable demo filesystem with folders, Markdown, Rust code,
/// a valid PNG, a valid multi-page PDF with links, a ZIP archive, a symlink, and a dotfile.
pub fn build_demo_disk(trash_supported: bool) -> Arc<MemDisk> {
    let mem = Arc::new(MemDisk::new(trash_supported));
    let home = mem.home_dir();
    let ts_recent = 1_796_342_400; // 2026-12-04
    let ts_older = 1_793_836_800; // 2026-11-05

    mem.seed_dir(home.join("Documents"), ts_recent);
    mem.seed_dir(home.join("Downloads"), ts_recent);
    mem.seed_dir(home.join("Projects"), ts_older);

    mem.seed_file(
        home.join("README.md"),
        b"# Superapp Files\n\nFast keyboard-first file browser and **universal viewer**.\n\n- Markdown renders natively via `RichDocument`\n- Press `V` to toggle raw source\n".to_vec(),
        ts_recent,
    );
    mem.seed_file(
        home.join("notes.txt"),
        b"Quarterly review checklist:\n1. Ship Files browser\n2. Verify 120 FPS Overview zoom\n3. Deploy to Fold 8\n".to_vec(),
        ts_older,
    );
    mem.seed_file(
        home.join(".env"),
        b"SUPERAPP_ENV=demo\nLOG_LEVEL=info\n".to_vec(),
        ts_older,
    );
    mem.seed_file(
        home.join("Projects/main.rs"),
        b"fn main() {\n    println!(\"hello from superapp files\");\n}\n".to_vec(),
        ts_recent,
    );
    mem.seed_file(
        home.join("Downloads/diagram.png"),
        sample_png_bytes(),
        ts_recent,
    );
    mem.seed_file(
        home.join("Downloads/spec.pdf"),
        sample_pdf_bytes(),
        ts_recent,
    );
    mem.seed_file(
        home.join("Downloads/bundle.zip"),
        sample_zip_bytes(),
        ts_older,
    );
    mem.seed_file(
        home.join("Documents/meeting.md"),
        b"## Design Sync\n\nConfirmed atomic non-overwriting file ops and `(dev, ino)` undo.\n".to_vec(),
        ts_recent,
    );
    mem.seed_symlink(
        home.join("latest-readme.md"),
        "README.md",
        ts_recent,
    );
    mem
}

/// Generates a minimal valid 4x4 monochrome PNG.
pub fn sample_png_bytes() -> Vec<u8> {
    let mut img = image::RgbaImage::new(4, 4);
    for (x, y, px) in img.enumerate_pixels_mut() {
        let v = if (x + y) % 2 == 0 { 0x22 } else { 0xEE };
        *px = image::Rgba([v, v, v, 0xFF]);
    }
    let mut out = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut out, image::ImageFormat::Png)
        .expect("encode sample png");
    out.into_inner()
}

/// Generates a minimal valid 2-page PDF with text and an HTTPS link annotation.
pub fn sample_pdf_bytes() -> Vec<u8> {
    use std::fmt::Write as _;
    let s1 = "BT /F1 18 Tf 50 700 Td (Superapp Files PDF Demo) Tj 0 -30 Td (Page 1 Portrait) Tj ET";
    let s2 = "BT /F1 18 Tf 50 520 Td (Page 2 Landscape) Tj ET";
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 5 0 R >> >> /Contents 6 0 R /Annots [8 0 R] >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 792 612] /Resources << /Font << /F1 5 0 R >> >> /Contents 7 0 R >>".to_string(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_string(),
        format!("<< /Length {} >>\nstream\n{s1}\nendstream", s1.len()),
        format!("<< /Length {} >>\nstream\n{s2}\nendstream", s2.len()),
        "<< /Type /Annot /Subtype /Link /Rect [50 660 260 690] /A << /S /URI /URI (https://example.com) >> >>".to_string(),
    ];
    let mut out = "%PDF-1.4\n".to_string();
    let mut offsets = Vec::new();
    for (i, obj) in objects.iter().enumerate() {
        offsets.push(out.len());
        writeln!(out, "{} 0 obj\n{obj}\nendobj", i + 1).unwrap();
    }
    let xref = out.len();
    writeln!(out, "xref\n0 {}", objects.len() + 1).unwrap();
    writeln!(out, "0000000000 65535 f ").unwrap();
    for off in offsets {
        writeln!(out, "{off:010} 00000 n ").unwrap();
    }
    write!(
        out,
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
        objects.len() + 1
    )
    .unwrap();
    out.into_bytes()
}

/// Generates a minimal valid ZIP archive with two entries for archive peek testing.
pub fn sample_zip_bytes() -> Vec<u8> {
    let mut buf = Cursor::new(Vec::new());
    {
        let mut zw = zip::ZipWriter::new(&mut buf);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        zw.add_directory("bundle/", opts).expect("zip dir");
        zw.start_file("bundle/hello.txt", opts).expect("zip file");
        zw.write_all(b"hello archive").expect("zip write");
        zw.start_file("bundle/data.json", opts).expect("zip file 2");
        zw.write_all(b"{\"ok\":true}").expect("zip write 2");
        zw.finish().expect("zip finish");
    }
    buf.into_inner()
}
