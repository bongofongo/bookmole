//! PDFs built to make reading one slow, large or deep: each is read on a thread with a 2 MB
//! stack, as an import's worker has, and must be done well inside bounds of time and memory a
//! build that does not cap that cost cannot meet.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::RecvTimeoutError;
use std::time::Duration;

use bookmole::diagnostic::Diagnostic;
use bookmole::pdf_helper::Operation;
use bookmole::preview::PdfScan;

mod common;

const BOUND: Duration = Duration::from_secs(60);
/// Most memory reading one of these files may take, the test's own included: a build that let
/// lopdf hold or decode what they ask for passes a gigabyte.
const MEMORY_BOUND: u64 = 768 << 20;

const TEXT: &[u8] = b"BT /F1 12 Tf 72 700 Td (Middlemarch is a novel) Tj ET\n";
const HIGHLIGHT: &[u8] = b"<< /Type /Annot /Subtype /Highlight /Rect [72 695 300 712] /QuadPoints [72 712 300 712 72 695 300 695] >>";
const COURIER: &[u8] =
    b"<< /Type /Font /Subtype /Type1 /BaseFont /Courier /Encoding /WinAnsiEncoding >>";

/// The file `objects` make, with a cross-reference table.
fn pdf(objects: &BTreeMap<u32, Vec<u8>>) -> Vec<u8> {
    aliased(objects, &[])
}

/// [`pdf`], its table also giving each of `aliases` a further number for the object it names.
fn aliased(objects: &BTreeMap<u32, Vec<u8>>, aliases: &[(u32, u32)]) -> Vec<u8> {
    let mut out = b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n".to_vec();
    let mut offsets = BTreeMap::new();
    for (n, body) in objects {
        offsets.insert(*n, out.len());
        out.extend_from_slice(format!("{n} 0 obj\n").as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }
    for (n, same) in aliases {
        offsets.insert(*n, offsets[same]);
    }
    let size = offsets.keys().max().map_or(1, |m| m + 1);
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {size}\n0000000000 65535 f \n").as_bytes());
    for n in 1..size {
        match offsets.get(&n) {
            Some(o) => out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes()),
            None => out.extend_from_slice(b"0000000000 65535 f \n"),
        }
    }
    out.extend_from_slice(
        format!("trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").as_bytes(),
    );
    out
}

fn stream(data: &[u8], dict: &[u8]) -> Vec<u8> {
    let mut out = format!("<< /Length {} ", data.len()).into_bytes();
    out.extend_from_slice(dict);
    out.extend_from_slice(b" >>\nstream\n");
    out.extend_from_slice(data);
    out.extend_from_slice(b"\nendstream");
    out
}

fn form(content: &[u8]) -> Vec<u8> {
    stream(
        content,
        b"/Type /XObject /Subtype /Form /BBox [0 0 612 792]",
    )
}

/// A zlib stream of empty stored blocks, `bytes` long, that inflates to `inflated`.
fn slow_zlib(bytes: usize, inflated: &[u8]) -> Vec<u8> {
    let mut out = vec![0x78, 0x01];
    if let [byte] = inflated {
        out.extend_from_slice(&[0x00, 0x01, 0x00, 0xfe, 0xff, *byte]);
    }
    for _ in 0..(bytes / 5).max(1) {
        out.extend_from_slice(&[0x00, 0x00, 0x00, 0xff, 0xff]);
    }
    out.extend_from_slice(&[0x01, 0x00, 0x00, 0xff, 0xff]);
    let (mut a, mut b) = (1u32, 0u32);
    for byte in inflated {
        a = (a + u32::from(*byte)) % 65521;
        b = (b + a) % 65521;
    }
    out.extend_from_slice(&((b << 16) | a).to_be_bytes());
    out
}

fn flate(data: &[u8], dict: &[u8]) -> Vec<u8> {
    let mut d = b"/Filter /FlateDecode ".to_vec();
    d.extend_from_slice(dict);
    stream(data, &d)
}

