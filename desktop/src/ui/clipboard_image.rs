use gpui::{ClipboardEntry, ClipboardItem, ImageFormat, KeyDownEvent};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PastedImagePayload {
    Bytes {
        bytes: Vec<u8>,
        mime_type: &'static str,
        extension: &'static str,
    },
    Files(Vec<PathBuf>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipboardPasteOutcome {
    Images(PastedImagePayload),
    UnsupportedImageFormat(ImageFormat),
    PassThroughText,
}

pub fn is_supported_image_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "tif" | "tiff"
            )
        })
        .unwrap_or(false)
}

pub fn supported_clipboard_image_spec(format: ImageFormat) -> Option<(&'static str, &'static str)> {
    match format {
        ImageFormat::Png => Some(("image/png", "png")),
        ImageFormat::Jpeg => Some(("image/jpeg", "jpg")),
        ImageFormat::Webp => Some(("image/webp", "webp")),
        ImageFormat::Gif => Some(("image/gif", "gif")),
        ImageFormat::Bmp => Some(("image/bmp", "bmp")),
        ImageFormat::Tiff => Some(("image/tiff", "tiff")),
        _ => None,
    }
}

pub fn next_pasted_image_name(seq: u64, extension: &str) -> String {
    let ext = extension.trim().trim_start_matches('.');
    if ext.is_empty() {
        format!("pasted-image-{seq}.png")
    } else {
        format!("pasted-image-{seq}.{ext}")
    }
}

pub fn is_paste_keystroke(event: &KeyDownEvent) -> bool {
    if !event.keystroke.key.eq_ignore_ascii_case("v") {
        return false;
    }
    let m = &event.keystroke.modifiers;
    #[cfg(target_os = "macos")]
    {
        m.platform && !m.control && !m.alt && !m.shift
    }
    #[cfg(not(target_os = "macos"))]
    {
        m.control && !m.platform && !m.alt && !m.shift
    }
}

pub fn extract_clipboard_images_with<F>(
    item: &ClipboardItem,
    is_existing_file: F,
) -> ClipboardPasteOutcome
where
    F: Fn(&Path) -> bool,
{
    let mut external_paths = Vec::new();
    for entry in item.entries() {
        if let ClipboardEntry::ExternalPaths(paths) = entry {
            external_paths.extend(paths.paths().iter().cloned());
        }
    }
    if !external_paths.is_empty() {
        if external_paths
            .iter()
            .all(|path| is_existing_file(path) && is_supported_image_extension(path))
        {
            return ClipboardPasteOutcome::Images(PastedImagePayload::Files(external_paths));
        }
        return ClipboardPasteOutcome::PassThroughText;
    }

    let has_non_empty_text = item.entries().iter().any(|entry| match entry {
        ClipboardEntry::String(s) => !s.text().trim().is_empty(),
        _ => false,
    });
    if has_non_empty_text {
        return ClipboardPasteOutcome::PassThroughText;
    }

    for entry in item.entries() {
        if let ClipboardEntry::Image(img) = entry {
            if img.bytes.is_empty() {
                continue;
            }
            return match supported_clipboard_image_spec(img.format) {
                Some((mime_type, extension)) => {
                    ClipboardPasteOutcome::Images(PastedImagePayload::Bytes {
                        bytes: img.bytes.clone(),
                        mime_type,
                        extension,
                    })
                }
                None => ClipboardPasteOutcome::UnsupportedImageFormat(img.format),
            };
        }
    }

    ClipboardPasteOutcome::PassThroughText
}

pub fn extract_clipboard_images(item: &ClipboardItem) -> ClipboardPasteOutcome {
    extract_clipboard_images_with(item, |path| path.is_file())
}

pub fn resolve_clipboard_paste(item: Option<&ClipboardItem>) -> ClipboardPasteOutcome {
    if let Some(clipboard) = item {
        let outcome = extract_clipboard_images(clipboard);
        if !matches!(outcome, ClipboardPasteOutcome::PassThroughText) {
            return outcome;
        }
        if let Some(payload) = read_macos_pasteboard_image_fallback(clipboard.text().as_deref()) {
            return ClipboardPasteOutcome::Images(payload);
        }
        return ClipboardPasteOutcome::PassThroughText;
    }

    if let Some(payload) = read_macos_pasteboard_image_fallback(None) {
        return ClipboardPasteOutcome::Images(payload);
    }
    ClipboardPasteOutcome::PassThroughText
}

fn text_matches_file_basename(existing_text: Option<&str>, path: &Path) -> bool {
    let Some(text) = existing_text.map(str::trim) else {
        return true;
    };
    if text.is_empty() {
        return true;
    }
    let matches_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .map(|name| name == text)
        .unwrap_or(false);
    matches_name || path.to_string_lossy() == text
}

