use base64::Engine;
use calamine::{open_workbook_auto_from_rs, Data, Reader};
use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;
use uuid::Uuid;

pub const MAX_FILE_BYTES: usize = 25 * 1024 * 1024;
pub const MAX_FILES_PER_MESSAGE: usize = 10;
pub const MAX_EXTRACTED_CHARS_PER_FILE: usize = 60_000;
pub const MAX_TURN_INJECT_CHARS: usize = 120_000;
pub const MAX_STORAGE_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const MAX_SUMMARY_CHARS: usize = 220;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AttachmentRef {
    pub id: String,
    pub name: String,
    pub mime_type: String,
    pub kind: String,
    pub size_bytes: u64,
    pub char_count: usize,
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PendingAttachmentInput {
    pub name: String,
    #[serde(default)]
    pub mime_type: String,
    pub data_b64: String,
}

#[derive(Debug, Clone)]
pub struct ProcessedAttachment {
    pub meta: AttachmentRef,
    #[allow(dead_code)]
    pub full_text: String,
}

#[derive(Debug, Clone)]
struct OffRecordEntry {
    session_id: String,
    meta: AttachmentRef,
    full_text: String,
}

static OFFRECORD_ATTACHMENTS: Lazy<Mutex<HashMap<String, OffRecordEntry>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));

pub fn clear_offrecord_attachments() {
    if let Ok(mut g) = OFFRECORD_ATTACHMENTS.lock() {
        g.clear();
    }
}

pub fn attachments_root(data_dir: &Path) -> PathBuf {
    data_dir.join("attachments")
}

pub fn hidden_attachments_root(data_dir: &Path) -> PathBuf {
    crate::privacy::vault_dir(data_dir).join("attachments")
}

pub fn sanitize_filename(raw: &str) -> String {
    let base = raw
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("file")
        .trim();
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ' ') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() {
        "attachment".to_string()
    } else {
        trimmed.chars().take(120).collect()
    }
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{} B", bytes)
    }
}

fn new_attachment_id() -> String {
    let raw = Uuid::new_v4().simple().to_string();
    format!("att_{}", &raw[..12])
}

fn file_extension(name: &str) -> String {
    Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

fn is_text_extension(ext: &str) -> bool {
    matches!(
        ext,
        "txt"
            | "md"
            | "markdown"
            | "csv"
            | "tsv"
            | "json"
            | "jsonl"
            | "log"
            | "xml"
            | "yaml"
            | "yml"
            | "toml"
            | "ini"
            | "cfg"
            | "conf"
            | "env"
            | "html"
            | "htm"
            | "css"
            | "scss"
            | "less"
            | "js"
            | "jsx"
            | "mjs"
            | "cjs"
            | "ts"
            | "tsx"
            | "rs"
            | "py"
            | "go"
            | "java"
            | "kt"
            | "kts"
            | "c"
            | "h"
            | "cpp"
            | "cc"
            | "cxx"
            | "hpp"
            | "cs"
            | "rb"
            | "php"
            | "swift"
            | "sh"
            | "bash"
            | "zsh"
            | "ps1"
            | "bat"
            | "cmd"
            | "sql"
            | "graphql"
            | "proto"
            | "r"
            | "lua"
            | "pl"
            | "ex"
            | "exs"
            | "zig"
            | "nim"
            | "vue"
            | "svelte"
            | "tex"
            | "rtf"
            | "diff"
            | "patch"
            | "dockerfile"
            | "makefile"
            | "gitignore"
            | "editorconfig"
            | "svg"
    )
}

fn is_image_extension(ext: &str) -> bool {
    matches!(ext, "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp")
}

fn is_spreadsheet_extension(ext: &str) -> bool {
    matches!(ext, "xlsx" | "xls" | "xlsb" | "ods")
}

fn looks_like_text(bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return true;
    }
    let sample = &bytes[..bytes.len().min(4096)];
    if sample.contains(&0) {
        return false;
    }
    let printable = sample
        .iter()
        .filter(|&&b| {
            b == b'\n' || b == b'\r' || b == b'\t' || (0x20..=0x7e).contains(&b) || b >= 0x80
        })
        .count();
    printable * 100 >= sample.len() * 90
}

pub fn infer_mime(name: &str, provided: &str) -> String {
    let trimmed = provided.trim();
    if !trimmed.is_empty() && trimmed != "application/octet-stream" {
        return trimmed.to_string();
    }
    match file_extension(name).as_str() {
        "pdf" => "application/pdf",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "xls" => "application/vnd.ms-excel",
        "ods" => "application/vnd.oasis.opendocument.spreadsheet",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "bmp" => "image/bmp",
        "json" => "application/json",
        "csv" => "text/csv",
        "md" | "markdown" => "text/markdown",
        "html" | "htm" => "text/html",
        "xml" => "application/xml",
        ext if is_text_extension(ext) => "text/plain",
        _ => "application/octet-stream",
    }
    .to_string()
}

pub fn decode_xml_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp + 1..];
        if let Some(semi) = rest.find(';') {
            let entity = &rest[..semi];
            let replaced = match entity {
                "amp" => Some("&".to_string()),
                "lt" => Some("<".to_string()),
                "gt" => Some(">".to_string()),
                "quot" => Some("\"".to_string()),
                "apos" => Some("'".to_string()),
                s if s.starts_with("#x") || s.starts_with("#X") => {
                    u32::from_str_radix(&s[2..], 16)
                        .ok()
                        .and_then(char::from_u32)
                        .map(|c| c.to_string())
                }
                s if s.starts_with('#') => s[1..]
                    .parse::<u32>()
                    .ok()
                    .and_then(char::from_u32)
                    .map(|c| c.to_string()),
                _ => None,
            };
            if let Some(r) = replaced {
                out.push_str(&r);
                rest = &rest[semi + 1..];
            } else {
                out.push('&');
            }
        } else {
            out.push('&');
            break;
        }
    }
    out.push_str(rest);
    out
}

