use anyhow::{Context, Result};
use pulldown_cmark::{Event, HeadingLevel, Parser as MdParser, Tag, TagEnd};
use quick_xml::events::Event as XmlEvent;
use quick_xml::Reader as XmlReader;
use scraper::{Html, Selector};
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;
use zip::ZipArchive;

#[derive(Debug, Clone)]
pub struct DocumentSegment {
    pub index: usize,
    pub file_name: String,
    pub title: String,
    pub text: String,
    pub selected: bool,
}

/// Parse a document into logical segments (chapters for EPUB, pages for PDF,
/// headings/chunks for MD/DOCX/TXT), respecting `max_chars` per segment.
pub fn parse_document(path: &Path, max_chars: usize) -> Result<Vec<DocumentSegment>> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_lowercase())
        .unwrap_or_default();

    let raw_segments = match ext.as_str() {
        "epub" => parse_epub(path)?,
        "pdf" => parse_pdf(path)?,
        "md" | "markdown" => parse_markdown(path)?,
        "docx" => parse_docx(path)?,
        "txt" => parse_txt(path)?,
        other => anyhow::bail!("Unsupported file extension: .{other}"),
    };

    // Keep 1 segment per logical chapter/page/section in the UI.
    // Chunking for TTS max_chars happens during synthesis.
    let _ = max_chars;
    let mut final_segments = Vec::new();
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("Document")
        .to_string();

    for (idx, (title, text)) in raw_segments.into_iter().enumerate() {
        let cleaned = strip_control_chars(&text);
        let trimmed = cleaned.trim();
        if trimmed.is_empty() {
            continue;
        }
        final_segments.push(DocumentSegment {
            index: idx + 1,
            file_name: file_name.clone(),
            title: strip_control_chars(&title),
            text: trimmed.to_string(),
            selected: true,
        });
    }

    Ok(final_segments)
}

/// Confirmed structured metadata extracted from a document.
#[derive(Debug, Clone, Default)]
pub struct BookMetadata {
    pub title: Option<String>,
    pub volume: Option<String>,
}

/// Extract confirmed title and volume metadata from EPUB OPF or DOCX `docProps/core.xml`.
pub fn extract_book_metadata(path: &Path) -> BookMetadata {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_lowercase())
        .unwrap_or_default();

    match ext.as_str() {
        "epub" => extract_epub_metadata(path).unwrap_or_default(),
        "docx" => BookMetadata {
            title: extract_docx_title(path),
            volume: None,
        },
        _ => BookMetadata::default(),
    }
}

fn extract_epub_metadata(path: &Path) -> Option<BookMetadata> {
    let doc = epub::doc::EpubDoc::new(path).ok()?;
    let title = doc
        .mdata("title")
        .map(|m| m.value.trim().to_string())
        .filter(|s| !s.is_empty());

    let volume = doc
        .mdata("calibre:series_index")
        .or_else(|| doc.mdata("group-position"))
        .map(|m| m.value.trim().to_string())
        .filter(|s| !s.is_empty());

    Some(BookMetadata { title, volume })
}

