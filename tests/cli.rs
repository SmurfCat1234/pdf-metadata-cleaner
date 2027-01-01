use lopdf::{Dictionary, Document, Object, Stream, dictionary};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Output},
};
use tempfile::TempDir;

const PAGE: &[u8] = b"0 0 20 20 re S";
/// The same stream as `get_page_content` returns it.
const PAGE_READ: &[u8] = b"0 0 20 20 re S\n";

/// Every private value planted in a fixture starts with this.
const SECRET: &str = "Secret";

fn text(value: &str) -> Object {
    Object::string_literal(value)
}

/// A one-page PDF. `extend` may add objects to the page and the catalog.
fn fixture(path: &Path, extend: impl FnOnce(&mut Document, &mut Dictionary, &mut Dictionary)) {
    let mut pdf = Document::with_version("1.7");
    let pages = pdf.new_object_id();
    let content = pdf.add_object(Stream::new(dictionary! {}, PAGE.to_vec()));
    let mut page = dictionary! {
        "Type" => "Page", "Parent" => pages, "Contents" => content,
        "Resources" => dictionary! {},
        "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
    };
    let mut catalog = dictionary! { "Type" => "Catalog", "Pages" => pages };
    extend(&mut pdf, &mut page, &mut catalog);
    let page = pdf.add_object(page);
    pdf.set_object(
        pages,
        dictionary! { "Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1 },
    );
    let root = pdf.add_object(catalog);
    pdf.trailer.set("Root", root);
    let info = pdf.add_object(dictionary! { "Author" => text("SecretAuthor") });
    pdf.trailer.set("Info", info);
    pdf.trailer
        .set("ID", vec![text("SecretId"), text("SecretId")]);
    pdf.save(path).unwrap();
}

fn xmp(pdf: &mut Document, value: &str) -> Object {
    pdf.add_object(Stream::new(
        dictionary! { "Type" => "Metadata", "Subtype" => "XML" },
        value.as_bytes().to_vec(),
    ))
    .into()
}

fn attachment(pdf: &mut Document, value: &str, relationship: &str) -> Object {
    let file = pdf.add_object(Stream::new(
        dictionary! { "Type" => "EmbeddedFile" },
        value.as_bytes().to_vec(),
    ));
    pdf.add_object(dictionary! {
        "Type" => "Filespec", "F" => text("a.bin"),
        "AFRelationship" => Object::Name(relationship.as_bytes().to_vec()),
        "EF" => dictionary! { "F" => file },
    })
    .into()
}

struct Case {
    _directory: TempDir,
    input: PathBuf,
    output: PathBuf,
}

fn case(extend: impl FnOnce(&mut Document, &mut Dictionary, &mut Dictionary)) -> Case {
    let directory = tempfile::tempdir().unwrap();
    let input = directory.path().join("source document.pdf");
    let output = directory.path().join("clean document.pdf");
    fixture(&input, extend);
    Case {
        input,
        output,
        _directory: directory,
    }
}

fn run(case: &Case, flags: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_pdf-metadata-cleaner"))
        .arg("clean")
        .args(flags)
        .arg(&case.input)
        .arg(&case.output)
        .output()
        .unwrap()
}

/// Cleans and checks the output byte by byte for planted values.
fn assert_clean(case: &Case, flags: &[&str]) -> Document {
    let before = fs::read(&case.input).unwrap();
    let result = run(case, flags);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(fs::read(&case.input).unwrap(), before, "input changed");
    let bytes = fs::read(&case.output).unwrap();
    let found: Vec<String> = bytes
        .windows(SECRET.len())
        .enumerate()
        .filter(|(_, part)| *part == SECRET.as_bytes())
        .map(|(at, _)| String::from_utf8_lossy(&bytes[at..(at + 24).min(bytes.len())]).into_owned())
        .collect();
    assert!(found.is_empty(), "left in the output: {found:?}");
    let pdf = Document::load(&case.output).unwrap();
    let pages = pdf.get_pages();
    assert_eq!(pages.len(), 1);
    assert_eq!(pdf.get_page_content(pages[&1]), PAGE_READ);
    pdf
}

fn assert_refused(case: &Case, message: &str) {
    let result = run(case, &[]);
    assert!(!result.status.success());
    let error = String::from_utf8_lossy(&result.stderr);
    assert!(error.contains(message), "{error}");
    assert!(!case.output.exists());
}

#[test]
fn removes_info_id_and_object_level_metadata() {
    let case = case(|pdf, page, catalog| {
        catalog.set("Metadata", xmp(pdf, "SecretDocumentXmp"));
        page.set("Metadata", xmp(pdf, "SecretPageXmp"));
        page.set(
            "PieceInfo",
            dictionary! { "App" => dictionary! { "Private" => text("SecretEditorData") } },
        );
        page.set("LastModified", text("SecretDate"));
    });
    let pdf = assert_clean(&case, &[]);
    assert!(!pdf.trailer.has(b"Info"));
    assert!(!pdf.trailer.has(b"ID"));
}

#[test]
fn removes_an_info_dictionary_inside_the_catalog() {
    let case = case(|_, _, catalog| {
        catalog.set(
            "Info",
            dictionary! { "Producer" => text("SecretProducer"), "Title" => text("SecretTitle") },
        );
    });
    assert_clean(&case, &[]);
}

#[test]
fn removes_c2pa_without_any_option() {
    let case = case(|pdf, _, catalog| {
        let manifest = attachment(pdf, "SecretManifest", "C2PA_Manifest");
        catalog.set("AF", vec![manifest.clone()]);
        catalog.set(
            "Names",
            dictionary! { "EmbeddedFiles" => dictionary! {
                "Names" => vec![text("c2pa"), manifest],
            } },
        );
    });
    assert_clean(&case, &[]);
}

#[test]
fn removes_earlier_revisions() {
    let case = case(|_, _, _| {});
    // Append a second revision that replaces the Info dictionary.
    let pdf = Document::load(&case.input).unwrap();
    let info = pdf.trailer.get(b"Info").unwrap().as_reference().unwrap();
    let root = pdf.trailer.get(b"Root").unwrap().as_reference().unwrap();
    let mut bytes = fs::read(&case.input).unwrap();
    let marker = b"startxref";
    let at = bytes
        .windows(marker.len())
        .rposition(|w| w == marker)
        .unwrap();
    let previous: usize = String::from_utf8_lossy(&bytes[at + marker.len()..])
        .split_whitespace()
        .next()
        .unwrap()
        .parse()
        .unwrap();
    let object = bytes.len() + 1;
    write!(
        bytes,
        "\n{} 0 obj\n<</Author(SecretSecondAuthor)>>\nendobj\n",
        info.0
    )
    .unwrap();
    let xref = bytes.len();
    write!(
        bytes,
        "xref\n{} 1\n{object:010} 00000 n \ntrailer\n<</Size {}/Root {} 0 R/Info {} 0 R/Prev {previous}>>\nstartxref\n{xref}\n%%EOF\n",
        info.0,
        pdf.max_id + 1,
        root.0,
        info.0,
    )
    .unwrap();
    fs::write(&case.input, bytes).unwrap();
    assert_eq!(Document::load(&case.input).unwrap().revision_count(), 2);
    assert_clean(&case, &[]);
}

fn signed(pdf: &mut Document, page: &mut Dictionary, catalog: &mut Dictionary) {
    let value = pdf.add_object(dictionary! {
        "Type" => "Sig", "Name" => text("SecretSigner"), "Reason" => text("SecretReason"),
        "ByteRange" => vec![0.into()], "Contents" => text("SecretCertificate"),
    });
    let look = pdf.add_object(Stream::new(
        dictionary! { "Type" => "XObject", "Subtype" => "Form" },
        b"% SecretSignatureDrawing".to_vec(),
    ));
    let widget = pdf.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Widget", "FT" => "Sig", "V" => value,
        "T" => text("SecretFieldName"), "AP" => dictionary! { "N" => look },
    });
    page.set("Annots", vec![widget.into()]);
    catalog.set(
        "AcroForm",
        dictionary! { "Fields" => vec![widget.into()], "SigFlags" => 3 },
    );
    // A structure tree may point at the widget too.
    catalog.set("StructTreeRoot", dictionary! { "K" => widget });
}

