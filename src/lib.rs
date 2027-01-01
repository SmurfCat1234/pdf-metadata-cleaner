//! Finds and removes metadata and provenance data in a parsed PDF.

mod jpeg;

use lopdf::{Dictionary, Document, Object, ObjectId, Stream};
use std::{collections::BTreeSet, error::Error, path::Path};
use tempfile::NamedTempFile;

pub type Result<T> = std::result::Result<T, Box<dyn Error>>;

/// What the user allows the cleaner to destroy beyond plain metadata.
#[derive(Clone, Copy, Default)]
pub struct Options {
    pub remove_signatures: bool,
    pub remove_attachments: bool,
    pub remove_annotations: bool,
}

/// Counts of everything the cleaner knows about.
#[derive(Default, Debug)]
pub struct Report {
    pub info_fields: Vec<(String, String)>,
    pub document_id: bool,
    pub nested_info: usize,
    pub xmp: usize,
    pub private_data: usize,
    pub c2pa: usize,
    pub signatures: usize,
    pub attachments: usize,
    pub annotations: usize,
    pub annotation_authors: usize,
    pub images_with_metadata: usize,
    pub unreadable_images: usize,
    pub revisions: usize,
    pub warnings: BTreeSet<&'static str>,
}

/// Dictionary keys that hold metadata or editing history.
const PRIVATE_KEYS: [&[u8]; 4] = [b"PieceInfo", b"LastModified", b"Thumb", b"SpiderInfo"];
/// Keys that link associated files, including C2PA manifests.
const ASSOCIATION_KEYS: [&[u8]; 2] = [b"AF", b"AFRelationship"];
/// Keys that only exist to support signatures.
const SIGNATURE_KEYS: [&[u8]; 3] = [b"Perms", b"DSS", b"SigFlags"];
/// Annotation fields that identify who wrote a comment and when.
const AUTHOR_KEYS: [&[u8]; 5] = [b"T", b"M", b"CreationDate", b"NM", b"Subj"];
/// Keys whose dictionary value maps arbitrary names to objects. A resource may
/// legitimately be called `Thumb` or `AF`, so their keys are never removed.
const NAME_MAPS: [&[u8]; 9] = [
    b"Font",
    b"XObject",
    b"ColorSpace",
    b"Pattern",
    b"Shading",
    b"ExtGState",
    b"Properties",
    b"CharProcs",
    b"Dests",
];
const MARKUP: [&[u8]; 18] = [
    b"Text",
    b"FreeText",
    b"Line",
    b"Square",
    b"Circle",
    b"Polygon",
    b"PolyLine",
    b"Highlight",
    b"Underline",
    b"Squiggly",
    b"StrikeOut",
    b"Stamp",
    b"Caret",
    b"Ink",
    b"Popup",
    b"FileAttachment",
    b"Sound",
    b"Redact",
];

fn name_is(dictionary: &Dictionary, key: &[u8], value: &[u8]) -> bool {
    matches!(dictionary.get(key), Ok(Object::Name(name)) if name == value)
}

fn dictionary_of(object: &Object) -> Option<&Dictionary> {
    match object {
        Object::Dictionary(dictionary) => Some(dictionary),
        Object::Stream(stream) => Some(&stream.dict),
        _ => None,
    }
}

/// Calls `visit` for every dictionary, direct or indirect, inside `object`.
fn each_dictionary<'a>(object: &'a Object, visit: &mut impl FnMut(&'a Dictionary)) {
    match object {
        Object::Array(items) => items.iter().for_each(|item| each_dictionary(item, visit)),
        Object::Dictionary(_) | Object::Stream(_) => {
            let dictionary = dictionary_of(object).expect("matched a dictionary");
            visit(dictionary);
            for (_, item) in dictionary.iter() {
                each_dictionary(item, visit);
            }
        }
        _ => {}
    }
}

/// Some writers (Figma among them) put a second Info dictionary inside the
/// catalog. An `/Info` text string, as in an output intent, is left alone.
fn has_nested_info(dictionary: &Dictionary) -> bool {
    matches!(
        dictionary.get(b"Info"),
        Ok(Object::Dictionary(_) | Object::Reference(_))
    )
}

/// Appearance state dictionaries (`/AP /N << /Yes ... >>`) are name maps too.
fn is_name_map_key(key: &[u8]) -> bool {
    NAME_MAPS.contains(&key) || matches!(key, b"N" | b"D" | b"R")
}