/// One catalog over `pages` pages, each drawing `contents` with `resources`, marked once.
fn pages(pages: u32, contents: &[u8], resources: &[u8]) -> BTreeMap<u32, Vec<u8>> {
    let mut objects = BTreeMap::new();
    objects.insert(1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
    objects.insert(10, COURIER.to_vec());
    objects.insert(5, HIGHLIGHT.to_vec());
    let mut kids = Vec::new();
    for p in 0..pages {
        let mut page = b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents ".to_vec();
        page.extend_from_slice(contents);
        page.extend_from_slice(b" /Annots [5 0 R] /Resources ");
        page.extend_from_slice(resources);
        page.extend_from_slice(b" >>");
        objects.insert(1000 + p, page);
        kids.push(format!("{} 0 R", 1000 + p));
    }
    objects.insert(
        2,
        format!(
            "<< /Type /Pages /Kids [{}] /Count {pages} >>",
            kids.join(" ")
        )
        .into_bytes(),
    );
    objects
}

const FORM_RESOURCES: &[u8] = b"<< /Font << /F1 10 0 R >> /XObject << /X 100 0 R >> >>";

/// Fonts `/G0`... each its own object of `font`, set in turn on one page.
fn fonts(count: u32, font: &[u8], mut objects: BTreeMap<u32, Vec<u8>>) -> BTreeMap<u32, Vec<u8>> {
    let mut named = b"<< /Font << /F1 10 0 R ".to_vec();
    let mut content = Vec::new();
    for k in 0..count {
        objects.insert(10_000 + k, font.to_vec());
        named.extend_from_slice(format!("/G{k} {} 0 R ", 10_000 + k).as_bytes());
        content.extend_from_slice(format!("BT /G{k} 12 Tf 72 700 Td (A) Tj ET\n").as_bytes());
    }
    named.extend_from_slice(b">> >>");
    content.extend_from_slice(TEXT);
    let mut page = pages(1, b"4 0 R", &named);
    page.insert(4, stream(&content, b""));
    page.append(&mut objects);
    page
}

fn write(dir: &Path, bytes: &[u8]) -> PathBuf {
    let path = dir.join("hostile.pdf");
    std::fs::write(&path, bytes).unwrap();
    path
}

type Read = (
    Result<PdfScan, Diagnostic>,
    Result<bookmole::pdf::PdfEvidence, Diagnostic>,
);

/// The most memory this process has held at once since it was last reset, where the system
/// says.
fn peak_memory() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let kb = status.lines().find_map(|l| l.strip_prefix("VmHWM:"))?;
    let kb: u64 = kb.trim().trim_end_matches("kB").trim().parse().ok()?;
    Some(kb << 10)
}

/// Reads `bytes` as an import does, its marks and what it says it is, within [`BOUND`] and,
/// where the system tells, [`MEMORY_BOUND`].
fn read(name: &str, bytes: &[u8]) -> Read {
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), bytes);
    // Linux resets the peak on this write; elsewhere there is no peak to read.
    let _ = std::fs::write("/proc/self/clear_refs", "5");
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .stack_size(2 << 20)
        .spawn(move || {
            let scan = bookmole::preview::scan_pdf_annotations(&path, &Operation::batch());
            let evidence = bookmole::pdf::pdf_evidence(&path, &Operation::batch());
            let _ = tx.send((scan, evidence));
        })
        .unwrap();
    let read = match rx.recv_timeout(BOUND) {
        Ok(read) => read,
        Err(RecvTimeoutError::Timeout) => panic!("{name}: still reading after {BOUND:?}"),
        Err(RecvTimeoutError::Disconnected) => panic!("{name}: the reader panicked"),
    };
    if let Some(peak) = peak_memory() {
        assert!(peak < MEMORY_BOUND, "{name}: {} MB held", peak >> 20);
    }
    drop(dir);
    read
}

/// Reads `bytes`, which must be refused unread as too complex.
fn refused(name: &str, bytes: &[u8]) {
    let (scan, evidence) = read(name, bytes);
    for d in [scan.err(), evidence.err()] {
        let d = d.unwrap_or_else(|| panic!("{name}: read, not refused"));
        assert!(d.detail.contains("too complex"), "{name}: {d}");
    }
}

fn marks(name: &str, bytes: &[u8]) -> PdfScan {
    let (scan, evidence) = read(name, bytes);
    assert!(evidence.is_ok(), "{name}: {evidence:?}");
    scan.unwrap_or_else(|d| panic!("{name}: {d}"))
}

#[test]
fn inline_images_in_a_form_drawn_many_times_are_looked_past_within_the_file_s_budget() {
    let mut look = TEXT.to_vec();
    look.extend_from_slice(b"BI /W 1 /H 1 ID ");
    look.extend(std::iter::repeat_n(*b"EI(", 8400).flatten());
    look.extend_from_slice(b"\nEI\n");
    let mut content = b"/X Do\n".repeat(1300);
    content.extend_from_slice(TEXT);
    for n in [1, 5] {
        let mut objects = pages(n, b"4 0 R", FORM_RESOURCES);
        objects.insert(4, stream(&content, b""));
        objects.insert(100, form(&look));
        let scan = marks("ii_look_form_x1300", &pdf(&objects));
        assert_eq!(scan.annotations.len() + scan.unparsed, n as usize);
    }
}