fn extract_xml_runs(
    xml: &str,
    para_close_tags: &[&str],
    break_tags: &[&str],
    tab_tags: &[&str],
) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    let mut tag_buf = String::new();
    let mut text_buf = String::new();

    for ch in xml.chars() {
        if in_tag {
            if ch == '>' {
                in_tag = false;
                let tag = tag_buf.trim();
                let tag_name = tag.split_whitespace().next().unwrap_or("");
                let clean = tag_name.trim_end_matches('/');
                if para_close_tags.contains(&clean) {
                    if !out.ends_with('\n') && !out.is_empty() {
                        out.push('\n');
                    }
                } else if break_tags.contains(&clean) {
                    out.push('\n');
                } else if tab_tags.contains(&clean) {
                    out.push('\t');
                }
                tag_buf.clear();
            } else {
                tag_buf.push(ch);
            }
        } else if ch == '<' {
            if !text_buf.is_empty() {
                out.push_str(&decode_xml_entities(&text_buf));
                text_buf.clear();
            }
            in_tag = true;
        } else {
            text_buf.push(ch);
        }
    }
    if !text_buf.is_empty() {
        out.push_str(&decode_xml_entities(&text_buf));
    }
    let mut lines: Vec<&str> = Vec::new();
    let mut blank_run = 0usize;
    for line in out.lines() {
        let trimmed = line.trim_end();
        if trimmed.is_empty() {
            blank_run += 1;
            if blank_run <= 1 && !lines.is_empty() {
                lines.push("");
            }
        } else {
            blank_run = 0;
            lines.push(trimmed);
        }
    }
    lines.join("\n").trim().to_string()
}

pub fn extract_docx_text(bytes: &[u8]) -> Result<String, String> {
    let cursor = Cursor::new(bytes);
    let mut archive =
        zip::ZipArchive::new(cursor).map_err(|e| format!("Invalid DOCX zip: {}", e))?;
    let mut parts: Vec<String> = Vec::new();

    if let Ok(mut doc) = archive.by_name("word/document.xml") {
        let mut xml = String::new();
        doc.read_to_string(&mut xml)
            .map_err(|e| format!("Failed to read word/document.xml: {}", e))?;
        let text = extract_xml_runs(&xml, &["/w:p", "/w:tr"], &["w:br", "w:cr"], &["w:tab"]);
        if !text.is_empty() {
            parts.push(text);
        }
    } else {
        return Err("DOCX missing word/document.xml".to_string());
    }

    Ok(parts.join("\n\n"))
}

pub fn extract_pptx_text(bytes: &[u8]) -> Result<String, String> {
    let cursor = Cursor::new(bytes);
    let mut archive =
        zip::ZipArchive::new(cursor).map_err(|e| format!("Invalid PPTX zip: {}", e))?;
    let mut slide_names: Vec<(usize, String)> = Vec::new();
    for i in 0..archive.len() {
        if let Ok(file) = archive.by_index(i) {
            let name = file.name().to_string();
            if let Some(rest) = name.strip_prefix("ppt/slides/slide") {
                if let Some(num_str) = rest.strip_suffix(".xml") {
                    if let Ok(num) = num_str.parse::<usize>() {
                        slide_names.push((num, name));
                    }
                }
            }
        }
    }
    slide_names.sort_by_key(|(n, _)| *n);
    let mut out: Vec<String> = Vec::new();
    for (num, name) in slide_names {
        if let Ok(mut f) = archive.by_name(&name) {
            let mut xml = String::new();
            if f.read_to_string(&mut xml).is_ok() {
                let text = extract_xml_runs(&xml, &["/a:p"], &["a:br"], &["a:tab"]);
                if !text.is_empty() {
                    out.push(format!("--- Slide {} ---\n{}", num, text));
                }
            }
        }
    }
    if out.is_empty() {
        Ok("[PPTX contained no extractable slide text.]".to_string())
    } else {
        Ok(out.join("\n\n"))
    }
}

fn format_csv_cell(cell: &Data) -> String {
    let raw = match cell {
        Data::Empty => String::new(),
        Data::String(s) => s.clone(),
        Data::Float(f) => {
            if f.fract() == 0.0 && f.abs() < 1e15 {
                format!("{:.0}", f)
            } else {
                format!("{}", f)
            }
        }
        Data::Int(i) => i.to_string(),
        Data::Bool(b) => b.to_string(),
        Data::DateTime(dt) => format!("{}", dt),
        Data::DateTimeIso(s) | Data::DurationIso(s) => s.clone(),
        Data::Error(e) => format!("#{:?}", e),
    };
    if raw.contains(',') || raw.contains('"') || raw.contains('\n') {
        format!("\"{}\"", raw.replace('"', "\"\""))
    } else {
        raw
    }
}