#[cfg(target_os = "macos")]
fn read_macos_pasteboard_image_fallback(existing_text: Option<&str>) -> Option<PastedImagePayload> {
    use objc2_app_kit::{NSPasteboard, NSPasteboardTypeFileURL, NSPasteboardTypePNG, NSPasteboardTypeTIFF};
    use objc2_foundation::{NSString, NSURL};

    let pasteboard = NSPasteboard::generalPasteboard();

    // Catch modern macOS apps that copy an image file via public.file-url
    // without also setting the deprecated NSFilenamesPboardType.
    if let Some(file_url_str) = pasteboard.stringForType(unsafe { NSPasteboardTypeFileURL }) {
        if let Some(url) = NSURL::URLWithString(&file_url_str) {
            if url.isFileURL() {
                if let Some(path_str) = url.path() {
                    let path = PathBuf::from(path_str.to_string());
                    if path.is_file()
                        && is_supported_image_extension(&path)
                        && text_matches_file_basename(existing_text, &path)
                    {
                        return Some(PastedImagePayload::Files(vec![path]));
                    }
                }
            }
        }
    }

    // Only inspect raw image types if there is no real plain text on the clipboard
    // (avoids hijacking rich-text / spreadsheet copies that also carry a TIFF preview).
    let has_non_empty_text = existing_text
        .map(|text| !text.trim().is_empty())
        .unwrap_or(false);
    if has_non_empty_text {
        return None;
    }

    let jpeg_type = NSString::from_str("public.jpeg");
    let webp_type = NSString::from_str("org.webmproject.webp");
    let gif_type = NSString::from_str("com.compuserve.gif");
    let bmp_type = NSString::from_str("com.microsoft.bmp");
    let candidates: [(&NSString, &str, &str); 6] = [
        (unsafe { NSPasteboardTypePNG }, "image/png", "png"),
        (&jpeg_type, "image/jpeg", "jpg"),
        (&webp_type, "image/webp", "webp"),
        (&gif_type, "image/gif", "gif"),
        (&bmp_type, "image/bmp", "bmp"),
        (unsafe { NSPasteboardTypeTIFF }, "image/tiff", "tiff"),
    ];

    for (ut_type, mime_type, extension) in candidates {
        if let Some(data) = pasteboard.dataForType(ut_type) {
            let bytes = data.to_vec();
            if !bytes.is_empty() {
                return Some(PastedImagePayload::Bytes {
                    bytes,
                    mime_type,
                    extension,
                });
            }
        }
    }
    None
}

