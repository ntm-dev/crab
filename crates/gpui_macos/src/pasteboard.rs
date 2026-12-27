use std::path::PathBuf;

use objc2::{
    ClassType, Message,
    rc::Retained,
    runtime::{AnyObject, ProtocolObject},
};
use objc2_app_kit::{
    NSPasteboard, NSPasteboardItem, NSPasteboardNameFind, NSPasteboardType,
    NSPasteboardTypeFileURL, NSPasteboardTypePNG, NSPasteboardTypeString, NSPasteboardTypeTIFF,
    NSPasteboardURLReadingFileURLsOnlyKey, NSPasteboardWriting,
};
use objc2_foundation::{NSArray, NSData, NSDictionary, NSNumber, NSString, NSURL};
use smallvec::SmallVec;
use strum::IntoEnumIterator as _;

use crate::platform::ns_url_to_path;
use gpui::{
    ClipboardEntry, ClipboardItem, ClipboardString, ExternalPaths, Image, ImageFormat, hash,
};

pub struct Pasteboard {
    inner: Retained<NSPasteboard>,
    text_hash_type: Retained<NSPasteboardType>,
    metadata_type: Retained<NSPasteboardType>,
}

impl Pasteboard {
    pub fn general() -> Self {
        Self::new(NSPasteboard::generalPasteboard())
    }

    pub fn find() -> Self {
        // SAFETY: This is a constant that AppKit sets before any of our code runs.
        Self::new(NSPasteboard::pasteboardWithName(unsafe {
            NSPasteboardNameFind
        }))
    }

    #[cfg(test)]
    pub fn unique() -> Self {
        Self::new(NSPasteboard::pasteboardWithUniqueName())
    }

    fn new(inner: Retained<NSPasteboard>) -> Self {
        Self {
            inner,
            text_hash_type: NSString::from_str("zed-text-hash"),
            metadata_type: NSString::from_str("zed-metadata"),
        }
    }

    pub fn read(&self) -> Option<ClipboardItem> {
        // Check for file paths first
        let paths = file_paths(&self.inner);
        if !paths.is_empty() {
            let mut entries = vec![ClipboardEntry::ExternalPaths(ExternalPaths(paths))];

            // Also include the string representation so text editors can
            // paste the path as text.
            if let Some(string_item) = self.read_string_from_pasteboard() {
                entries.push(string_item);
            }

            return Some(ClipboardItem { entries });
        }

        // Next, check for a plain string.
        if let Some(string_entry) = self.read_string_from_pasteboard() {
            return Some(ClipboardItem {
                entries: vec![string_entry],
            });
        }

        // Finally, try the various supported image types.
        ImageFormat::iter().find_map(|format| self.read_image(format))
    }

    fn read_image(&self, format: ImageFormat) -> Option<ClipboardItem> {
        let bytes = self.data_for_type(&image_type(format))?;
        let id = hash(&bytes);

        Some(ClipboardItem {
            entries: vec![ClipboardEntry::Image(Image { format, bytes, id })],
        })
    }

    fn read_string_from_pasteboard(&self) -> Option<ClipboardEntry> {
        // SAFETY: This is a constant that AppKit sets before any of our code runs.
        let text_bytes = self.data_for_type(unsafe { NSPasteboardTypeString })?;

        let text = String::from_utf8_lossy(&text_bytes).to_string();
        let metadata = self
            .data_for_type(&self.text_hash_type)
            .and_then(|hash_bytes| {
                let hash_bytes = hash_bytes.as_slice().try_into().ok()?;
                let hash = u64::from_be_bytes(hash_bytes);
                let metadata = self.data_for_type(&self.metadata_type)?;

                if hash == ClipboardString::text_hash(&text) {
                    String::from_utf8(metadata).ok()
                } else {
                    None
                }
            });

        Some(ClipboardEntry::String(ClipboardString { text, metadata }))
    }

    fn data_for_type(&self, kind: &NSPasteboardType) -> Option<Vec<u8>> {
        if !self.inner.types()?.containsObject(kind) {
            return None;
        }
        self.inner.dataForType(kind).map(|data| data.to_vec())
    }