#[test]
fn a_form_inflating_to_nothing_is_charged_each_time_it_is_drawn() {
    let mut content = b"/X Do\n".repeat(16_384);
    content.extend_from_slice(TEXT);
    let mut objects = pages(8, b"4 0 R", FORM_RESOURCES);
    objects.insert(4, stream(&content, b""));
    objects.insert(
        100,
        flate(
            &slow_zlib(256 << 10, b""),
            b"/Type /XObject /Subtype /Form /BBox [0 0 1 1]",
        ),
    );
    marks("form_empty_inflate_256k_x16384_pages_8", &pdf(&objects));
}

#[test]
fn a_font_file_many_fonts_share_is_charged_for_each() {
    let mut shared = BTreeMap::new();
    shared.insert(
        300,
        b"<< /Type /FontDescriptor /Flags 32 /FontFile 301 0 R >>".to_vec(),
    );
    shared.insert(301, flate(&slow_zlib(16 << 20, b"x"), b""));
    let font = b"<< /Type /Font /Subtype /Type1 /BaseFont /X /FirstChar 65 /LastChar 65 /Widths [600] /FontDescriptor 300 0 R >>";
    marks(
        "fonts_1024_shared_fontfile_onebyte_16mb",
        &pdf(&fonts(1024, font, shared)),
    );
}

#[test]
fn a_map_to_unicode_many_fonts_share_beside_an_encoding_is_charged_for_each() {
    let mut shared = BTreeMap::new();
    shared.insert(301, flate(&slow_zlib(16 << 20, b""), b""));
    let font = b"<< /Type /Font /Subtype /Type1 /BaseFont /X /FirstChar 65 /LastChar 65 /Widths [600] /Encoding /WinAnsiEncoding /ToUnicode 301 0 R >>";
    marks(
        "fonts_1024_shared_tounicode_winansi_empty_16mb",
        &pdf(&fonts(1024, font, shared)),
    );
}

#[test]
fn a_page_inheriting_through_a_long_parent_chain_is_read_on_a_small_stack() {
    let mut objects = BTreeMap::new();
    objects.insert(1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
    objects.insert(2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec());
    objects.insert(3, b"<< /Type /Page /Parent 20 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Annots [5 0 R] /Resources << /Font << /F1 10 0 R >> >> >>".to_vec());
    objects.insert(4, stream(TEXT, b""));
    objects.insert(5, HIGHLIGHT.to_vec());
    objects.insert(10, COURIER.to_vec());
    let depth = 20_000;
    for d in 0..depth {
        let node = if d + 1 < depth {
            format!("<</Parent {} 0 R>>", 21 + d).into_bytes()
        } else {
            b"<<>>".to_vec()
        };
        objects.insert(20 + d, node);
    }
    let scan = marks("parent_chain_20000", &pdf(&objects));
    assert_eq!(scan.annotations.len(), 1);
}

#[test]
fn contents_listing_one_stream_many_times_are_charged_for_each() {
    let mut list = b"[7 0 R ".to_vec();
    list.extend_from_slice(&b"6 0 R ".repeat(100_000));
    list.push(b']');
    let mut objects = pages(1, &list, FORM_RESOURCES);
    objects.insert(6, flate(&slow_zlib(64 << 10, b""), b""));
    objects.insert(7, stream(TEXT, b""));
    objects.insert(100, form(b""));
    marks("contents_empty_inflate_64k_x100000", &pdf(&objects));
}

#[test]
fn one_list_of_marks_shared_by_every_page_is_read_once() {
    let mut objects = BTreeMap::new();
    objects.insert(1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
    objects.insert(4, stream(TEXT, b""));
    objects.insert(5, b"<< /Type /Annot /Subtype /Link /Rect [72 695 300 712] /QuadPoints [72 712 300 712 72 695 300 695] >>".to_vec());
    objects.insert(10, COURIER.to_vec());
    let mut list = b"[".to_vec();
    list.extend_from_slice(&b"5 0 R ".repeat(100_000));
    list.push(b']');
    objects.insert(6, list);
    let mut kids = Vec::new();
    for p in 0..1000 {
        objects.insert(100 + p, b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Annots 6 0 R /Resources << /Font << /F1 10 0 R >> >> >>".to_vec());
        kids.push(format!("{} 0 R", 100 + p));
    }
    objects.insert(
        2,
        format!("<< /Type /Pages /Kids [{}] /Count 1000 >>", kids.join(" ")).into_bytes(),
    );
    marks("annots_shared_links_1000p_x100000", &pdf(&objects));
}

#[test]
fn differences_many_fonts_share_are_read_no_further_than_a_font_needs() {
    let mut shared = BTreeMap::new();
    let mut encoding =
        b"<< /Type /Encoding /BaseEncoding /WinAnsiEncoding /Differences [0 ".to_vec();
    encoding.extend_from_slice(&b"/A ".repeat(200_000));
    encoding.extend_from_slice(b"] >>");
    shared.insert(200, encoding);
    let font = b"<< /Type /Font /Subtype /Type1 /BaseFont /Courier /Encoding 200 0 R >>";
    marks(
        "fonts_4096_shared_diff_names_200000",
        &pdf(&fonts(4096, font, shared)),
    );
}

#[test]
fn values_lopdf_would_hold_past_a_gigabyte_are_refused_before_it_reads_them() {
    let mut objects = pages(1, b"4 0 R", b"<< /Font << /F1 10 0 R >> >>");
    objects.insert(4, stream(TEXT, b""));
    let mut empties = b"[".to_vec();
    empties.extend(std::iter::repeat_n(*b"[]", 8 << 20).flatten());
    empties.push(b']');
    objects.insert(11, empties);
    let bytes = pdf(&objects);
    let (scan, evidence) = read("unused_empty_arrays_16mb", &bytes);
    for d in [scan.err(), evidence.err()] {
        let d = d.expect("refused");
        assert!(d.detail.contains("too complex"), "{d}");
    }
    refused_file_is_still_added(&bytes);
}

/// A file refused unread is still added as a file of a book, named by its file name, with no
/// marks.
fn refused_file_is_still_added(bytes: &[u8]) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let (tmp, engine) = common::engine().await;
        engine.replace_providers(Vec::new());
        let path = tmp.path().join("Middlemarch.pdf");
        std::fs::write(&path, bytes).unwrap();
        let report = engine
            .import_file(&path, bookmole::FileImportOptions::default())
            .await
            .unwrap();
        assert!(report.created_book, "{report:?}");
        let id = report.book_id.unwrap();
        let book = engine.get_book(id).await.unwrap().unwrap();
        assert_eq!(book.title.as_deref(), Some("Middlemarch"));
        assert!(engine.list_highlights(id).await.unwrap().is_empty());
    });
}