#[cfg(not(target_os = "macos"))]
fn read_macos_pasteboard_image_fallback(_existing_text: Option<&str>) -> Option<PastedImagePayload> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{ClipboardString, ExternalPaths, Image, Keystroke, Modifiers};

    #[test]
    fn extracts_raw_clipboard_image_when_no_text() {
        let img = Image::from_bytes(ImageFormat::Png, vec![0x89, 0x50, 0x4E, 0x47]);
        let item = ClipboardItem::new_image(&img);
        assert_eq!(
            extract_clipboard_images_with(&item, |_| true),
            ClipboardPasteOutcome::Images(PastedImagePayload::Bytes {
                bytes: vec![0x89, 0x50, 0x4E, 0x47],
                mime_type: "image/png",
                extension: "png",
            })
        );
    }

    #[test]
    fn extracts_bmp_and_tiff_clipboard_images() {
        for (format, want_mime, want_ext) in [
            (ImageFormat::Bmp, "image/bmp", "bmp"),
            (ImageFormat::Tiff, "image/tiff", "tiff"),
        ] {
            let img = Image::from_bytes(format, vec![1, 2, 3, 4]);
            let item = ClipboardItem::new_image(&img);
            assert_eq!(
                extract_clipboard_images_with(&item, |_| true),
                ClipboardPasteOutcome::Images(PastedImagePayload::Bytes {
                    bytes: vec![1, 2, 3, 4],
                    mime_type: want_mime,
                    extension: want_ext,
                })
            );
        }
    }

    #[test]
    fn extracts_image_when_companion_string_is_whitespace() {
        let item = ClipboardItem {
            entries: vec![
                ClipboardEntry::String(ClipboardString::new("   \n ".into())),
                ClipboardEntry::Image(Image::from_bytes(ImageFormat::Png, vec![1, 2, 3])),
            ],
        };
        assert_eq!(
            extract_clipboard_images_with(&item, |_| true),
            ClipboardPasteOutcome::Images(PastedImagePayload::Bytes {
                bytes: vec![1, 2, 3],
                mime_type: "image/png",
                extension: "png",
            })
        );
    }

    #[test]
    fn passes_through_text_when_non_empty_text_coexists_with_image() {
        // Spreadsheet / rich-text copies on Windows carry both CF_UNICODETEXT and CF_DIB.
        let item = ClipboardItem {
            entries: vec![
                ClipboardEntry::String(ClipboardString::new("col1\tcol2".into())),
                ClipboardEntry::Image(Image::from_bytes(ImageFormat::Bmp, vec![0x42, 0x4D, 1, 2])),
            ],
        };
        assert_eq!(
            extract_clipboard_images_with(&item, |_| true),
            ClipboardPasteOutcome::PassThroughText
        );
    }

    #[test]
    fn extracts_copied_image_files_even_with_finder_filename_string() {
        let item = ClipboardItem {
            entries: vec![
                ClipboardEntry::ExternalPaths(ExternalPaths(
                    vec![PathBuf::from("/tmp/a.png"), PathBuf::from("/tmp/b.JPG")].into(),
                )),
                ClipboardEntry::String(ClipboardString::new("a.png\nb.JPG".into())),
            ],
        };
        assert_eq!(
            extract_clipboard_images_with(&item, |_| true),
            ClipboardPasteOutcome::Images(PastedImagePayload::Files(vec![
                PathBuf::from("/tmp/a.png"),
                PathBuf::from("/tmp/b.JPG"),
            ]))
        );
    }

    #[test]
    fn passes_through_non_image_external_paths() {
        let item = ClipboardItem {
            entries: vec![
                ClipboardEntry::ExternalPaths(ExternalPaths(
                    vec![PathBuf::from("/tmp/main.rs")].into(),
                )),
                ClipboardEntry::String(ClipboardString::new("main.rs".into())),
            ],
        };
        assert_eq!(
            extract_clipboard_images_with(&item, |_| true),
            ClipboardPasteOutcome::PassThroughText
        );
    }

    #[test]
    fn reports_unsupported_image_format() {
        let item = ClipboardItem::new_image(&Image::from_bytes(
            ImageFormat::Svg,
            b"<svg/>".to_vec(),
        ));
        assert_eq!(
            extract_clipboard_images_with(&item, |_| true),
            ClipboardPasteOutcome::UnsupportedImageFormat(ImageFormat::Svg)
        );
    }

    #[test]
    fn passes_through_empty_image_and_plain_text() {
        assert_eq!(
            extract_clipboard_images_with(&ClipboardItem::new_image(&Image::empty()), |_| true),
            ClipboardPasteOutcome::PassThroughText
        );
        assert_eq!(
            extract_clipboard_images_with(&ClipboardItem::new_string("hello".into()), |_| true),
            ClipboardPasteOutcome::PassThroughText
        );
    }

    #[test]
    fn paste_keystroke_matches_platform_shortcut_only() {
        let make_event = |key: &str, modifiers: Modifiers| KeyDownEvent {
            keystroke: Keystroke {
                modifiers,
                key: key.to_string(),
                key_char: None,
            },
            is_held: false,
            prefer_character_input: false,
        };

        #[cfg(target_os = "macos")]
        {
            assert!(is_paste_keystroke(&make_event("v", Modifiers::command())));
            assert!(is_paste_keystroke(&make_event("V", Modifiers::command())));
            assert!(!is_paste_keystroke(&make_event("v", Modifiers::control())));
            assert!(!is_paste_keystroke(&make_event("c", Modifiers::command())));
            assert!(!is_paste_keystroke(&make_event(
                "v",
                Modifiers {
                    platform: true,
                    shift: true,
                    ..Modifiers::none()
                }
            )));
        }
        #[cfg(not(target_os = "macos"))]
        {
            assert!(is_paste_keystroke(&make_event("v", Modifiers::control())));
            assert!(!is_paste_keystroke(&make_event("v", Modifiers::command())));
        }
    }

    #[test]
    fn generates_readable_pasted_image_names() {
        assert_eq!(next_pasted_image_name(1, "png"), "pasted-image-1.png");
        assert_eq!(next_pasted_image_name(2, ".jpg"), "pasted-image-2.jpg");
        assert_eq!(next_pasted_image_name(3, ""), "pasted-image-3.png");
    }

    #[test]
    fn file_basename_matching_allows_empty_or_exact_filename() {
        let p = Path::new("/Users/me/Desktop/shot.png");
        assert!(text_matches_file_basename(None, p));
        assert!(text_matches_file_basename(Some("  "), p));
        assert!(text_matches_file_basename(Some("shot.png"), p));
        assert!(text_matches_file_basename(Some("/Users/me/Desktop/shot.png"), p));
        assert!(!text_matches_file_basename(Some("some copied paragraph"), p));
    }
}