    pub fn write(&self, item: ClipboardItem) {
        match item.entries.as_slice() {
            [] => {
                // Writing an empty list of entries just clears the clipboard.
                self.inner.clearContents();
            }
            [ClipboardEntry::String(string)] => {
                self.write_plaintext(string);
            }
            [ClipboardEntry::Image(image)] => {
                self.write_image(image);
            }
            _ => {
                // Images are only written when they are the sole entry.
                let mut combined: Option<ClipboardString> = None;
                let mut paths = Vec::new();

                for entry in item.entries {
                    match entry {
                        ClipboardEntry::String(text) => {
                            let combined = combined.get_or_insert_with(|| ClipboardString {
                                text: String::new(),
                                metadata: None,
                            });
                            combined.text.push_str(&text.text());
                            if combined.metadata.is_none() {
                                combined.metadata = text.metadata;
                            }
                        }
                        ClipboardEntry::ExternalPaths(external_paths) => {
                            paths.extend(external_paths.0);
                        }
                        ClipboardEntry::Image(_) => {}
                    }
                }

                match (paths.is_empty(), combined) {
                    (true, Some(combined)) => self.write_plaintext(&combined),
                    (true, None) => {
                        self.inner.clearContents();
                    }
                    (false, combined) => self.write_file_paths(&paths, combined.as_ref()),
                }
            }
        }
    }

    /// Writes one pasteboard item per path. The text goes on the first of them, which is where
    /// it is looked for when the pasteboard is read as text.
    fn write_file_paths(&self, paths: &[PathBuf], text: Option<&ClipboardString>) {
        let mut text = text;
        let mut items: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> = Vec::new();
        for path in paths {
            let url = if path.is_dir() {
                NSURL::from_directory_path(path)
            } else {
                NSURL::from_file_path(path)
            };
            let Some(url) = url else {
                log::warn!("a path with an interior nul byte was not copied");
                continue;
            };
            let Some(url) = url.absoluteString() else {
                log::warn!("a path without a file URL was not copied");
                continue;
            };
            let item = NSPasteboardItem::new();
            // SAFETY: This is a constant that AppKit sets before any of our code runs.
            item.setString_forType(&url, unsafe { NSPasteboardTypeFileURL });
            if let Some(text) = text.take() {
                for (data, kind) in self.plaintext_data(text) {
                    item.setData_forType(&data, &kind);
                }
            }
            items.push(ProtocolObject::from_retained(item));
        }

        self.inner.clearContents();
        if !self
            .inner
            .writeObjects(&NSArray::from_retained_slice(&items))
        {
            log::error!("the pasteboard did not take the copied paths");
        }
    }

    fn write_plaintext(&self, string: &ClipboardString) {
        self.inner.clearContents();
        for (data, kind) in self.plaintext_data(string) {
            self.set_data(&data, &kind);
        }
    }

    fn plaintext_data(
        &self,
        string: &ClipboardString,
    ) -> Vec<(Retained<NSData>, Retained<NSPasteboardType>)> {
        let mut data = vec![(
            NSData::with_bytes(string.text.as_bytes()),
            // SAFETY: This is a constant that AppKit sets before any of our code runs.
            unsafe { NSPasteboardTypeString }.retain(),
        )];
        if let Some(metadata) = string.metadata.as_ref() {
            let hash_bytes = ClipboardString::text_hash(&string.text).to_be_bytes();
            data.push((NSData::with_bytes(&hash_bytes), self.text_hash_type.clone()));
            data.push((
                NSData::with_bytes(metadata.as_bytes()),
                self.metadata_type.clone(),
            ));
        }
        data
    }

    fn write_image(&self, image: &Image) {
        self.inner.clearContents();
        self.set_data(&NSData::with_bytes(&image.bytes), &image_type(image.format));
    }

    fn set_data(&self, data: &NSData, kind: &NSPasteboardType) {
        if !self.inner.setData_forType(Some(data), kind) {
            log::error!("the pasteboard did not take the copied {kind}");
        }
    }
}