/// One marked page of text, with `extra` beside it.
fn page_and(extra: BTreeMap<u32, Vec<u8>>) -> BTreeMap<u32, Vec<u8>> {
    let mut objects = pages(1, b"4 0 R", b"<< /Font << /F1 10 0 R >> >>");
    objects.insert(4, stream(TEXT, b""));
    objects.extend(extra);
    objects
}

/// An array of `n` empty arrays.
fn empty_arrays(n: usize) -> Vec<u8> {
    let mut out = b"[".to_vec();
    out.extend(std::iter::repeat_n(*b"[]", n).flatten());
    out.push(b']');
    out
}

/// `file` with a newer cross-reference stream after it, of no entries and the dictionary
/// entries `keys`, whose `/Prev` is the section before.
fn newer_stream(file: &[u8], keys: &str) -> Vec<u8> {
    let at = file.windows(9).rposition(|w| w == b"startxref").unwrap();
    let prev: usize = std::str::from_utf8(&file[at + 9..])
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .parse()
        .unwrap();
    let mut out = file[..at].to_vec();
    let offset = out.len();
    out.extend_from_slice(
        format!(
            "99 0 obj\n<< /Type /XRef /Size 12 /W [0 0 0] /Index [0 0] /Root 1 0 R /Prev {prev} {keys} >>\nstream\n\nendstream\nendobj\nstartxref\n{offset}\n%%EOF\n"
        )
        .as_bytes(),
    );
    out
}

#[test]
fn a_cross_reference_lopdf_follows_is_followed_however_it_is_written() {
    let base = pdf(&page_and(BTreeMap::from([(11, empty_arrays(2 << 20))])));
    let mut plus = base.clone();
    let at = plus.windows(10).rposition(|w| w == b"startxref\n").unwrap();
    plus.insert(at + 10, b'+');
    refused("plus_startxref", &plus);
    for keys in ["", "/Length 0.0", "/Length 7 0 R"] {
        refused(&format!("newer_stream {keys}"), &newer_stream(&base, keys));
    }
    refused_file_is_still_added(&plus);
}

#[test]
fn entries_lopdf_reads_from_a_stream_of_nothing_are_counted() {
    for count in [1_000_000, 5_000_000] {
        let mut out = b"%PDF-1.5\n1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n".to_vec();
        let xref = out.len();
        out.extend_from_slice(
            format!(
                "9 0 obj\n<< /Type /XRef /Size {count} /W [0 0 0] /Index [0 {count}] /Root 1 0 R >>\nstream\n\nendstream\nendobj\nstartxref\n{xref}\n%%EOF\n"
            )
            .as_bytes(),
        );
        refused(&format!("rows_of_nothing_{count}"), &out);
    }
}