pub fn extract_spreadsheet_text(bytes: &[u8]) -> Result<String, String> {
    let cursor = Cursor::new(bytes);
    let mut workbook = open_workbook_auto_from_rs(cursor)
        .map_err(|e| format!("Failed to open spreadsheet: {}", e))?;
    let sheet_names = workbook.sheet_names().to_vec();
    let mut sections: Vec<String> = Vec::new();
    for sheet in sheet_names {
        if let Ok(range) = workbook.worksheet_range(&sheet) {
            let mut rows_out: Vec<String> = Vec::new();
            for row in range.rows() {
                let cells: Vec<String> = row.iter().map(format_csv_cell).collect();
                if cells.iter().all(|c| c.is_empty()) {
                    continue;
                }
                rows_out.push(cells.join(","));
            }
            if !rows_out.is_empty() {
                sections.push(format!("--- Sheet: {} ---\n{}", sheet, rows_out.join("\n")));
            }
        }
    }
    if sections.is_empty() {
        Ok("[Spreadsheet contained no non-empty cells.]".to_string())
    } else {
        Ok(sections.join("\n\n"))
    }
}

pub fn extract_pdf_text(bytes: &[u8]) -> Result<(String, usize, bool), String> {
    let doc =
        lopdf::Document::load_mem(bytes).map_err(|e| format!("Failed to parse PDF: {}", e))?;
    let pages = doc.get_pages();
    let page_count = pages.len();
    let mut page_nums: Vec<u32> = pages.keys().copied().collect();
    page_nums.sort_unstable();

    let mut sections: Vec<String> = Vec::new();
    let mut any_text = false;
    for p in page_nums {
        if let Ok(text) = doc.extract_text(&[p]) {
            let cleaned = text.trim();
            if !cleaned.is_empty() {
                any_text = true;
                sections.push(format!("--- Page {} ---\n{}", p, cleaned));
            }
        }
    }
    Ok((sections.join("\n\n"), page_count, any_text))
}

