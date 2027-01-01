# PDF Metadata Cleaner

A local command line tool that removes private data from PDF files before you
share them. It is written in Rust, makes no network connections and never
changes the input file.

## Use

```sh
pdf-metadata-cleaner inspect report.pdf
pdf-metadata-cleaner clean report.pdf                 # writes report.clean.pdf
pdf-metadata-cleaner clean --all report.pdf out.pdf
```

On Windows you can also drop PDF files onto `pdf-metadata-cleaner.exe`.

## What is removed

| Data | Default | Option |
| --- | --- | --- |
| Info dictionary (author, title, software, dates), also a copy inside the catalog | removed | |
| Document ID | removed | |
| XMP metadata, on the document and on any object | removed | |
| C2PA manifests (Content Credentials) stored as embedded files | removed | |
| Editing data (`PieceInfo`, `LastModified`, thumbnails) | removed | |
| EXIF, XMP, IPTC, C2PA and comments inside JPEG images | removed, without re-encoding | |
| Earlier revisions left by incremental saves | removed | |
| Author, date and ID of comments | removed | |
| Comments and markup themselves | kept | `--remove-annotations` |
| Digital signatures | **refused** | `--remove-signatures` |
| Attached files | **refused** | `--remove-attachments` |

`--all` turns on the three options. Removing a signature means the file is no
longer signed. Removing XMP may break PDF/A conformance.

After writing, the tool reads the new file again and checks that the data above
is gone and that the page content streams are unchanged. If a check fails, no
output is written.

## What is not removed

- Anything visible or hidden on the page itself: text, pictures, names typed
  into the document, text under black boxes, hidden layers, off-page content.
  This is **not a redaction tool**.
- Filled-in form values, XFA form data and JavaScript (you get a warning).
- Metadata in images that are not JPEG (JPEG 2000 gives a warning), in JPEG
  images written inline in a page, and in embedded fonts or colour profiles.
- Watermarks hidden in pixels or text.

Encrypted files, damaged files and JPEG images that cannot be decoded are
refused.

## Download

Prebuilt programs for Windows, Linux and Apple Silicon Macs are attached to
each release, with their SHA-256 sums. The programs are not code signed, so
Windows SmartScreen or macOS Gatekeeper may ask before running them.

## Privacy note for bug reports

Do not attach a PDF with real personal data to an issue. Make a small sample
that shows the problem instead.

## Build

```sh
cargo build --release
cargo test
```

## License

MIT. See `LICENSE`.