#[test]
fn an_object_named_by_many_entries_is_held_for_each() {
    let arrays = page_and(BTreeMap::from([(11, empty_arrays(512 << 10))]));
    refused("empty_arrays_x3", &aliased(&arrays, &[(12, 11), (13, 11)]));
    let mut data = vec![b'x'; 10 << 20];
    data.extend_from_slice(b"\n");
    let big = page_and(BTreeMap::from([(11, stream(&data, b""))]));
    let aliases: Vec<(u32, u32)> = (12..112).map(|n| (n, 11)).collect();
    refused("stream_x100", &aliased(&big, &aliases));
}

/// An object stream, its data as written, whose index lists `pairs` objects all at `object`.
fn shared_object_stream(pairs: u32, object: &[u8]) -> Vec<u8> {
    let mut content = Vec::new();
    for n in 0..pairs {
        content.extend_from_slice(format!("{} 0 ", 1_000 + n).as_bytes());
    }
    let first = content.len();
    content.extend_from_slice(object);
    stream(
        &content,
        format!("/Type /ObjStm /N {pairs} /First {first}").as_bytes(),
    )
}

/// An object stream of `pairs` objects that all start where its one object, `object`, does.
fn one_object_listed(what: &str, pairs: u32, object: &[u8]) {
    let objects = page_and(BTreeMap::from([(11, shared_object_stream(pairs, object))]));
    refused(what, &pdf(&objects));
}

/// A name of `n` bytes, which lopdf grows to the power of two past it as it reads it.
fn long_name(n: usize) -> Vec<u8> {
    let mut out = b"/".to_vec();
    out.extend(std::iter::repeat_n(b'a', n));
    out.push(b' ');
    out
}

#[test]
fn objects_of_an_object_stream_are_held_for_each_pair_naming_them() {
    one_object_listed("ints", 2_200_000, b"0 ");
}

// The names are three tests so that each, read in a debug build, ends well inside nextest's
// limit on one test.
#[test]
fn names_in_an_object_stream_are_held_as_lopdf_grows_them_past_513_bytes() {
    one_object_listed("names_513", 890_000, &long_name(513));
}

#[test]
fn names_in_an_object_stream_are_held_as_lopdf_grows_them_past_1025_bytes() {
    one_object_listed("names_1025", 520_000, &long_name(1_025));
}

#[test]
fn names_in_an_object_stream_are_held_as_lopdf_grows_them_past_4097_bytes() {
    one_object_listed("names_4097", 130_000, &long_name(4_097));
}

const WIDE: &[u8] = b"/Filter /FlateDecode /DecodeParms << /Predictor 12 /Columns 600000000 >>";

fn zlib(data: &[u8]) -> Vec<u8> {
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    std::io::Write::write_all(&mut z, data).unwrap();
    z.finish().unwrap()
}

#[test]
fn a_predictor_too_wide_to_decode_is_not_decoded() {
    let one = zlib(b"\x02");
    let content = page_and(BTreeMap::from([(4, stream(&one, WIDE))]));
    assert_eq!(marks("content", &pdf(&content)).annotations.len(), 1);

    let mut objstm = b"/Type /ObjStm /N 1 /First 4 ".to_vec();
    objstm.extend_from_slice(WIDE);
    refused(
        "object_stream",
        &pdf(&page_and(BTreeMap::from([(11, stream(&one, &objstm))]))),
    );

    let mut xmp = b"/Type /Metadata /Subtype /XML ".to_vec();
    xmp.extend_from_slice(WIDE);
    let mut with_xmp = page_and(BTreeMap::from([(11, stream(&one, &xmp))]));
    with_xmp.insert(
        1,
        b"<< /Type /Catalog /Pages 2 0 R /Metadata 11 0 R >>".to_vec(),
    );
    marks("xmp", &pdf(&with_xmp));

    let mut out = b"%PDF-1.5\n1 0 obj\n<< /Type /Catalog >>\nendobj\n".to_vec();
    let xref = out.len();
    let mut dict = b"/Type /XRef /Size 3 /W [1 4 2] ".to_vec();
    dict.extend_from_slice(WIDE);
    out.extend_from_slice(b"2 0 obj\n");
    out.extend_from_slice(&stream(&one, &dict));
    out.extend_from_slice(format!("\nendobj\nstartxref\n{xref}\n%%EOF\n").as_bytes());
    refused("xref_stream", &out);
}

const CHAIN: &[u8] = b"/Filter [/FlateDecode /FlateDecode /FlateDecode /FlateDecode]";

/// Data that three layers of zlib inflate to `middle` zero bytes, which the fourth layer of
/// [`CHAIN`] then decodes, as lopdf reads it, to nothing.
fn chain(middle: usize) -> Vec<u8> {
    zlib(&zlib(&zlib(&vec![0; middle])))
}