fn is_c2pa(dictionary: &Dictionary) -> bool {
    name_is(dictionary, b"AFRelationship", b"C2PA_Manifest")
        || name_is(dictionary, b"Subtype", b"application/c2pa")
}

fn is_attachment(dictionary: &Dictionary) -> bool {
    dictionary.has(b"EF")
        || name_is(dictionary, b"Type", b"EmbeddedFile")
        || name_is(dictionary, b"Subtype", b"FileAttachment")
}

fn is_signature(dictionary: &Dictionary) -> bool {
    name_is(dictionary, b"FT", b"Sig")
        || name_is(dictionary, b"Type", b"Sig")
        || name_is(dictionary, b"Type", b"DocTimeStamp")
        || (dictionary.has(b"ByteRange") && dictionary.has(b"Contents"))
}

fn is_markup(dictionary: &Dictionary) -> bool {
    matches!(dictionary.get(b"Subtype"), Ok(Object::Name(name)) if MARKUP.contains(&name.as_slice()))
}

/// Object numbers that make up C2PA manifests, including their embedded streams.
fn c2pa_objects(document: &Document) -> BTreeSet<ObjectId> {
    let mut found = BTreeSet::new();
    for (id, object) in &document.objects {
        let Some(dictionary) = dictionary_of(object).filter(|d| is_c2pa(d)) else {
            continue;
        };
        found.insert(*id);
        if let Ok(files) = dictionary.get(b"EF") {
            let files = match files {
                Object::Reference(id) => document.get_object(*id).ok(),
                other => Some(other),
            };
            if let Some(files) = files.and_then(dictionary_of) {
                found.extend(
                    files
                        .iter()
                        .filter_map(|(_, item)| item.as_reference().ok()),
                );
            }
        }
    }
    found
}

/// Signature dictionaries, signature fields, and the widgets that belong to them.
fn signature_objects(document: &Document) -> BTreeSet<ObjectId> {
    let mut found: BTreeSet<ObjectId> = document
        .objects
        .iter()
        .filter(|(_, object)| dictionary_of(object).is_some_and(is_signature))
        .map(|(id, _)| *id)
        .collect();
    loop {
        let children: Vec<ObjectId> = document
            .objects
            .iter()
            .filter(|(id, object)| {
                !found.contains(id) && dictionary_of(object).is_some_and(|d| {
                    !d.has(b"FT")
                        && matches!(d.get(b"Parent"), Ok(Object::Reference(p)) if found.contains(p))
                })
            })
            .map(|(id, _)| *id)
            .collect();
        if children.is_empty() {
            return found;
        }
        found.extend(children);
    }
}

/// The JPEG bytes of an image stream: `None` if it is not a JPEG, `Some(None)`
/// if the filters in front of the JPEG cannot be decoded.
fn jpeg_bytes(stream: &Stream) -> Option<Option<Vec<u8>>> {
    let filters: Vec<&[u8]> = match stream.dict.get(b"Filter") {
        Ok(Object::Name(name)) => vec![name],
        Ok(Object::Array(items)) => items
            .iter()
            .filter_map(|item| item.as_name().ok())
            .collect(),
        _ => return None,
    };
    let (last, wrappers) = filters.split_last()?;
    if !matches!(*last, b"DCTDecode" | b"DCT") {
        return None;
    }
    if wrappers.is_empty() {
        return Some(Some(stream.content.clone()));
    }
    // A predictor on a wrapping filter is not reproduced here.
    let plain_parameters = match stream.dict.get(b"DecodeParms") {
        Ok(Object::Array(items)) => items
            .iter()
            .take(wrappers.len())
            .all(|item| matches!(item, Object::Null)),
        Ok(_) => false,
        Err(_) => true,
    };
    if !plain_parameters {
        return Some(None);
    }
    let mut wrapped = stream.clone();
    wrapped.dict.remove(b"DecodeParms");
    wrapped.dict.remove(b"Subtype");
    wrapped.dict.set(
        "Filter",
        wrappers
            .iter()
            .map(|name| Object::Name(name.to_vec()))
            .collect::<Vec<_>>(),
    );
    Some(
        wrapped
            .decompressed_content_with_limit(512 * 1024 * 1024)
            .ok(),
    )
}