fn try_render_pdf_page1_png(bytes: &[u8]) -> Option<Vec<u8>> {
    let tmp_dir = std::env::temp_dir().join(format!("bary_pdf_{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&tmp_dir).ok()?;
    let pdf_path = tmp_dir.join("in.pdf");
    let out_prefix = tmp_dir.join("page");
    if std::fs::write(&pdf_path, bytes).is_err() {
        let _ = std::fs::remove_dir_all(&tmp_dir);
        return None;
    }

    let mut cmd = std::process::Command::new("pdftoppm");
    cmd.args(["-png", "-f", "1", "-l", "1", "-r", "150"])
        .arg(&pdf_path)
        .arg(&out_prefix);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let ok = cmd.output().map(|o| o.status.success()).unwrap_or(false);
    let mut result = None;
    if ok {
        if let Ok(entries) = std::fs::read_dir(&tmp_dir) {
            for e in entries.flatten() {
                let p = e.path();
                if p.extension().and_then(|s| s.to_str()) == Some("png") {
                    if let Ok(png) = std::fs::read(&p) {
                        result = Some(png);
                        break;
                    }
                }
            }
        }
    }
    let _ = std::fs::remove_dir_all(&tmp_dir);
    result
}

pub fn truncate_head_tail(text: &str, max_chars: usize, att_id: &str) -> (String, bool) {
    let total = text.chars().count();
    if total <= max_chars || max_chars < 64 {
        return (text.to_string(), false);
    }
    let head_len = (max_chars * 7) / 10;
    let tail_len = max_chars.saturating_sub(head_len);
    let omitted = total.saturating_sub(head_len + tail_len);
    let head: String = text.chars().take(head_len).collect();
    let tail: String = text
        .chars()
        .skip(total.saturating_sub(tail_len))
        .collect();
    let combined = format!(
        "{}\n\n[truncated {} chars — call read_attachment with id=\"{}\" to read more]\n\n{}",
        head.trim_end(),
        omitted,
        att_id,
        tail.trim_start()
    );
    (combined, true)
}

fn summarize_text_for_meta(text: &str) -> Option<String> {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    if collapsed.chars().count() <= MAX_SUMMARY_CHARS {
        Some(collapsed)
    } else {
        let mut s: String = collapsed.chars().take(MAX_SUMMARY_CHARS - 1).collect();
        s.push('…');
        Some(s)
    }
}

pub async fn extract_attachment_content(
    name: &str,
    mime_type: &str,
    bytes: &[u8],
    llm: Option<&crate::llm::LlmRouter>,
    allow_temp_files: bool,
) -> (String, String) {
    let ext = file_extension(name);
    let mime = infer_mime(name, mime_type);

    if ext == "pdf" || mime == "application/pdf" {
        match extract_pdf_text(bytes) {
            Ok((text, _page_count, true)) => return ("pdf".to_string(), text),
            Ok((_, page_count, false)) => {
                if let Some(router) = llm {
                    if allow_temp_files && router.supports_vision() {
                        if let Some(png) = tokio::task::spawn_blocking({
                            let b = bytes.to_vec();
                            move || try_render_pdf_page1_png(&b)
                        })
                        .await
                        .ok()
                        .flatten()
                        {
                            if let Ok(desc) = router.describe_image(&png, "image/png", name).await {
                                return (
                                    "pdf".to_string(),
                                    format!(
                                        "[PDF ({} page(s)) had no extractable text layer; page 1 analyzed via Vision]\n{}",
                                        page_count, desc
                                    ),
                                );
                            }
                        }
                    }
                }
                return (
                    "pdf".to_string(),
                    format!(
                        "[PDF ({} page(s)) has no extractable text layer (likely scanned or image-only).]",
                        page_count
                    ),
                );
            }
            Err(e) => {
                return (
                    "pdf".to_string(),
                    format!("[Could not extract text from PDF '{}': {}]", name, e),
                );
            }
        }
    }

    if ext == "docx" {
        let text = match extract_docx_text(bytes) {
            Ok(t) if !t.trim().is_empty() => t,
            Ok(_) => "[DOCX contained no extractable text.]".to_string(),
            Err(e) => format!("[Could not extract DOCX '{}': {}]", name, e),
        };
        return ("docx".to_string(), text);
    }

    if ext == "pptx" {
        let text = match extract_pptx_text(bytes) {
            Ok(t) => t,
            Err(e) => format!("[Could not extract PPTX '{}': {}]", name, e),
        };
        return ("pptx".to_string(), text);
    }

    if is_spreadsheet_extension(&ext) {
        let text = match extract_spreadsheet_text(bytes) {
            Ok(t) => t,
            Err(e) => format!("[Could not extract spreadsheet '{}': {}]", name, e),
        };
        return ("spreadsheet".to_string(), text);
    }

    if is_image_extension(&ext) || mime.starts_with("image/") {
        if let Some(router) = llm {
            if router.supports_vision() {
                if let Ok(desc) = router.describe_image(bytes, &mime, name).await {
                    return ("image".to_string(), format!("[Image analysis]\n{}", desc));
                }
            }
        }
        return (
            "image".to_string(),
            format!(
                "[Image attached: {} ({}, {}). Enable a vision-capable model in Settings to analyze image contents.]",
                name,
                mime,
                format_bytes(bytes.len() as u64)
            ),
        );
    }

    if is_text_extension(&ext)
        || mime.starts_with("text/")
        || mime == "application/json"
        || mime == "application/xml"
        || mime == "application/javascript"
        || looks_like_text(bytes)
    {
        let text = String::from_utf8_lossy(bytes).into_owned();
        return ("text".to_string(), text);
    }

    (
        "binary".to_string(),
        format!(
            "[Binary file attached: {} ({}, {}). Direct text extraction is not supported for this file type.]",
            name,
            mime,
            format_bytes(bytes.len() as u64)
        ),
    )
}

pub async fn process_and_store_attachments(
    data_dir: &Path,
    session_id: &str,
    privacy: crate::sessions::ChatPrivacy,
    inputs: &[PendingAttachmentInput],
    llm: Option<&crate::llm::LlmRouter>,
) -> Result<(Vec<ProcessedAttachment>, u64), String> {
    if inputs.len() > MAX_FILES_PER_MESSAGE {
        return Err(format!(
            "Too many files attached (max {} files per message).",
            MAX_FILES_PER_MESSAGE
        ));
    }
    let safe_sid = crate::sessions::sanitize_id(session_id);
    if privacy == crate::sessions::ChatPrivacy::Hidden && !crate::privacy::is_unlocked() {
        return Err("Hidden chats are locked. Unlock them before attaching files.".to_string());
    }

    let mut out = Vec::with_capacity(inputs.len());
    let mut total_bytes: u64 = 0;

    for inp in inputs {
        let name = sanitize_filename(&inp.name);
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(inp.data_b64.trim())
            .map_err(|_| format!("Invalid file encoding for '{}'.", name))?;
        if bytes.len() > MAX_FILE_BYTES {
            return Err(format!(
                "File '{}' exceeds the {} limit.",
                name,
                format_bytes(MAX_FILE_BYTES as u64)
            ));
        }
        total_bytes = total_bytes.saturating_add(bytes.len() as u64);
        let mime = infer_mime(&name, &inp.mime_type);
        let allow_temp = privacy != crate::sessions::ChatPrivacy::OffRecord;
        let (kind, full_text) =
            extract_attachment_content(&name, &mime, &bytes, llm, allow_temp).await;
        let id = new_attachment_id();
        let char_count = full_text.chars().count();
        let truncated = char_count > MAX_EXTRACTED_CHARS_PER_FILE;
        let summary = summarize_text_for_meta(&full_text);
        let meta = AttachmentRef {
            id: id.clone(),
            name: name.clone(),
            mime_type: mime,
            kind,
            size_bytes: bytes.len() as u64,
            char_count,
            truncated,
            summary,
        };

        store_attachment(data_dir, &safe_sid, privacy, &meta, &bytes, &full_text)?;
        out.push(ProcessedAttachment { meta, full_text });
    }

    if privacy != crate::sessions::ChatPrivacy::OffRecord {
        let _ = enforce_lru_cap(
            &[attachments_root(data_dir), hidden_attachments_root(data_dir)],
            MAX_STORAGE_BYTES,
        );
    }

    Ok((out, total_bytes))
}

fn store_attachment(
    data_dir: &Path,
    safe_sid: &str,
    privacy: crate::sessions::ChatPrivacy,
    meta: &AttachmentRef,
    raw_bytes: &[u8],
    full_text: &str,
) -> Result<(), String> {
    match privacy {
        crate::sessions::ChatPrivacy::OffRecord => {
            let mut g = OFFRECORD_ATTACHMENTS
                .lock()
                .map_err(|_| "Off-record attachment store poisoned".to_string())?;
            g.insert(
                meta.id.clone(),
                OffRecordEntry {
                    session_id: safe_sid.to_string(),
                    meta: meta.clone(),
                    full_text: full_text.to_string(),
                },
            );
            Ok(())
        }
        crate::sessions::ChatPrivacy::Hidden => {
            let dir = hidden_attachments_root(data_dir).join(safe_sid);
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            crate::privacy::write_encrypted(&dir.join(format!("{}.bin.enc", meta.id)), raw_bytes)?;
            crate::privacy::write_encrypted(
                &dir.join(format!("{}.txt.enc", meta.id)),
                full_text.as_bytes(),
            )?;
            let meta_bytes = serde_json::to_vec(meta).map_err(|e| e.to_string())?;
            crate::privacy::write_encrypted(
                &dir.join(format!("{}.meta.enc", meta.id)),
                &meta_bytes,
            )?;
            Ok(())
        }
        crate::sessions::ChatPrivacy::Normal => {
            let dir = attachments_root(data_dir).join(safe_sid);
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            let safe_file = format!("{}_{}", meta.id, sanitize_filename(&meta.name));
            std::fs::write(dir.join(safe_file), raw_bytes).map_err(|e| e.to_string())?;
            std::fs::write(dir.join(format!("{}.txt", meta.id)), full_text.as_bytes())
                .map_err(|e| e.to_string())?;
            let meta_json = serde_json::to_vec_pretty(meta).map_err(|e| e.to_string())?;
            std::fs::write(dir.join(format!("{}.meta.json", meta.id)), meta_json)
                .map_err(|e| e.to_string())?;
            Ok(())
        }
    }
}

pub fn load_attachment_text(
    data_dir: &Path,
    session_id: &str,
    privacy: crate::sessions::ChatPrivacy,
    att_id: &str,
) -> Option<String> {
    let safe_sid = crate::sessions::sanitize_id(session_id);
    let safe_att = crate::sessions::sanitize_id(att_id);
    match privacy {
        crate::sessions::ChatPrivacy::OffRecord => {
            let g = OFFRECORD_ATTACHMENTS.lock().ok()?;
            let entry = g.get(&safe_att)?;
            if entry.session_id == safe_sid {
                Some(entry.full_text.clone())
            } else {
                None
            }
        }
        crate::sessions::ChatPrivacy::Hidden => {
            if !crate::privacy::is_unlocked() {
                return None;
            }
            let path = hidden_attachments_root(data_dir)
                .join(&safe_sid)
                .join(format!("{}.txt.enc", safe_att));
            let bytes = crate::privacy::read_encrypted(&path).ok()??;
            Some(String::from_utf8_lossy(&bytes).into_owned())
        }
        crate::sessions::ChatPrivacy::Normal => {
            let path = attachments_root(data_dir)
                .join(&safe_sid)
                .join(format!("{}.txt", safe_att));
            std::fs::read_to_string(path).ok()
        }
    }
}

pub fn format_attachment_block(meta: &AttachmentRef, body: &str) -> String {
    format!(
        "<attachment id=\"{}\" name=\"{}\" type=\"{}\" mime=\"{}\" size=\"{}\">\n{}\n</attachment>",
        meta.id,
        meta.name.replace('"', "'"),
        meta.kind,
        meta.mime_type.replace('"', "'"),
        format_bytes(meta.size_bytes),
        body
    )
}

pub fn build_message_attachment_blocks(
    data_dir: &Path,
    session_id: &str,
    privacy: crate::sessions::ChatPrivacy,
    attachments: &[AttachmentRef],
    turn_char_budget: usize,
) -> String {
    if attachments.is_empty() {
        return String::new();
    }
    let total_budget = turn_char_budget.clamp(1_024, MAX_TURN_INJECT_CHARS);
    let per_file_cap =
        (total_budget / attachments.len().max(1)).clamp(512, MAX_EXTRACTED_CHARS_PER_FILE);

    let mut blocks = Vec::with_capacity(attachments.len());
    let mut remaining = total_budget;
    for meta in attachments {
        let cap = per_file_cap.min(remaining).max(256);
        let raw = load_attachment_text(data_dir, session_id, privacy, &meta.id)
            .unwrap_or_else(|| {
                meta.summary
                    .clone()
                    .unwrap_or_else(|| "[Attachment content unavailable]".to_string())
            });
        let (body, _) = truncate_head_tail(&raw, cap, &meta.id);
        let used = body.chars().count();
        remaining = remaining.saturating_sub(used);
        blocks.push(format_attachment_block(meta, &body));
    }
    blocks.join("\n\n")
}

pub fn compact_attachment_note(attachments: &[AttachmentRef]) -> String {
    if attachments.is_empty() {
        return String::new();
    }
    let items: Vec<String> = attachments
        .iter()
        .map(|a| {
            let mut s = format!(
                "{} ({}, {}, id={})",
                a.name,
                a.kind,
                format_bytes(a.size_bytes),
                a.id
            );
            if let Some(sum) = &a.summary {
                let short: String = sum.chars().take(100).collect();
                s.push_str(&format!(": {}", short));
            }
            s
        })
        .collect();
    format!("[Attached: {}]", items.join("; "))
}

pub fn read_attachment_tool(
    data_dir: &Path,
    session_id: &str,
    privacy: crate::sessions::ChatPrivacy,
    id_or_name: &str,
    offset: usize,
    limit: usize,
    page: Option<u32>,
) -> Result<String, String> {
    let query = id_or_name.trim();
    if query.is_empty() {
        return Err("Missing 'id' or 'name' for read_attachment.".to_string());
    }
    let safe_sid = crate::sessions::sanitize_id(session_id);
    let (att_id, att_name, full_text) =
        resolve_session_attachment(data_dir, &safe_sid, privacy, query)?;

    if let Some(p) = page {
        let marker = format!("--- Page {} ---", p);
        if let Some(start) = full_text.find(&marker) {
            let after = &full_text[start..];
            let next_pos = after[marker.len()..]
                .find("\n--- Page ")
                .map(|i| marker.len() + i)
                .unwrap_or(after.len());
            let slice = after[..next_pos].trim();
            let capped: String = slice.chars().take(24_000).collect();
            return Ok(format!(
                "Attachment '{}' ({}) — Page {}:\n{}",
                att_name, att_id, p, capped
            ));
        } else {
            return Err(format!(
                "Page {} not found in attachment '{}' ({}).",
                p, att_name, att_id
            ));
        }
    }

    let lines: Vec<&str> = full_text.lines().collect();
    let total_lines = lines.len();
    let start_idx = offset.saturating_sub(1).min(total_lines);
    let take = limit.clamp(1, 500);
    let end_idx = (start_idx + take).min(total_lines);
    let body = lines[start_idx..end_idx].join("\n");
    let capped: String = body.chars().take(24_000).collect();
    Ok(format!(
        "Attachment '{}' ({}) — lines {}-{} of {} ({} total chars):\n{}",
        att_name,
        att_id,
        if total_lines == 0 { 0 } else { start_idx + 1 },
        end_idx,
        total_lines,
        full_text.chars().count(),
        capped
    ))
}

fn resolve_session_attachment(
    data_dir: &Path,
    safe_sid: &str,
    privacy: crate::sessions::ChatPrivacy,
    query: &str,
) -> Result<(String, String, String), String> {
    let q_lower = query.to_ascii_lowercase();
    match privacy {
        crate::sessions::ChatPrivacy::OffRecord => {
            let g = OFFRECORD_ATTACHMENTS
                .lock()
                .map_err(|_| "Off-record store unavailable".to_string())?;
            for entry in g.values() {
                if entry.session_id == safe_sid
                    && (entry.meta.id == query
                        || entry.meta.name.to_ascii_lowercase() == q_lower
                        || entry.meta.name.to_ascii_lowercase().contains(&q_lower))
                {
                    return Ok((
                        entry.meta.id.clone(),
                        entry.meta.name.clone(),
                        entry.full_text.clone(),
                    ));
                }
            }
            Err(format!(
                "Attachment '{}' not found in this off-the-record chat.",
                query
            ))
        }
        crate::sessions::ChatPrivacy::Hidden => {
            if !crate::privacy::is_unlocked() {
                return Err("Hidden chats are locked.".to_string());
            }
            let dir = hidden_attachments_root(data_dir).join(safe_sid);
            if !dir.exists() {
                return Err(format!("Attachment '{}' not found in this chat.", query));
            }
            for entry in std::fs::read_dir(&dir).map_err(|e| e.to_string())?.flatten() {
                let fname = entry.file_name().to_string_lossy().to_string();
                if !fname.ends_with(".meta.enc") {
                    continue;
                }
                if let Ok(Some(bytes)) = crate::privacy::read_encrypted(&entry.path()) {
                    if let Ok(meta) = serde_json::from_slice::<AttachmentRef>(&bytes) {
                        if meta.id == query
                            || meta.name.to_ascii_lowercase() == q_lower
                            || meta.name.to_ascii_lowercase().contains(&q_lower)
                        {
                            let txt_path = dir.join(format!("{}.txt.enc", meta.id));
                            let txt_bytes = crate::privacy::read_encrypted(&txt_path)?
                                .ok_or_else(|| "Attachment text missing.".to_string())?;
                            return Ok((
                                meta.id,
                                meta.name,
                                String::from_utf8_lossy(&txt_bytes).into_owned(),
                            ));
                        }
                    }
                }
            }
            Err(format!("Attachment '{}' not found in this chat.", query))
        }
        crate::sessions::ChatPrivacy::Normal => {
            let dir = attachments_root(data_dir).join(safe_sid);
            if !dir.exists() {
                return Err(format!("Attachment '{}' not found in this chat.", query));
            }
            for entry in std::fs::read_dir(&dir).map_err(|e| e.to_string())?.flatten() {
                let fname = entry.file_name().to_string_lossy().to_string();
                if !fname.ends_with(".meta.json") {
                    continue;
                }
                if let Ok(raw) = std::fs::read(entry.path()) {
                    if let Ok(meta) = serde_json::from_slice::<AttachmentRef>(&raw) {
                        if meta.id == query
                            || meta.name.to_ascii_lowercase() == q_lower
                            || meta.name.to_ascii_lowercase().contains(&q_lower)
                        {
                            let txt_path = dir.join(format!("{}.txt", meta.id));
                            let txt = std::fs::read_to_string(&txt_path)
                                .map_err(|e| format!("Failed to read attachment text: {}", e))?;
                            return Ok((meta.id, meta.name, txt));
                        }
                    }
                }
            }
            Err(format!("Attachment '{}' not found in this chat.", query))
        }
    }
}

pub fn enforce_lru_cap(roots: &[PathBuf], max_bytes: u64) -> Result<usize, String> {
    struct Group {
        files: Vec<PathBuf>,
        bytes: u64,
        mtime: SystemTime,
    }

    let mut groups: HashMap<String, Group> = HashMap::new();
    let mut total_bytes: u64 = 0;

    for root in roots {
        if !root.exists() {
            continue;
        }
        let Ok(sessions) = std::fs::read_dir(root) else {
            continue;
        };
        for sess_entry in sessions.flatten() {
            let sess_path = sess_entry.path();
            if !sess_path.is_dir() {
                continue;
            }
            let Ok(files) = std::fs::read_dir(&sess_path) else {
                continue;
            };
            for file_entry in files.flatten() {
                let path = file_entry.path();
                if !path.is_file() {
                    continue;
                }
                let Ok(meta) = file_entry.metadata() else {
                    continue;
                };
                let len = meta.len();
                let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                total_bytes = total_bytes.saturating_add(len);

                let fname = file_entry.file_name().to_string_lossy().to_string();
                let prefix = fname
                    .split('.')
                    .next()
                    .unwrap_or(&fname)
                    .split('_')
                    .take(2)
                    .collect::<Vec<_>>()
                    .join("_");
                let key = format!("{}::{}", sess_path.display(), prefix);
                let g = groups.entry(key).or_insert_with(|| Group {
                    files: Vec::new(),
                    bytes: 0,
                    mtime,
                });
                g.files.push(path);
                g.bytes = g.bytes.saturating_add(len);
                if mtime > g.mtime {
                    g.mtime = mtime;
                }
            }
        }
    }

    if total_bytes <= max_bytes {
        return Ok(0);
    }

    let mut list: Vec<Group> = groups.into_values().collect();
    list.sort_by_key(|g| g.mtime);

    let mut evicted = 0usize;
    for g in list {
        if total_bytes <= max_bytes {
            break;
        }
        for f in &g.files {
            let _ = std::fs::remove_file(f);
        }
        total_bytes = total_bytes.saturating_sub(g.bytes);
        evicted += 1;
    }

    for root in roots {
        if let Ok(sessions) = std::fs::read_dir(root) {
            for sess_entry in sessions.flatten() {
                let p = sess_entry.path();
                if p.is_dir() {
                    if let Ok(mut it) = std::fs::read_dir(&p) {
                        if it.next().is_none() {
                            let _ = std::fs::remove_dir(&p);
                        }
                    }
                }
            }
        }
    }

    Ok(evicted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "bary_att_test_{}_{}",
            name,
            Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn build_minimal_pdf(text: &str) -> Vec<u8> {
        use lopdf::{dictionary, Document, Object, Stream};
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let font_id = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
        });
        let resources_id = doc.add_object(dictionary! {
            "Font" => dictionary! { "F1" => font_id },
        });
        let content_str = format!("BT /F1 12 Tf 72 720 Td ({}) Tj ET", text);
        let content_id = doc.add_object(Stream::new(dictionary! {}, content_str.into_bytes()));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "Contents" => content_id,
            "Resources" => resources_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        });
        let pages = dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page_id.into()],
            "Count" => 1,
        };
        doc.objects.insert(pages_id, Object::Dictionary(pages));
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        doc.trailer.set("Root", catalog_id);
        let mut buf = Vec::new();
        doc.save_to(&mut buf).unwrap();
        buf
    }

    fn build_minimal_docx(paragraph: &str) -> Vec<u8> {
        let mut buf = Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut buf);
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            zip.start_file("word/document.xml", opts).unwrap();
            let xml = format!(
                r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>{}</w:t></w:r></w:p></w:body></w:document>"#,
                paragraph
            );
            zip.write_all(xml.as_bytes()).unwrap();
            zip.finish().unwrap();
        }
        buf.into_inner()
    }

    fn build_minimal_xlsx() -> Vec<u8> {
        let mut buf = Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut buf);
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            zip.start_file("[Content_Types].xml", opts).unwrap();
            zip.write_all(br#"<?xml version="1.0" encoding="UTF-8"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>
  <Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>
</Types>"#).unwrap();

            zip.start_file("_rels/.rels", opts).unwrap();
            zip.write_all(br#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/>
</Relationships>"#).unwrap();

            zip.start_file("xl/workbook.xml", opts).unwrap();
            zip.write_all(br#"<?xml version="1.0" encoding="UTF-8"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <sheets><sheet name="Budget" sheetId="1" r:id="rId1"/></sheets>
</workbook>"#).unwrap();

            zip.start_file("xl/_rels/workbook.xml.rels", opts).unwrap();
            zip.write_all(br#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/>
</Relationships>"#).unwrap();

            zip.start_file("xl/worksheets/sheet1.xml", opts).unwrap();
            zip.write_all(br#"<?xml version="1.0" encoding="UTF-8"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <sheetData>
    <row r="1">
      <c r="A1" t="inlineStr"><is><t>Item</t></is></c>
      <c r="B1" t="inlineStr"><is><t>Cost</t></is></c>
    </row>
    <row r="2">
      <c r="A2" t="inlineStr"><is><t>Widget</t></is></c>
      <c r="B2"><v>42</v></c>
    </row>
  </sheetData>
</worksheet>"#).unwrap();

            zip.finish().unwrap();
        }
        buf.into_inner()
    }

    #[tokio::test]
    async fn extracts_txt_pdf_docx_xlsx_fixtures() {
        let (k, txt) = extract_attachment_content(
            "notes.txt",
            "text/plain",
            b"Hello Barycenter\nLine 2",
            None,
            false,
        )
        .await;
        assert_eq!(k, "text");
        assert!(txt.contains("Hello Barycenter"));

        let pdf_bytes = build_minimal_pdf("Quarterly Revenue 99000");
        let (k, pdf_txt) = extract_attachment_content(
            "report.pdf",
            "application/pdf",
            &pdf_bytes,
            None,
            false,
        )
        .await;
        assert_eq!(k, "pdf");
        assert!(pdf_txt.contains("Quarterly Revenue 99000"), "got: {}", pdf_txt);

        let docx_bytes = build_minimal_docx("Contract Clause Alpha &amp; Beta");
        let (k, docx_txt) =
            extract_attachment_content("contract.docx", "", &docx_bytes, None, false).await;
        assert_eq!(k, "docx");
        assert!(docx_txt.contains("Contract Clause Alpha & Beta"), "got: {}", docx_txt);

        let xlsx_bytes = build_minimal_xlsx();
        let (k, xlsx_txt) =
            extract_attachment_content("sheet.xlsx", "", &xlsx_bytes, None, false).await;
        assert_eq!(k, "spreadsheet");
        assert!(xlsx_txt.contains("--- Sheet: Budget ---"), "got: {}", xlsx_txt);
        assert!(xlsx_txt.contains("Item,Cost"), "got: {}", xlsx_txt);
        assert!(xlsx_txt.contains("Widget,42"), "got: {}", xlsx_txt);
    }

    #[tokio::test]
    async fn enforces_caps_and_head_tail_truncation() {
        let dir = temp_dir("caps");
        let many: Vec<PendingAttachmentInput> = (0..=MAX_FILES_PER_MESSAGE)
            .map(|i| PendingAttachmentInput {
                name: format!("f{}.txt", i),
                mime_type: "text/plain".to_string(),
                data_b64: base64::engine::general_purpose::STANDARD.encode("hi"),
            })
            .collect();
        assert!(process_and_store_attachments(
            &dir,
            "s1",
            crate::sessions::ChatPrivacy::Normal,
            &many,
            None
        )
        .await
        .is_err());

        let big = format!("START_MARKER_{}_END_MARKER", "x".repeat(70_000));
        let (out, trunc) = truncate_head_tail(&big, MAX_EXTRACTED_CHARS_PER_FILE, "att_test123");
        assert!(trunc);
        assert!(out.starts_with("START_MARKER_"));
        assert!(out.ends_with("_END_MARKER"));
        assert!(out.contains("[truncated "));
        assert!(out.contains("att_test123"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn hidden_chat_encrypts_attachments_and_offrecord_writes_nothing() {
        let _guard = crate::privacy::TEST_GUARD
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("privacy");
        crate::privacy::lock();
        crate::privacy::set_pin(&dir, "secret pin 1234").unwrap();
        crate::privacy::unlock(&dir, "secret pin 1234").unwrap();

        let inp = vec![PendingAttachmentInput {
            name: "private.txt".to_string(),
            mime_type: "text/plain".to_string(),
            data_b64: base64::engine::general_purpose::STANDARD
                .encode("TOP_SECRET_ATTACHMENT_MARKER"),
        }];

        let (hidden_res, _) = process_and_store_attachments(
            &dir,
            "hid_sess",
            crate::sessions::ChatPrivacy::Hidden,
            &inp,
            None,
        )
        .await
        .unwrap();
        assert_eq!(hidden_res.len(), 1);
        assert!(!attachments_root(&dir).exists());
        let hidden_dir = hidden_attachments_root(&dir).join("hid_sess");
        assert!(hidden_dir.exists());
        for entry in std::fs::read_dir(&hidden_dir).unwrap().flatten() {
            let raw = std::fs::read(entry.path()).unwrap();
            assert!(!String::from_utf8_lossy(&raw).contains("TOP_SECRET_ATTACHMENT_MARKER"));
        }
        let read_back = read_attachment_tool(
            &dir,
            "hid_sess",
            crate::sessions::ChatPrivacy::Hidden,
            &hidden_res[0].meta.id,
            1,
            50,
            None,
        )
        .unwrap();
        assert!(read_back.contains("TOP_SECRET_ATTACHMENT_MARKER"));

        let off_dir = temp_dir("offrecord");
        let (off_res, _) = process_and_store_attachments(
            &off_dir,
            "off_sess",
            crate::sessions::ChatPrivacy::OffRecord,
            &inp,
            None,
        )
        .await
        .unwrap();
        assert_eq!(off_res.len(), 1);
        assert!(!attachments_root(&off_dir).exists());
        assert!(!hidden_attachments_root(&off_dir).exists());
        let off_read = read_attachment_tool(
            &off_dir,
            "off_sess",
            crate::sessions::ChatPrivacy::OffRecord,
            &off_res[0].meta.id,
            1,
            50,
            None,
        )
        .unwrap();
        assert!(off_read.contains("TOP_SECRET_ATTACHMENT_MARKER"));
        clear_offrecord_attachments();

        crate::privacy::lock();
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&off_dir);
    }

    #[test]
    fn lru_cap_evicts_oldest_attachment_groups() {
        let dir = temp_dir("lru");
        let root = attachments_root(&dir);
        let s1 = root.join("sess_1");
        std::fs::create_dir_all(&s1).unwrap();
        std::fs::write(s1.join("att_old_a.txt"), vec![b'a'; 1000]).unwrap();
        std::fs::write(s1.join("att_old.txt"), vec![b'a'; 500]).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(50));
        std::fs::write(s1.join("att_new_b.txt"), vec![b'b'; 800]).unwrap();
        std::fs::write(s1.join("att_new.txt"), vec![b'b'; 400]).unwrap();

        let evicted = enforce_lru_cap(std::slice::from_ref(&root), 1500).unwrap();
        assert_eq!(evicted, 1);
        assert!(!s1.join("att_old_a.txt").exists());
        assert!(!s1.join("att_old.txt").exists());
        assert!(s1.join("att_new_b.txt").exists());
        assert!(s1.join("att_new.txt").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