/// The file `objects` make, with a cross-reference stream, and `packed` as objects inside
/// object streams: by number, the object stream and the index there.
fn packed_pdf(objects: &BTreeMap<u32, Vec<u8>>, packed: &[(u32, u32, u16)]) -> Vec<u8> {
    let mut out = b"%PDF-1.5\n".to_vec();
    let mut rows: BTreeMap<u32, [u8; 7]> = BTreeMap::new();
    for (n, body) in objects {
        let o = u32::try_from(out.len()).unwrap().to_be_bytes();
        rows.insert(*n, [1, o[0], o[1], o[2], o[3], 0, 0]);
        out.extend_from_slice(format!("{n} 0 obj\n").as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }
    for (n, container, index) in packed {
        let c = container.to_be_bytes();
        let i = index.to_be_bytes();
        rows.insert(*n, [2, c[0], c[1], c[2], c[3], i[0], i[1]]);
    }
    let own = rows.keys().max().map_or(1, |m| m + 1);
    let xref = out.len();
    let o = u32::try_from(xref).unwrap().to_be_bytes();
    rows.insert(own, [1, o[0], o[1], o[2], o[3], 0, 0]);
    let mut data = Vec::new();
    for n in 0..=own {
        data.extend_from_slice(&rows.get(&n).copied().unwrap_or([0; 7]));
    }
    let dict = format!("/Type /XRef /W [1 4 2] /Size {} /Root 1 0 R", own + 1);
    out.extend_from_slice(format!("{own} 0 obj\n").as_bytes());
    out.extend_from_slice(&stream(&data, dict.as_bytes()));
    out.extend_from_slice(format!("\nendobj\nstartxref\n{xref}\n%%EOF\n").as_bytes());
    out
}

#[test]
fn a_chain_of_filters_is_charged_every_layer_each_time_it_is_decoded() {
    let data = chain(8 << 20);
    let mut objstm = b"/Type /ObjStm /N 1 /First 4 ".to_vec();
    objstm.extend_from_slice(CHAIN);

    let listed = vec!["11 0 R"; 10_000].join(" ");
    let mut contents = pages(1, format!("[{listed}]").as_bytes(), b"<< >>");
    contents.insert(11, stream(&data, CHAIN));
    let scan = marks("contents_x10000", &pdf(&contents));
    assert_eq!(scan.annotations.len(), 1);

    let mut form = CHAIN.to_vec();
    form.extend_from_slice(b" /Type /XObject /Subtype /Form /BBox [0 0 612 792]");
    let mut drawn = pages(1, b"4 0 R", b"<< /XObject << /X 11 0 R >> >>");
    drawn.insert(4, stream(&b"/X Do\n".repeat(10_000), b""));
    drawn.insert(11, stream(&data, &form));
    assert_eq!(marks("form_x10000", &pdf(&drawn)).annotations.len(), 1);

    let named = page_and(BTreeMap::from([(11, stream(&data, &objstm))]));
    let aliases: Vec<(u32, u32)> = (12..112).map(|n| (n, 11)).collect();
    refused("object_stream_x100", &aliased(&named, &aliases));

    let mut looked = page_and(BTreeMap::from([(11, stream(&data, &objstm))]));
    let mut alternate = looked.clone();
    alternate.insert(13, stream(&data, &objstm));
    for n in 100..200 {
        looked.insert(n, b"<< /Length 12 0 R >>\nstream\n\nendstream".to_vec());
        let length = if n % 2 == 0 { 12 } else { 14 };
        alternate.insert(
            n,
            format!("<< /Length {length} 0 R >>\nstream\n\nendstream").into_bytes(),
        );
    }
    refused("lookups_x100", &packed_pdf(&looked, &[(12, 11, 0)]));
    refused(
        "alternate_lookups_x100",
        &packed_pdf(&alternate, &[(12, 11, 0), (14, 13, 0)]),
    );

    let mut out = b"%PDF-1.5\n1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n".to_vec();
    let two = out.len();
    out.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [] /Count 0 >>\nendobj\n");
    let mut prev = out.len();
    out.extend_from_slice(
        format!("xref\n0 3\n0000000000 65535 f \n0000000009 00000 n \n{two:010} 00000 n \ntrailer\n<< /Size 3 /Root 1 0 R >>\n").as_bytes(),
    );
    for s in 0..100 {
        let at = out.len();
        let mut dict =
            format!("/Type /XRef /Size 3 /W [0 0 0] /Index [0 0] /Root 1 0 R /Prev {prev} ")
                .into_bytes();
        dict.extend_from_slice(CHAIN);
        out.extend_from_slice(format!("{} 0 obj\n", 10 + s).as_bytes());
        out.extend_from_slice(&stream(&data, &dict));
        out.extend_from_slice(b"\nendobj\n");
        prev = at;
    }
    out.extend_from_slice(format!("startxref\n{prev}\n%%EOF\n").as_bytes());
    refused("sections_x100", &out);
}

#[test]
fn white_space_lopdf_reads_on_into_is_charged_for_each_entry() {
    let mut late = b"<< /Length 5 1 R >>\nstream\n".to_vec();
    late.extend(std::iter::repeat_n(0u8, 30 << 20));
    late.extend_from_slice(b"\nendstream");
    let objects = page_and(BTreeMap::from([(11, late)]));
    let aliases: Vec<(u32, u32)> = (12..212).map(|n| (n, 11)).collect();
    refused("late_length_x200", &aliased(&objects, &aliases));
}

/// Imports `bytes` as `Middlemarch.pdf`, as `bookmole import` does, within [`BOUND`] and, where
/// the system tells, [`MEMORY_BOUND`]: the title and page count of the book it adds.
fn imported(name: &str, bytes: &[u8]) -> (Option<String>, Option<i64>) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Middlemarch.pdf");
    std::fs::write(&path, bytes).unwrap();
    let _ = std::fs::write("/proc/self/clear_refs", "5");
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let added = runtime.block_on(async {
            let (_tmp, engine) = common::engine().await;
            engine.replace_providers(Vec::new());
            let report = engine
                .import_file(&path, bookmole::FileImportOptions::default())
                .await
                .unwrap();
            assert!(report.created_book, "{report:?}");
            let book = engine
                .get_book(report.book_id.unwrap())
                .await
                .unwrap()
                .unwrap();
            (book.title, book.page_count)
        });
        let _ = tx.send(added);
    });
    let added = match rx.recv_timeout(BOUND) {
        Ok(added) => added,
        Err(RecvTimeoutError::Timeout) => panic!("{name}: still importing after {BOUND:?}"),
        Err(RecvTimeoutError::Disconnected) => panic!("{name}: the import panicked"),
    };
    if let Some(peak) = peak_memory() {
        assert!(peak < MEMORY_BOUND, "{name}: {} MB held", peak >> 20);
    }
    drop(dir);
    added
}