/// The files on a pasteboard: the one of a copy, or the one of a drag.
pub(crate) fn file_paths(pasteboard: &NSPasteboard) -> SmallVec<[PathBuf; 2]> {
    let files_only = NSNumber::new_bool(true);
    let files_only: &AnyObject = &files_only;
    // SAFETY: The key is a constant of AppKit's that takes a boolean number, and NSURL is a class
    // that can be read from a pasteboard.
    let urls = unsafe {
        pasteboard.readObjectsForClasses_options(
            &NSArray::from_slice(&[NSURL::class()]),
            Some(&NSDictionary::from_slices(
                &[NSPasteboardURLReadingFileURLsOnlyKey],
                &[files_only],
            )),
        )
    };
    urls.iter()
        .flat_map(|urls| urls.iter())
        .filter_map(|url| {
            let url = url.downcast::<NSURL>().ok()?;
            // Finder refers to a file by its number rather than by its path.
            let url = url.filePathURL().unwrap_or(url);
            match ns_url_to_path(&url) {
                Ok(path) => Some(path),
                Err(error) => {
                    log::warn!("skipped a file on the pasteboard: {error}");
                    None
                }
            }
        })
        .collect()
}

// See https://developer.apple.com/documentation/uniformtypeidentifiers/uttype-swift.struct/
fn image_type(format: ImageFormat) -> Retained<NSPasteboardType> {
    let identifier = match format {
        // The two formats that AppKit has a pasteboard type for.
        // SAFETY: These are constants that AppKit sets before any of our code runs.
        ImageFormat::Png => return unsafe { NSPasteboardTypePNG }.retain(),
        ImageFormat::Tiff => return unsafe { NSPasteboardTypeTIFF }.retain(),
        ImageFormat::Jpeg => "public.jpeg",
        ImageFormat::Gif => "com.compuserve.gif",
        ImageFormat::Webp => "org.webmproject.webp",
        ImageFormat::Bmp => "com.microsoft.bmp",
        ImageFormat::Svg => "public.svg-image",
        ImageFormat::Ico => "com.microsoft.ico",
        // https://en.wikipedia.org/w/index.php?title=Netpbm&oldid=1336679433 under Uniform Type Identifier
        ImageFormat::Pnm => "public.pbm",
    };
    NSString::from_str(identifier)
}

#[cfg(test)]
mod tests {
    use gpui::{ClipboardEntry, ClipboardItem, ClipboardString, ImageFormat};
    use objc2::rc::autoreleasepool;

    use super::*;

    /// Writes files the way Finder does, with their paths as text beside them.
    fn simulate_external_file_copy(pasteboard: &Pasteboard, paths: &[&str]) {
        let items = paths
            .iter()
            .enumerate()
            .map(|(index, path)| {
                let item = NSPasteboardItem::new();
                let url = NSURL::fileURLWithPath(&NSString::from_str(path));
                let url = url.absoluteString().expect("a file URL has a string");
                unsafe {
                    assert!(item.setString_forType(&url, NSPasteboardTypeFileURL));
                    if index == 0 {
                        let text = NSString::from_str(&paths.join("\n"));
                        assert!(item.setString_forType(&text, NSPasteboardTypeString));
                    }
                }
                ProtocolObject::from_retained(item)
            })
            .collect::<Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>>>();
        pasteboard.inner.clearContents();
        assert!(
            pasteboard
                .inner
                .writeObjects(&NSArray::from_retained_slice(&items))
        );
    }

    #[test]
    fn test_write_external_paths() {
        let pasteboard = Pasteboard::unique();
        let paths = vec![PathBuf::from("/tmp/one.txt"), PathBuf::from("/tmp/two")];
        let item = ClipboardItem::new_external_paths(paths.clone());
        pasteboard.write(item.clone());

        let read = pasteboard.read().expect("expected pasteboard contents");
        assert_eq!(
            read.external_paths().map(|p| p.paths()),
            Some(paths.as_slice())
        );
        assert_eq!(read.text().as_deref(), Some("/tmp/one.txt\n/tmp/two"));
        assert_eq!(read, item);
    }