pub fn scan(document: &Document) -> Report {
    let mut report = Report {
        document_id: document.trailer.has(b"ID"),
        revisions: document.revision_count(),
        ..Report::default()
    };

    let info = document
        .trailer
        .get(b"Info")
        .ok()
        .and_then(|info| match info {
            Object::Reference(id) => document.get_dictionary(*id).ok(),
            other => dictionary_of(other),
        });
    if let Some(info) = info {
        for (key, value) in info.iter() {
            let value = lopdf::decode_text_string(value).unwrap_or_else(|_| "(not text)".into());
            report
                .info_fields
                .push((String::from_utf8_lossy(key).into_owned(), value));
        }
    }

    let mut dangling = false;
    for object in document.objects.values() {
        let mut check = |item: &Object| {
            dangling |= matches!(item, Object::Reference(id) if !document.objects.contains_key(id));
        };
        match object {
            Object::Array(items) => items.iter().for_each(&mut check),
            other => each_dictionary(other, &mut |d| {
                for (_, item) in d.iter() {
                    match item {
                        Object::Array(items) => items.iter().for_each(&mut check),
                        other => check(other),
                    }
                }
            }),
        }
    }
    if dangling {
        report
            .warnings
            .insert("Some objects are missing or unreadable; compare the result with the input.");
    }

    let c2pa = c2pa_objects(document);
    let signatures = signature_objects(document);
    report.c2pa = c2pa
        .iter()
        .filter(|id| {
            document
                .get_object(**id)
                .ok()
                .and_then(dictionary_of)
                .is_some_and(is_c2pa)
        })
        .count();
    // Signature fields and values are counted once per object, plus direct ones.
    report.signatures = signatures.len();

    let name_maps = name_map_objects(document);
    for (id, object) in &document.objects {
        // Keys of a name map are resource names, not metadata.
        let mut direct_name_maps: BTreeSet<*const Dictionary> = BTreeSet::new();
        if let Some(dictionary) = dictionary_of(object).filter(|_| name_maps.contains(id)) {
            direct_name_maps.insert(dictionary);
        }
        if let Object::Stream(stream) = object {
            match jpeg_bytes(stream) {
                Some(Some(bytes)) if jpeg::strip(&bytes).is_some() => {
                    report.images_with_metadata += 1;
                }
                Some(None) => {
                    report.unreadable_images += 1;
                    report.warnings.insert("A JPEG image cannot be decoded.");
                }
                _ => {}
            }
            if name_is(&stream.dict, b"Filter", b"JPXDecode") {
                report
                    .warnings
                    .insert("JPEG 2000 images may carry their own metadata; it is not cleaned.");
            }
        }
        let mut top = true;
        each_dictionary(object, &mut |dictionary| {
            let direct = !std::mem::take(&mut top);
            for (key, item) in dictionary.iter() {
                if let (true, Object::Dictionary(map)) = (is_name_map_key(key), item) {
                    direct_name_maps.insert(map);
                }
            }
            if !direct_name_maps.contains(&std::ptr::from_ref(dictionary)) {
                report.xmp += usize::from(dictionary.has(b"Metadata"));
                report.private_data += PRIVATE_KEYS.iter().filter(|k| dictionary.has(k)).count();
                report.nested_info += usize::from(has_nested_info(dictionary));
            }
            if direct && is_signature(dictionary) {
                report.signatures += 1;
            }
            if direct && is_c2pa(dictionary) {
                report.c2pa += 1;
            }
            if is_attachment(dictionary) && !c2pa.contains(id) {
                report.attachments += 1;
            }
            if is_markup(dictionary) {
                report.annotations += 1;
                report.annotation_authors +=
                    usize::from(AUTHOR_KEYS.iter().any(|key| dictionary.has(key)));
            }
            if dictionary.has(b"JS") {
                report
                    .warnings
                    .insert("The file contains JavaScript; it is kept.");
            }
            if dictionary.has(b"XFA") {
                report
                    .warnings
                    .insert("XFA form data is kept and may hold personal data.");
            }
            if dictionary.has(b"OCProperties") {
                report
                    .warnings
                    .insert("The file has optional layers; hidden ones are kept.");
            }
            if dictionary.has(b"FT") && dictionary.has(b"V") && !name_is(dictionary, b"FT", b"Sig")
            {
                report
                    .warnings
                    .insert("Filled-in form values are page content and are kept.");
            }
        });
    }
    report
}