/// A zlib stream of `1 + 258 * copies` zero bytes, written directly: one block of fixed codes, a
/// zero and then copies of 258 bytes from one byte back, so it is quick to make at any size.
fn zlib_zeros(copies: usize) -> Vec<u8> {
    let mut out = vec![0x78, 0x01];
    let (mut bits, mut held) = (0u64, 0u32);
    let mut put = |out: &mut Vec<u8>, value: u64, len: u32| {
        bits |= value << held;
        held += len;
        while held >= 8 {
            out.push(bits as u8);
            bits >>= 8;
            held -= 8;
        }
    };
    // The last block, of fixed codes; then the literal 0 (`00110000`, written from its high bit).
    put(&mut out, 0b011, 3);
    put(&mut out, 0b0000_1100, 8);
    for _ in 0..copies {
        // Length 258 is code 285 (`11000101`); distance 1 is code 0, five bits of zero.
        put(&mut out, 0b1010_0011, 8);
        put(&mut out, 0, 5);
    }
    // The end of the block, seven bits of zero, then what is left of the last byte.
    put(&mut out, 0, 7);
    put(&mut out, 0, 7);
    let n = 1 + 258 * copies as u64;
    let adler = ((n % 65_521) << 16) | 1;
    out.extend_from_slice(&u32::try_from(adler).unwrap().to_be_bytes());
    out
}

#[test]
fn zeros_written_by_hand_inflate_to_what_they_say() {
    use std::io::Read as _;
    let mut out = Vec::new();
    flate2::read::ZlibDecoder::new(zlib_zeros(1_000).as_slice())
        .read_to_end(&mut out)
        .unwrap();
    assert_eq!(out, vec![0; 1 + 258 * 1_000]);
}

/// Copies that inflate to a gigabyte and a little more.
const GIGABYTE_OF_COPIES: usize = (1 << 30) / 258 + 1;

/// The sizes are two tests so that each, read in a debug build, ends well inside nextest's limit
/// on one test.
#[test]
fn a_cross_reference_stream_inflating_to_a_gigabyte_is_never_inflated_on_import() {
    xref_stream_of_gigabytes(1);
}

#[test]
fn a_cross_reference_stream_inflating_to_three_gigabytes_is_never_inflated_on_import() {
    xref_stream_of_gigabytes(3);
}