#[test]
fn signatures_need_the_option_and_then_disappear() {
    assert_refused(&case(signed), "--remove-signatures");
    assert_clean(&case(signed), &["--remove-signatures"]);
}

#[test]
fn attachments_need_the_option_and_then_disappear() {
    let attached = |pdf: &mut Document, _: &mut Dictionary, catalog: &mut Dictionary| {
        let file = attachment(pdf, "SecretAttachment", "Data");
        catalog.set(
            "Names",
            dictionary! { "EmbeddedFiles" => dictionary! { "Names" => vec![text("a"), file] } },
        );
    };
    assert_refused(&case(attached), "--remove-attachments");
    assert_clean(&case(attached), &["--remove-attachments"]);
}

fn commented(pdf: &mut Document, page: &mut Dictionary, _: &mut Dictionary) {
    let note = pdf.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Text", "Contents" => text("a public comment"),
        "T" => text("SecretReviewer"), "M" => text("SecretTime"),
    });
    page.set("Annots", vec![note.into()]);
}

#[test]
fn keeps_comments_but_not_their_authors() {
    let pdf = assert_clean(&case(commented), &[]);
    let pages = pdf.get_pages();
    assert_eq!(pdf.get_page_annotations(pages[&1]).unwrap().len(), 1);
    let pdf = assert_clean(&case(commented), &["--remove-annotations"]);
    let pages = pdf.get_pages();
    assert!(pdf.get_page_annotations(pages[&1]).unwrap().is_empty());
}