struct Scrubber {
    options: Options,
    /// Objects that are being deleted.
    removed: BTreeSet<ObjectId>,
}

impl Scrubber {
    fn drops_dictionary(&self, d: &Dictionary) -> bool {
        is_c2pa(d)
            || (self.options.remove_attachments && is_attachment(d))
            || (self.options.remove_signatures && is_signature(d))
            || (self.options.remove_annotations && is_markup(d))
    }

    fn drops(&self, object: &Object) -> bool {
        match object {
            Object::Reference(id) => self.removed.contains(id),
            other => dictionary_of(other).is_some_and(|d| self.drops_dictionary(d)),
        }
    }

    fn object(&self, object: &mut Object, name_map: bool) {
        match object {
            Object::Array(items) => {
                items.retain(|item| !self.drops(item));
                items.iter_mut().for_each(|item| self.object(item, false));
            }
            Object::Dictionary(dictionary) => self.dictionary(dictionary, name_map),
            Object::Stream(stream) => self.dictionary(&mut stream.dict, false),
            _ => {}
        }
    }

    fn dictionary(&self, dictionary: &mut Dictionary, name_map: bool) {
        if !name_map {
            let author = is_markup(dictionary);
            let mut keys: Vec<&[u8]> = vec![b"Metadata"];
            keys.extend(PRIVATE_KEYS);
            keys.extend(ASSOCIATION_KEYS);
            if self.options.remove_attachments {
                keys.push(b"EmbeddedFiles");
                keys.push(b"EF");
            }
            if self.options.remove_signatures {
                keys.extend(SIGNATURE_KEYS);
            }
            if author {
                keys.extend(AUTHOR_KEYS);
            }
            for key in keys {
                dictionary.remove(key);
            }
            if has_nested_info(dictionary) {
                dictionary.remove(b"Info");
            }
        }

        // A name tree stores `[name value name value ...]`; drop whole pairs.
        if let Ok(Object::Array(pairs)) = dictionary.get_mut(b"Names") {
            let kept: Vec<Object> = pairs
                .chunks(2)
                .filter(|pair| !pair.iter().any(|item| self.drops(item)))
                .flatten()
                .cloned()
                .collect();
            *pairs = kept;
        }

        let gone: Vec<Vec<u8>> = dictionary
            .iter()
            .filter(|(_, item)| !matches!(item, Object::Array(_)) && self.drops(item))
            .map(|(key, _)| key.clone())
            .collect();
        for key in gone {
            dictionary.remove(&key);
        }

        let keys: Vec<Vec<u8>> = dictionary.iter().map(|(key, _)| key.clone()).collect();
        for key in keys {
            if let Ok(item) = dictionary.get_mut(&key) {
                self.object(item, is_name_map_key(&key));
            }
        }
    }
}

/// Indirect objects that are used as name maps somewhere in the document.
fn name_map_objects(document: &Document) -> BTreeSet<ObjectId> {
    let mut found = BTreeSet::new();
    for object in document.objects.values() {
        each_dictionary(object, &mut |dictionary| {
            for (key, item) in dictionary.iter() {
                if let (true, Object::Reference(id)) = (is_name_map_key(key), item) {
                    found.insert(*id);
                }
            }
        });
    }
    found
}

fn clean_images(document: &mut Document) {
    for object in document.objects.values_mut() {
        let Object::Stream(stream) = object else {
            continue;
        };
        let Some(cleaned) = jpeg_bytes(stream).flatten().and_then(|b| jpeg::strip(&b)) else {
            continue;
        };
        // Keep the JPEG's own parameters (colour transform), drop the wrappers'.
        let parameters = match stream.dict.get(b"DecodeParms") {
            Ok(Object::Array(items)) => items.last().cloned(),
            Ok(other) => Some(other.clone()),
            Err(_) => None,
        };
        stream.dict.remove(b"DecodeParms");
        if let Some(parameters) = parameters.filter(|p| !matches!(p, Object::Null)) {
            stream.dict.set("DecodeParms", parameters);
        }
        stream
            .dict
            .set("Filter", Object::Name(b"DCTDecode".to_vec()));
        stream.set_content(cleaned);
    }
}