fn xref_stream_of_gigabytes(gigabytes: usize) {
    let data = zlib_zeros(gigabytes * GIGABYTE_OF_COPIES);
    let mut out = b"%PDF-1.5\n".to_vec();
    for (n, body) in [
        b"<< /Type /Catalog /Pages 2 0 R >>".as_slice(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>",
    ]
    .iter()
    .enumerate()
    {
        out.extend_from_slice(format!("{} 0 obj\n", n + 1).as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    out.extend_from_slice(b"4 0 obj\n");
    out.extend_from_slice(&stream(
        &data,
        b"/Type /XRef /Size 5 /W [1 0 0] /Index [0 3] /Root 1 0 R /Filter /FlateDecode",
    ));
    out.extend_from_slice(format!("\nendobj\nstartxref\n{xref}\n%%EOF\n").as_bytes());
    let (title, _) = imported(&format!("xref_stream_{gigabytes}g"), &out);
    assert_eq!(title.as_deref(), Some("Middlemarch"));
}

#[test]
fn an_info_dictionary_in_an_object_stream_inflating_to_a_gigabyte_is_never_inflated_on_import() {
    let mut objects = page_and(BTreeMap::new());
    objects.insert(
        11,
        stream(
            &zlib_zeros(GIGABYTE_OF_COPIES),
            b"/Type /ObjStm /N 1 /First 4 /Filter /FlateDecode",
        ),
    );
    let mut out = packed_pdf(&objects, &[(12, 11, 0)]);
    let at = out.windows(11).rposition(|w| w == b"/Root 1 0 R").unwrap();
    out.splice(at..at, b"/Info 12 0 R ".iter().copied());
    let (title, _) = imported("info_object_stream", &out);
    assert_eq!(title.as_deref(), Some("Middlemarch"));
}

#[test]
fn a_page_tree_deeper_than_a_stack_is_counted_without_recursion_on_import() {
    const DEPTH: u32 = 20_000;
    let mut objects = BTreeMap::new();
    objects.insert(1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
    for n in 2..2 + DEPTH {
        let parent = if n > 2 {
            format!("/Parent {} 0 R ", n - 1)
        } else {
            String::new()
        };
        objects.insert(
            n,
            format!("<< /Type /Pages {parent}/Kids [{} 0 R] >>", n + 1).into_bytes(),
        );
    }
    objects.insert(
        2 + DEPTH,
        format!(
            "<< /Type /Page /Parent {} 0 R /MediaBox [0 0 612 792] >>",
            1 + DEPTH
        )
        .into_bytes(),
    );
    let (title, _) = imported("kids_without_count", &pdf(&objects));
    assert_eq!(title.as_deref(), Some("Middlemarch"));
}

/// A page, and beside it a branch of the page tree with no pages that says it has `count`.
fn page_and_a_branch_claiming(count: &str) -> BTreeMap<u32, Vec<u8>> {
    let mut objects = BTreeMap::new();
    objects.insert(1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
    objects.insert(
        2,
        b"<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".to_vec(),
    );
    objects.insert(
        3,
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>".to_vec(),
    );
    objects.insert(
        4,
        format!("<< /Type /Pages /Parent 2 0 R /Kids [] /Count {count} >>").into_bytes(),
    );
    objects
}

#[test]
fn a_branch_claiming_a_trillion_pages_is_imported_with_the_one_page_there_is() {
    for count in ["1000000000", "1000000000000"] {
        let file = pdf(&page_and_a_branch_claiming(count));
        let (title, pages) = imported(&format!("count_{count}"), &file);
        assert_eq!(title.as_deref(), Some("Middlemarch"));
        assert_eq!(pages, Some(1), "{count}");
    }
}

#[test]
fn kids_each_a_long_chain_of_references_are_walked_no_further_than_the_objects() {
    // Not millions: in a debug build lopdf parses a reference in about 11 µs, and an import
    // parses the file twice.
    const KIDS: usize = 500_000;
    const CHAIN: u32 = 127;
    let mut objects = BTreeMap::new();
    objects.insert(1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
    objects.insert(
        3,
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>".to_vec(),
    );
    for n in 10..10 + CHAIN {
        let next = if n + 1 < 10 + CHAIN { n + 1 } else { 3 };
        objects.insert(n, format!("{next} 0 R").into_bytes());
    }
    let mut root = b"<< /Type /Pages /Kids [3 0 R ".to_vec();
    root.extend(std::iter::repeat_n(*b"10 0 R ", KIDS).flatten());
    root.extend_from_slice(b"] /Count 1 >>");
    objects.insert(2, root);
    let (title, pages) = imported("kids_by_long_chains", &pdf(&objects));
    assert_eq!(title.as_deref(), Some("Middlemarch"));
    assert!(
        pages.is_some_and(|n| n <= i64::from(CHAIN) + 3),
        "{pages:?}"
    );
}