#[test]
fn strips_jpeg_metadata_and_keeps_resource_names() {
    let case = case(|pdf, page, _| {
        let jpeg = b"\xFF\xD8\xFF\xE1\x00\x0CSecretGps!\xFF\xDA\x00\x02px\xFF\xD9".to_vec();
        let image = pdf.add_object(Stream::new(
            dictionary! { "Type" => "XObject", "Subtype" => "Image", "Filter" => "DCTDecode" },
            jpeg,
        ));
        // A resource that happens to be called like a metadata key.
        page.set(
            "Resources",
            dictionary! { "XObject" => dictionary! { "Thumb" => image } },
        );
    });
    let pdf = assert_clean(&case, &[]);
    let kept = pdf.objects.values().any(|object| {
        object
            .as_stream()
            .is_ok_and(|s| s.content == b"\xFF\xD8\xFF\xDA\x00\x02px\xFF\xD9")
    });
    assert!(kept, "the image was lost or changed");
}

#[test]
fn strips_a_jpeg_wrapped_in_ascii85() {
    let jpeg = b"\xFF\xD8\xFF\xE1\x00\x0CSecretGps!\xFF\xDA\x00\x02px\xFF\xD9";
    let case = case(|pdf, page, _| {
        let image = pdf.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject", "Subtype" => "Image",
                "Filter" => vec!["ASCII85Decode".into(), "DCTDecode".into()],
            },
            ascii85(jpeg),
        ));
        page.set(
            "Resources",
            dictionary! { "XObject" => dictionary! { "Im" => image } },
        );
    });
    let pdf = assert_clean(&case, &[]);
    let kept = pdf.objects.values().any(|object| {
        object
            .as_stream()
            .is_ok_and(|s| s.content == b"\xFF\xD8\xFF\xDA\x00\x02px\xFF\xD9")
    });
    assert!(kept, "the image was lost or not cleaned");
}

fn ascii85(data: &[u8]) -> Vec<u8> {
    let mut output = Vec::new();
    for chunk in data.chunks(4) {
        let mut block = [0; 4];
        block[..chunk.len()].copy_from_slice(chunk);
        let mut value = u32::from_be_bytes(block);
        let mut digits = [0u8; 5];
        for digit in digits.iter_mut().rev() {
            *digit = (value % 85) as u8 + b'!';
            value /= 85;
        }
        output.extend_from_slice(&digits[..chunk.len() + 1]);
    }
    output.extend_from_slice(b"~>");
    output
}

#[test]
fn refuses_existing_output() {
    let case = case(|_, _, _| {});
    fs::write(&case.output, b"existing").unwrap();
    assert!(!run(&case, &[]).status.success());
    assert_eq!(fs::read(&case.output).unwrap(), b"existing");
}