fn extract_docx_title(path: &Path) -> Option<String> {
    let file = std::fs::File::open(path).ok()?;
    let mut archive = zip::ZipArchive::new(file).ok()?;
    let mut core_xml = archive.by_name("docProps/core.xml").ok()?;
    let mut xml = String::new();
    std::io::Read::read_to_string(&mut core_xml, &mut xml).ok()?;

    let mut reader = quick_xml::Reader::from_str(&xml);
    let mut in_title = false;
    loop {
        match reader.read_event() {
            Ok(quick_xml::events::Event::Start(e)) => {
                in_title = e.name().as_ref().ends_with(b":title") || e.name().as_ref() == b"title";
            }
            Ok(quick_xml::events::Event::Text(t)) if in_title => {
                let val = t.unescape().ok()?.trim().to_string();
                if !val.is_empty() {
                    return Some(val);
                }
            }
            Ok(quick_xml::events::Event::End(_)) => in_title = false,
            Ok(quick_xml::events::Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    None
}

/// Extract cover image bytes from an EPUB if available.
pub fn extract_epub_cover(path: &Path) -> Option<Vec<u8>> {
    let ext = path.extension()?.to_str()?.to_lowercase();
    if ext != "epub" {
        return None;
    }
    let mut doc = epub::doc::EpubDoc::new(path).ok()?;
    doc.get_cover().map(|(bytes, _mime)| bytes)
}

fn collect_toc_labels(navs: &[epub::doc::NavPoint], map: &mut std::collections::HashMap<String, String>) {
    for nav in navs {
        let key = nav
            .content
            .to_string_lossy()
            .split('#')
            .next()
            .unwrap_or("")
            .replace('\\', "/");
        if !key.is_empty() && !nav.label.trim().is_empty() {
            map.entry(key).or_insert_with(|| nav.label.trim().to_string());
        }
        collect_toc_labels(&nav.children, map);
    }
}

fn parse_epub(path: &Path) -> Result<Vec<(String, String)>> {
    let mut doc = epub::doc::EpubDoc::new(path).context("Failed to open EPUB")?;
    let mut toc_map = std::collections::HashMap::new();
    collect_toc_labels(&doc.toc, &mut toc_map);

    let mut segments = Vec::new();
    let num_chapters = doc.get_num_chapters();

    for i in 0..num_chapters {
        doc.set_current_chapter(i);
        let cur_path = doc
            .get_current_path()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();

        if let Some((content, _mime)) = doc.get_current_str() {
            let html = Html::parse_document(&content);
            let title = toc_map
                .get(&cur_path)
                .cloned()
                .or_else(|| {
                    let fname = cur_path.rsplit('/').next().unwrap_or(&cur_path);
                    toc_map
                        .iter()
                        .find(|(k, _)| k.rsplit('/').next() == Some(fname))
                        .map(|(_, v)| v.clone())
                })
                .or_else(|| extract_html_title(&html))
                .unwrap_or_else(|| format!("Chapter {}", i + 1));

            let text = extract_html_text(&html);
            if !text.trim().is_empty() {
                segments.push((title, text));
            }
        }
    }
    Ok(segments)
}

fn extract_html_title(html: &Html) -> Option<String> {
    for tag in ["h1", "h2", "h3"] {
        if let Ok(sel) = Selector::parse(tag) {
            if let Some(el) = html.select(&sel).next() {
                let t = el.text().collect::<Vec<_>>().join(" ").trim().to_string();
                if !t.is_empty() {
                    return Some(t);
                }
            }
        }
    }
    None
}

fn collect_element_text(el: scraper::ElementRef<'_>, out: &mut String) {
    use scraper::Node;
    for child in el.children() {
        match child.value() {
            Node::Text(t) => out.push_str(t),
            Node::Element(e) => {
                if e.name().eq_ignore_ascii_case("br") {
                    out.push(' ');
                } else if let Some(child_el) = scraper::ElementRef::wrap(child) {
                    collect_element_text(child_el, out);
                }
            }
            _ => {}
        }
    }
}

fn extract_html_text(html: &Html) -> String {
    // Extract leaf block-level paragraphs so inline tags (e.g. <em>, <i>, <span>)
    // do not get split mid-word, <br> becomes a space, and nested wrappers don't duplicate text.
    if let Ok(block_sel) = Selector::parse("p, h1, h2, h3, h4, h5, h6, li, blockquote") {
        let blocks: Vec<String> = html
            .select(&block_sel)
            .filter(|el| el.select(&block_sel).next().is_none())
            .map(|el| {
                let mut raw = String::new();
                collect_element_text(el, &mut raw);
                normalize_whitespace(&raw)
            })
            .filter(|s| !s.is_empty())
            .collect();
        if !blocks.is_empty() {
            return blocks.join("\n\n");
        }
    }

    let body_sel = Selector::parse("body").ok();
    let root = body_sel
        .as_ref()
        .and_then(|sel| html.select(sel).next())
        .map(|el| {
            let mut raw = String::new();
            collect_element_text(el, &mut raw);
            raw
        })
        .unwrap_or_else(|| html.root_element().text().collect::<String>());

    normalize_whitespace(&root)
}

fn parse_pdf(path: &Path) -> Result<Vec<(String, String)>> {
    let bytes = fs::read(path).context("Failed to read PDF file")?;
    let pages = pdf_extract::extract_text_from_mem_by_pages(&bytes)
        .context("Failed to extract text from PDF")?;

    let mut segments = Vec::new();
    for (i, page_text) in pages.into_iter().enumerate() {
        let cleaned = normalize_whitespace(&page_text);
        if !cleaned.is_empty() {
            segments.push((format!("Page {}", i + 1), cleaned));
        }
    }
    Ok(segments)
}

fn parse_markdown(path: &Path) -> Result<Vec<(String, String)>> {
    let raw = read_text_with_encoding(path)?;
    let parser = MdParser::new(&raw);

    let mut segments: Vec<(String, String)> = Vec::new();
    let mut current_title = "Introduction".to_string();
    let mut current_text = String::new();
    let mut in_heading = false;
    let mut heading_buf = String::new();

    for event in parser {
        match event {
            Event::Start(Tag::Heading { level, .. })
                if matches!(level, HeadingLevel::H1 | HeadingLevel::H2) =>
            {
                if !current_text.trim().is_empty() {
                    segments.push((current_title.clone(), current_text.trim().to_string()));
                    current_text.clear();
                }
                in_heading = true;
                heading_buf.clear();
            }
            Event::End(TagEnd::Heading(_)) if in_heading => {
                in_heading = false;
                let h = heading_buf.trim().to_string();
                if !h.is_empty() {
                    current_title = h;
                }
            }
            Event::Text(t) | Event::Code(t) => {
                if in_heading {
                    heading_buf.push_str(&t);
                } else {
                    current_text.push_str(&t);
                }
            }
            Event::SoftBreak | Event::HardBreak => {
                if !in_heading {
                    current_text.push('\n');
                }
            }
            Event::End(TagEnd::Paragraph) => {
                if !in_heading {
                    current_text.push_str("\n\n");
                }
            }
            _ => {}
        }
    }

    if !current_text.trim().is_empty() {
        segments.push((current_title, current_text.trim().to_string()));
    }
    Ok(segments)
}

fn parse_docx(path: &Path) -> Result<Vec<(String, String)>> {
    let file = File::open(path).context("Failed to open DOCX")?;
    let mut archive = ZipArchive::new(file).context("Invalid DOCX zip archive")?;
    let mut doc_xml = archive
        .by_name("word/document.xml")
        .context("Missing word/document.xml in DOCX")?;

    let mut xml_content = String::new();
    doc_xml.read_to_string(&mut xml_content)?;

    let mut reader = XmlReader::from_str(&xml_content);
    reader.config_mut().trim_text(true);

    let mut segments: Vec<(String, String)> = Vec::new();
    let mut current_title = "Document".to_string();
    let mut current_paras: Vec<String> = Vec::new();
    let mut current_para = String::new();
    let mut is_heading = false;
    let mut buf = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(XmlEvent::Start(e)) | Ok(XmlEvent::Empty(e)) if e.name().as_ref() == b"w:pStyle" => {
                for attr in e.attributes().flatten() {
                    if attr.key.as_ref() == b"w:val" {
                        if let Ok(val) = attr.unescape_value() {
                            let lower = val.to_lowercase();
                            if lower.starts_with("heading1") || lower.starts_with("heading2") || lower == "title" {
                                is_heading = true;
                            }
                        }
                    }
                }
            }
            Ok(XmlEvent::Empty(e)) if e.name().as_ref() == b"w:br" => {
                current_para.push(' ');
            }
            Ok(XmlEvent::Text(e)) => {
                if let Ok(t) = e.unescape() {
                    current_para.push_str(&t);
                }
            }
            Ok(XmlEvent::End(e)) if e.name().as_ref() == b"w:p" => {
                let p = current_para.trim().to_string();
                if !p.is_empty() {
                    if is_heading {
                        if !current_paras.is_empty() {
                            segments.push((current_title.clone(), current_paras.join("\n\n")));
                            current_paras.clear();
                        }
                        current_title = p;
                    } else {
                        current_paras.push(p);
                    }
                }
                current_para.clear();
                is_heading = false;
            }
            Ok(XmlEvent::Eof) => break,
            Err(e) => anyhow::bail!("DOCX XML parse error: {e}"),
            _ => {}
        }
        buf.clear();
    }

    if !current_paras.is_empty() {
        segments.push((current_title, current_paras.join("\n\n")));
    }
    Ok(segments)
}

fn parse_txt(path: &Path) -> Result<Vec<(String, String)>> {
    let text = read_text_with_encoding(path)?;
    let title = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Text")
        .to_string();
    Ok(vec![(title, text)])
}

fn read_text_with_encoding(path: &Path) -> Result<String> {
    let bytes = fs::read(path).context("Failed to read file")?;
    if let Some((enc, bom_len)) = encoding_rs::Encoding::for_bom(&bytes) {
        let (cow, _, _) = enc.decode(&bytes[bom_len..]);
        return Ok(cow.into_owned());
    }
    let (cow, _, _) = encoding_rs::UTF_8.decode(&bytes);
    Ok(cow.into_owned())
}

fn strip_control_chars(input: &str) -> String {
    input
        .chars()
        .filter(|&c| {
            c == '\n'
                || c == '\r'
                || c == '\t'
                || (!c.is_control() && c != '\u{FFFD}' && c != '\u{FEFF}')
        })
        .collect()
}

fn normalize_whitespace(input: &str) -> String {
    strip_control_chars(input)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Split `text` into chunks of at most `max_chars` characters, preferring sentence
/// or word boundaries.
pub fn chunk_text(text: &str, max_chars: usize) -> Vec<String> {
    if max_chars == 0 || text.chars().count() <= max_chars {
        return vec![text.to_string()];
    }

    let mut chunks = Vec::new();
    let mut remaining = text.trim();

    while !remaining.is_empty() {
        if remaining.chars().count() <= max_chars {
            chunks.push(remaining.to_string());
            break;
        }

        // Find byte index corresponding to `max_chars`
        let end_byte = remaining
            .char_indices()
            .nth(max_chars)
            .map(|(idx, _)| idx)
            .unwrap_or(remaining.len());

        let slice = &remaining[..end_byte];

        // Prefer splitting at sentence end (including closing quotes for dialogue), then newline, then space
        let split_at = [
            ".\u{201d} ", ".\" ", "!\u{201d} ", "!\" ", "?\u{201d} ", "?\" ", ". ", "! ", "? ",
        ]
        .into_iter()
        .filter_map(|pat| slice.rfind(pat).map(|i| i + pat.len() - 1))
        .max()
        .or_else(|| slice.rfind('\n'))
        .or_else(|| slice.rfind(' '))
        .unwrap_or(end_byte);

        let (chunk, rest) = remaining.split_at(split_at);
        let trimmed = chunk.trim();
        if !trimmed.is_empty() {
            chunks.push(trimmed.to_string());
        }
        remaining = rest.trim_start();
    }

    chunks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_chunk_text_respects_limit() {
        let text = "First sentence here. Second sentence here. Third sentence here.";
        let chunks = chunk_text(text, 25);
        assert!(chunks.len() >= 2);
        for c in &chunks {
            assert!(c.chars().count() <= 25);
        }
    }

    #[test]
    fn test_strip_control_chars_removes_nul() {
        let dirty = "Hello\x00 world\x07!\u{FFFD}";
        assert_eq!(normalize_whitespace(dirty), "Hello world!");
    }

    #[test]
    fn test_extract_html_text_no_nested_duplication() {
        let html = Html::parse_document(
            "<html><body><blockquote><p><i>H</i>ello<br/>world.</p></blockquote><p>Next line.</p></body></html>",
        );
        let text = extract_html_text(&html);
        assert_eq!(text, "Hello world.\n\nNext line.");
    }

    #[test]
    #[ignore]
    fn test_real_light_novels() {
        let paths = [
            r"D:\Books\EBooks\LightNovels\[Arbatel] The Eminence in Shadow, Vol. 7.epub",
        ];
        for p in paths {
            println!("=== {} ===", p);
            match parse_document(Path::new(p), 4000) {
                Ok(segs) => {
                    println!("Total segments: {}", segs.len());
                    for s in segs.iter().take(15) {
                        let preview: String = s.text.chars().take(90).collect();
                        println!("  [{:02}] {} ({} chars) -> {:?}", s.index, s.title, s.text.chars().count(), preview);
                    }
                }
                Err(e) => println!("ERROR: {e}"),
            }
        }
    }
}