    #[test]
    fn test_string() {
        let pasteboard = Pasteboard::unique();
        assert_eq!(pasteboard.read(), None);

        let item = ClipboardItem::new_string("1".to_string());
        pasteboard.write(item.clone());
        assert_eq!(pasteboard.read(), Some(item));

        let item = ClipboardItem {
            entries: vec![ClipboardEntry::String(
                ClipboardString::new("2".to_string()).with_json_metadata(vec![3, 4]),
            )],
        };
        pasteboard.write(item.clone());
        assert_eq!(pasteboard.read(), Some(item));

        let text_from_other_app = "text from other app";
        let data = NSData::with_bytes(text_from_other_app.as_bytes());
        pasteboard.set_data(&data, unsafe { NSPasteboardTypeString });
        assert_eq!(
            pasteboard.read(),
            Some(ClipboardItem::new_string(text_from_other_app.to_string()))
        );
    }

    #[test]
    fn test_custom_types_survive_creation_autorelease_pool() {
        let pasteboard = autoreleasepool(|_| Pasteboard::unique());

        assert_eq!(pasteboard.text_hash_type.to_string(), "zed-text-hash");
        assert_eq!(pasteboard.metadata_type.to_string(), "zed-metadata");
    }

    #[test]
    fn test_read_external_path() {
        let pasteboard = Pasteboard::unique();

        simulate_external_file_copy(&pasteboard, &["/test.txt"]);

        let item = pasteboard.read().expect("should read clipboard item");

        // Test both ExternalPaths and String entries exist
        assert_eq!(item.entries.len(), 2);

        // Test first entry is ExternalPaths
        match &item.entries[0] {
            ClipboardEntry::ExternalPaths(ep) => {
                assert_eq!(ep.paths(), &[PathBuf::from("/test.txt")]);
            }
            other => panic!("expected ExternalPaths, got {:?}", other),
        }

        // Test second entry is String
        match &item.entries[1] {
            ClipboardEntry::String(s) => {
                assert_eq!(s.text(), "/test.txt");
            }
            other => panic!("expected String, got {:?}", other),
        }
    }

    #[test]
    fn test_read_external_paths_with_spaces() {
        let pasteboard = Pasteboard::unique();
        let paths = ["/some file with spaces.txt"];

        simulate_external_file_copy(&pasteboard, &paths);

        let item = pasteboard.read().expect("should read clipboard item");

        match &item.entries[0] {
            ClipboardEntry::ExternalPaths(ep) => {
                assert_eq!(ep.paths(), &[PathBuf::from("/some file with spaces.txt")]);
            }
            other => panic!("expected ExternalPaths, got {:?}", other),
        }
    }

    #[test]
    fn test_read_multiple_external_paths() {
        let pasteboard = Pasteboard::unique();
        let paths = ["/file.txt", "/image.png"];

        simulate_external_file_copy(&pasteboard, &paths);

        let item = pasteboard.read().expect("should read clipboard item");
        assert_eq!(item.entries.len(), 2);

        // Test both ExternalPaths and String entries exist
        match &item.entries[0] {
            ClipboardEntry::ExternalPaths(ep) => {
                assert_eq!(
                    ep.paths(),
                    &[PathBuf::from("/file.txt"), PathBuf::from("/image.png"),]
                );
            }
            other => panic!("expected ExternalPaths, got {:?}", other),
        }

        match &item.entries[1] {
            ClipboardEntry::String(s) => {
                assert_eq!(s.text(), "/file.txt\n/image.png");
                assert_eq!(s.metadata, None);
            }
            other => panic!("expected String, got {:?}", other),
        }
    }

    #[test]
    fn test_read_image() {
        let pasteboard = Pasteboard::unique();

        // Smallest valid PNG: 1x1 transparent pixel
        let png_bytes: &[u8] = &[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78,
            0x9C, 0x62, 0x00, 0x00, 0x00, 0x02, 0x00, 0x01, 0xE5, 0x27, 0xDE, 0xFC, 0x00, 0x00,
            0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];

        pasteboard.inner.clearContents();
        pasteboard.set_data(&NSData::with_bytes(png_bytes), unsafe {
            NSPasteboardTypePNG
        });

        let item = pasteboard.read().expect("should read PNG image");

        // Test Image entry exists
        assert_eq!(item.entries.len(), 1);
        match &item.entries[0] {
            ClipboardEntry::Image(img) => {
                assert_eq!(img.format, ImageFormat::Png);
                assert_eq!(img.bytes, png_bytes);
            }
            other => panic!("expected Image, got {:?}", other),
        }
    }
}