/// Removes everything `options` covers from the parsed document.
fn scrub(document: &mut Document, options: Options) {
    let mut removed = c2pa_objects(document);
    if options.remove_signatures {
        removed.extend(signature_objects(document));
    }
    let mut scrubber = Scrubber { options, removed };
    for (id, object) in &document.objects {
        if dictionary_of(object).is_some_and(|d| scrubber.drops_dictionary(d)) {
            scrubber.removed.insert(*id);
        }
    }

    // Blank removed objects, so a leftover reference cannot keep their data.
    for id in &scrubber.removed {
        document.objects.insert(*id, Object::Null);
    }

    clean_images(document);
    let name_maps = name_map_objects(document);
    for (id, object) in &mut document.objects {
        scrubber.object(object, name_maps.contains(id));
    }

    // The new trailer holds only the root: no Info, no ID, no old xref data.
    let root = document.trailer.get(b"Root").cloned();
    document.trailer = Dictionary::new();
    if let Ok(root) = root {
        document.trailer.set("Root", root);
    }
    document.prune_objects();
}

/// Lists what would survive cleaning although it should not.
fn leftovers(report: &Report, options: Options) -> Vec<&'static str> {
    let mut left = Vec::new();
    let mut check = |bad: bool, name| {
        if bad {
            left.push(name);
        }
    };
    check(!report.info_fields.is_empty(), "Info dictionary");
    check(report.document_id, "document ID");
    check(report.nested_info > 0, "nested Info dictionary");
    check(report.xmp > 0, "XMP");
    check(report.private_data > 0, "private editing data");
    check(report.c2pa > 0, "C2PA manifest");
    check(report.images_with_metadata > 0, "image metadata");
    check(report.annotation_authors > 0, "annotation authors");
    check(report.revisions > 1, "earlier revisions");
    check(
        options.remove_signatures && report.signatures > 0,
        "signatures",
    );
    check(
        options.remove_attachments && report.attachments > 0,
        "attachments",
    );
    check(
        options.remove_annotations && report.annotations > 0,
        "annotations",
    );
    left
}

pub fn load(path: &Path) -> Result<Document> {
    Document::load(path).map_err(|error| {
        format!("Cannot read this as a PDF; it may be damaged or cut off ({error}).").into()
    })
}

/// Cleans `input` into the new file `output` and returns what was found before.
pub fn clean(input: &Path, output: &Path, options: Options) -> Result<Report> {
    if output.exists() {
        return Err(format!(
            "{} already exists; it is not overwritten.",
            output.display()
        )
        .into());
    }
    let mut document = load(input)?;
    if document.is_encrypted() || document.was_encrypted() {
        return Err("The PDF is encrypted. Remove the password first.".into());
    }
    if document.xref_recovery.is_some() {
        return Err("The PDF has a damaged cross-reference table; re-save it first.".into());
    }
    let before = scan(&document);
    if before.signatures > 0 && !options.remove_signatures {
        return Err("The PDF is signed. Cleaning breaks the signature; \
                    use --remove-signatures to delete it."
            .into());
    }
    if before.attachments > 0 && !options.remove_attachments {
        return Err(
            "The PDF has attached files, which carry their own metadata; \
                    use --remove-attachments to delete them."
                .into(),
        );
    }

    if before.unreadable_images > 0 {
        return Err(
            "The PDF has a JPEG image that cannot be decoded, so its metadata \
                    cannot be removed."
                .into(),
        );
    }

    let pages = document.get_pages();
    if pages.is_empty() {
        return Err("The PDF has no readable pages.".into());
    }
    let contents: Vec<Vec<u8>> = pages
        .values()
        .map(|id| document.get_page_content(*id))
        .collect();

    scrub(&mut document, options);

    let parent = output.parent().filter(|path| !path.as_os_str().is_empty());
    let mut temporary = NamedTempFile::new_in(parent.unwrap_or_else(|| Path::new(".")))?;
    document.save_to(temporary.as_file_mut())?;
    temporary.as_file().sync_all()?;

    // Re-read the written file and prove that the promised data is gone.
    let written = load(temporary.path())?;
    let left = leftovers(&scan(&written), options);
    if !left.is_empty() {
        return Err(format!("Verification failed, still present: {}.", left.join(", ")).into());
    }
    let written_contents: Vec<Vec<u8>> = written
        .get_pages()
        .values()
        .map(|id| written.get_page_content(*id))
        .collect();
    if written.xref_recovery.is_some() || written_contents != contents {
        return Err("Verification failed: the pages changed.".into());
    }
    temporary.persist_noclobber(output)?;
    Ok(before)
}
