//! Builds release archives from the samples in `fixtures/ingest/`.

#![allow(dead_code)]

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

use zip::ZipWriter;
use zip::write::SimpleFileOptions;

/// `fixtures/ingest/<dataset>`.
pub fn fixture_dir(dataset: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/ingest")
        .join(dataset)
}

/// Zips `fixtures/ingest/<dataset>` into `dest`, laid out as the real release
/// is. `edit` sees each file's path inside the archive and its bytes, and
/// returns the path and bytes to store, or `None` to leave the file out.
pub fn zip_fixture(
    dataset: &str,
    dest: &Path,
    edit: impl Fn(&str, Vec<u8>) -> Option<(String, Vec<u8>)>,
) {
    let root = fixture_dir(dataset);
    let mut files = Vec::new();
    collect(&root, &root, &mut files);
    files.sort();

    let mut zip = ZipWriter::new(File::create(dest).unwrap());
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    for name in files {
        if name.ends_with("README.md") {
            continue;
        }
        let bytes = fs::read(root.join(&name)).unwrap();
        if let Some((name, bytes)) = edit(&name, bytes) {
            zip.start_file(name, options).unwrap();
            zip.write_all(&bytes).unwrap();
        }
    }
    zip.finish().unwrap();
}

/// Zips the sample unchanged.
pub fn zip_sample(dataset: &str, dest: &Path) {
    zip_fixture(dataset, dest, |name, bytes| Some((name.to_owned(), bytes)));
}

fn collect(root: &Path, dir: &Path, out: &mut Vec<String>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect(root, &path, out);
        } else {
            let relative = path.strip_prefix(root).unwrap();
            let parts: Vec<_> = relative.iter().map(|part| part.to_str().unwrap()).collect();
            out.push(parts.join("/"));
        }
    }
}

/// Appends `line` (CRLF-terminated, like the real files) to a CSV.
pub fn append_line(bytes: Vec<u8>, line: &str) -> Vec<u8> {
    let mut bytes = bytes;
    bytes.extend_from_slice(line.as_bytes());
    bytes.extend_from_slice(b"\r\n");
    bytes
}
