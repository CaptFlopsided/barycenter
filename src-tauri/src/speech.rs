use once_cell::sync::Lazy;
use regex::Regex;
use std::collections::HashSet;

static CODE_FENCE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?s)```.*?```").unwrap());
static BULLET_LINE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?m)^\s*(?:[-*•]+|\d+[.)])\s+").unwrap());
static MD_LINK_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\[([^\]\n]+)\]\((?:https?://|www\.)[^)\s]+\)").unwrap());
static TRAILING_SOURCES_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?is)(?:^|\s)[\[(]?\s*\*{0,2}sources?\s*\*{0,2}\s*:.*$").unwrap());
static INLINE_SOURCES_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)[\[(]\s*sources?\s*:[^\]\)]*[\])]").unwrap());
static BARE_URL_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)\(?\b(?:https?://|www\.)([A-Z0-9.-]+\.[A-Z]{2,}|localhost)(?::\d+)?(?:/[^\s)]*)?\)?").unwrap());
static EMOJI_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"[\u{1F300}-\u{1FAFF}\u{2600}-\u{27BF}\u{FE0F}\u{200D}]").unwrap()
});
static WIN_SPEECH_PATH_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?i)\b[A-Z]:\\(?:[^\\/:*?"<>|\r\n]+\\)+([^\\/:*?"<>|\r\n]+)"#).unwrap()
});
static UNIX_SPEECH_PATH_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(^|[\s(])(/(?:[^/\s]+/)+([^/\s]+))").unwrap());
static UNIT_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)\b(\d+(?:\.\d+)?)\s*(KB|MB|GB|TB|ms|s|kg|km|cm|mm)\b").unwrap()
});
static TEMP_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)\b(\d+(?:\.\d+)?)\s*°\s*([CF])\b").unwrap());
static TIME_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\b(\d{1,2}):(\d{2})\b").unwrap());
static VERSION_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\bv(\d+(?:\.\d+){1,3})\b").unwrap());
static SNAKE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\b([A-Za-z][A-Za-z0-9]*(?:_[A-Za-z0-9]+)+)\b").unwrap());
static ARROW_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\s*(?:->|=>|→|⇒)\s*").unwrap());
static SLASH_WORDS_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\b([A-Za-z0-9]+)/([A-Za-z0-9]+)\b").unwrap());
static EMPTY_BRACKETS_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"[\[(]\s*[\])]").unwrap());
static BOLD_STAR_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\*\*(\S(?:.*?\S)?)\*\*").unwrap());
static BOLD_UNDER_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\b__(\S(?:.*?\S)?)__\b").unwrap());
static ITALIC_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\*([^\*\n]{1,120}?)\*").unwrap());
static WORD_EXTRACT_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"[A-Za-z]+(?:[-'’][A-Za-z]+)*").unwrap());
static STAGE_DIR_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)\b(?:air quotes|beat|pause|silence|sarcastically|dramatically|dryly|deadpan|excitedly|whispering|laughing|sighing)\b").unwrap()
});
static PAREN_STAGE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)\((?:sighs?|laughs?|chuckles?|shrugs?|grins?|smiles?|nods?|winks?|pauses?|smirks?|gasps?|groans?|yawns?|coughs?|blinks?|beats?|silence|sarcastically|dryly|deadpan|clears throat|stage direction[^)]*)\)").unwrap()
});
static MULTI_WS_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\s+").unwrap());
static LEAD_ELLIPSIS_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(^|[.!?]\s+)\.{2,}\s*").unwrap());
static ANY_ELLIPSIS_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\.{2,}").unwrap());
static SPACE_BEFORE_PUNCT_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\s+([.!?,;:])").unwrap());
static LEAD_PUNCT_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^[\s,;:.!?-]+").unwrap());
static MULTI_COMMA_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r",(\s*,)+").unwrap());
static COMMA_BEFORE_PUNCT_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r",\s*([.!?,])").unwrap());
static SENSITIVE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)@|\d{5}|password|medical|signature|account number|passport|address|credit card|social security").unwrap()
});

static STAGE_ACTS: Lazy<HashSet<&'static str>> = Lazy::new(|| {
    [
        "sigh","sighs","sighing","laugh","laughs","laughing","chuckle","chuckles","chuckling",
        "shrug","shrugs","shrugging","grin","grins","grinning","smile","smiles","smiling",
        "nod","nods","nodding","wink","winks","pause","pauses","smirk","smirks","gasp","gasps",
        "groan","groans","yawn","yawns","cough","coughs","blink","blinks","facepalm","facepalms",
        "clears","spins","jumps","leans","looks","waves","raises","rolls","tilts","points",
        "gestures","stretches","bows","claps","adjusts","taps","glances","shakes","crosses",
        "folds","rubs","scratches","mutters","whispers","walks","turns","steps",
    ]
    .into_iter()
    .collect()
});

static SINGLE_STAGE_VERBS: Lazy<HashSet<&'static str>> = Lazy::new(|| {
    [
        "sigh","laugh","shrug","chuckle","grin","nod","wink","pause","smirk","gasp",
        "groan","yawn","cough","blink","facepalm",
    ]
    .into_iter()
    .collect()
});

static ACRONYMS: Lazy<HashSet<&'static str>> = Lazy::new(|| {
    [
        "BARYCENTER","AI","API","CPU","GPU","RAM","SSD","USB","URL","HTTP","HTTPS","SSH","DNS","VPN",
        "IP","LAN","WAN","CLI","GUI","UI","UX","OS","PDF","JSON","YAML","SQL","HTML","CSS","JS","TS","RS",
        "TTS","STT","LLM","OCR","MCP","PKCE","OAUTH","WAV","NASA","USA","US","UK","EU","EST","EDT",
        "UTC","GMT","PST","PDT","CST","CDT","MST","MDT","TV","PC","HD","4K","VIP","CEO","CTO",
        "CFO","FAQ","DIY","ETA","ID","OK","NUC","AMD","NVIDIA","RTX","FPS","MS","GB","TB","MB",
        "KB","GHZ","MHZ","RPM","LED","OLED","LCD","HDMI","WIFI","BT","AC","DC","HVAC","EV",
    ]
    .into_iter()
    .collect()
});

static ABBREVIATIONS: Lazy<HashSet<&'static str>> = Lazy::new(|| {
    [
        "dr", "mr", "mrs", "ms", "st", "vs", "eg", "ie", "jr", "sr", "prof", "inc", "ltd", "etc",
        "no", "fig", "dept", "est", "approx", "v", "u.s", "a.m", "p.m",
    ]
    .into_iter()
    .collect()
});

fn is_shout(w: &str) -> bool {
    let letters: Vec<char> = w.chars().filter(|c| c.is_ascii_alphabetic()).collect();
    if letters.len() < 2 {
        return false;
    }
    if !letters.iter().all(|c| c.is_ascii_uppercase()) {
        return false;
    }
    let upper = w.to_ascii_uppercase();
    !ACRONYMS.contains(upper.as_str())
}

fn fix_pronoun_i(w: &str) -> String {
    let normalized = w.replace('’', "'");
    let lower = normalized.to_ascii_lowercase();
    match lower.as_str() {
        "i" => "I".to_string(),
        "i'm" => "I'm".to_string(),
        "i've" => "I've".to_string(),
        "i'll" => "I'll".to_string(),
        "i'd" => "I'd".to_string(),
        _ => w.to_string(),
    }
}

pub fn normalize_speech(text: &str) -> String {
    if text.trim().is_empty() {
        return String::new();
    }
    let mut t = CODE_FENCE_RE.replace_all(text, " ").into_owned();
    t = BULLET_LINE_RE.replace_all(&t, "").into_owned();
    t = t.replace('…', "...");
    t = MD_LINK_RE.replace_all(&t, "$1").into_owned();
    t = TRAILING_SOURCES_RE.replace_all(&t, " ").into_owned();
    t = INLINE_SOURCES_RE.replace_all(&t, " ").into_owned();
    t = pronounce_structure(&t);
    t = EMPTY_BRACKETS_RE.replace_all(&t, " ").into_owned();

    t = BOLD_STAR_RE.replace_all(&t, "$1").into_owned();
    t = BOLD_UNDER_RE.replace_all(&t, "$1").into_owned();

    t = ITALIC_RE
        .replace_all(&t, |caps: &regex::Captures| {
            let inner = caps[1].trim();
            if inner.is_empty() {
                return " ".to_string();
            }
            let words: Vec<&str> = WORD_EXTRACT_RE.find_iter(inner).map(|m| m.as_str()).collect();
            if words.is_empty() {
                return " ".to_string();
            }
            let first = words[0].to_ascii_lowercase();
            if words.len() == 1 {
                if (STAGE_ACTS.contains(first.as_str())
                    && (first.ends_with('s') || first.ends_with("ing")))
                    || SINGLE_STAGE_VERBS.contains(first.as_str()) || STAGE_DIR_RE.is_match(inner)
                {
                    return " ".to_string();
                }
                return inner.to_string();
            }
            let all_lower = inner == inner.to_lowercase();
            if STAGE_ACTS.contains(first.as_str())
                || first.ends_with("ing")
                || STAGE_DIR_RE.is_match(inner)
                || (all_lower && words.len() >= 3 && (first.ends_with('s') || first.ends_with("ed")))
            {
                return " ".to_string();
            }
            inner.to_string()
        })
        .into_owned();

    t = PAREN_STAGE_RE.replace_all(&t, " ").into_owned();
    t = t.replace(['*', '#', '`'], "");
    t = MULTI_WS_RE.replace_all(&t, " ").trim().to_string();
    t = LEAD_ELLIPSIS_RE.replace_all(&t, "$1").into_owned();
    t = ANY_ELLIPSIS_RE.replace_all(&t, ", ").into_owned();
    t = SPACE_BEFORE_PUNCT_RE.replace_all(&t, "$1").into_owned();
    t = LEAD_PUNCT_RE.replace_all(&t, "").into_owned();
    t = t.replace(" ,", ",");
    t = MULTI_COMMA_RE.replace_all(&t, ",").into_owned();
    t = COMMA_BEFORE_PUNCT_RE.replace_all(&t, "$1").into_owned();
    t = MULTI_WS_RE.replace_all(&t, " ").trim().to_string();
    if t.is_empty() {
        return t;
    }

    let matches: Vec<(usize, usize, String)> = WORD_EXTRACT_RE
        .find_iter(&t)
        .map(|m| (m.start(), m.end(), m.as_str().to_string()))
        .collect();

    let mut shout: Vec<bool> = Vec::with_capacity(matches.len());
    for (start, _end, w) in &matches {
        if w == "AM" || w == "PM" {
            let left = t[..*start].trim_end();
            let preceded_by_digit = left.chars().last().map(|c| c.is_ascii_digit()).unwrap_or(false);
            shout.push(!preceded_by_digit);
        } else {
            shout.push(is_shout(w));
        }
    }

    let mut out = String::with_capacity(t.len());
    let mut pos = 0usize;
    for (i, (start, end, w)) in matches.iter().enumerate() {
        let mut lower = shout[i];
        let prev_shout = i > 0 && shout[i - 1];
        let next_shout = i + 1 < matches.len() && shout[i + 1];
        if !lower && w.len() == 1 && w.chars().all(|c| c.is_ascii_uppercase()) && w != "I" && w != "A" {
            lower = prev_shout || next_shout;
        }
        if !lower && w.eq_ignore_ascii_case("A") && (prev_shout || next_shout) {
            lower = true;
        }
        out.push_str(&t[pos..*start]);
        let nw = if lower { w.to_ascii_lowercase() } else { w.clone() };
        let wl = w.to_ascii_lowercase().replace('’', "'");
        let fixed = if lower || matches!(wl.as_str(), "i" | "i'm" | "i've" | "i'll" | "i'd") {
            fix_pronoun_i(&nw)
        } else {
            nw
        };
        out.push_str(&fixed);
        pos = *end;
    }
    out.push_str(&t[pos..]);

    let mut res = capitalize_sentences(&out);
    res = SPACE_BEFORE_PUNCT_RE.replace_all(&res, "$1").into_owned();
    if !res.ends_with(['.', '!', '?']) {
        res = res.trim_end_matches(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | ':')).to_string();
    }
    capitalize_sentences(&pronounce_words(&res))
}

fn capitalize_sentences(text: &str) -> String {
    let mut chars: Vec<char> = text.chars().collect();
    let mut cap_next = true;
    for i in 0..chars.len() {
        let ch = chars[i];
        if cap_next && ch.is_ascii_alphabetic() {
            chars[i] = ch.to_ascii_uppercase();
            cap_next = false;
        } else if matches!(ch, '.' | '!' | '?') {
            let next = chars.get(i + 1).copied();
            cap_next = next.map(|c| c.is_whitespace()).unwrap_or(true);
        } else if !ch.is_whitespace() && !matches!(ch, '"' | '\'' | '(' | '\u{201c}' | ')' | '\u{201d}') {
            cap_next = false;
        }
    }
    chars.into_iter().collect()
}

fn pronounce_structure(text: &str) -> String {
    let mut t = EMOJI_RE.replace_all(text, " ").into_owned();
    t = BARE_URL_RE.replace_all(&t, "$1").into_owned();
    t = WIN_SPEECH_PATH_RE.replace_all(&t, "$1").into_owned();
    t = UNIX_SPEECH_PATH_RE.replace_all(&t, "$1$3").into_owned();
    t = UNIT_RE
        .replace_all(&t, |caps: &regex::Captures| {
            format!("{} {}", &caps[1], unit_word(&caps[2], &caps[1]))
        })
        .into_owned();
    t = TEMP_RE
        .replace_all(&t, |caps: &regex::Captures| {
            let scale = if caps[2].eq_ignore_ascii_case("F") {
                "Fahrenheit"
            } else {
                "Celsius"
            };
            format!("{} degrees {}", &caps[1], scale)
        })
        .into_owned();
    t = TIME_RE.replace_all(&t, "$1 $2").into_owned();
    t = VERSION_RE.replace_all(&t, "version $1").into_owned();
    t = ARROW_RE.replace_all(&t, " to ").into_owned();
    t = SLASH_WORDS_RE.replace_all(&t, "$1 $2").into_owned();
    t = SNAKE_RE
        .replace_all(&t, |caps: &regex::Captures| caps[1].replace('_', " "))
        .into_owned();
    t
}

fn unit_word(unit: &str, amount: &str) -> String {
    let plural = amount != "1" && amount != "1.0";
    let (one, many) = match unit.to_ascii_lowercase().as_str() {
        "kb" => ("kilobyte", "kilobytes"),
        "mb" => ("megabyte", "megabytes"),
        "gb" => ("gigabyte", "gigabytes"),
        "tb" => ("terabyte", "terabytes"),
        "ms" => ("millisecond", "milliseconds"),
        "s" => ("second", "seconds"),
        "kg" => ("kilogram", "kilograms"),
        "km" => ("kilometer", "kilometers"),
        "cm" => ("centimeter", "centimeters"),
        "mm" => ("millimeter", "millimeters"),
        _ => return unit.to_string(),
    };
    if plural { many } else { one }.to_string()
}

fn pronounce_words(text: &str) -> String {
    let replacements: &[(&str, &str)] = &[
        ("ChatGPT", "Chat G P T"),
        ("OpenAI", "Open A I"),
        ("Ollama", "Oh llama"),
        ("macOS", "mac O S"),
        ("iOS", "i O S"),
        ("Wi-Fi", "why fy"),
        ("WiFi", "why fy"),
        ("OAuth", "oh auth"),
        ("HTTPS", "H T T P S"),
        ("HTTP", "H T T P"),
        ("JSON", "jason"),
        ("YAML", "yamel"),
        ("SQL", "sequel"),
        ("GUI", "gooey"),
        ("API", "A P I"),
        ("CPU", "C P U"),
        ("GPU", "G P U"),
        ("RAM", "ram"),
        ("WAV", "wave"),
        ("IP", "I P"),
        ("OS", "O S"),
        ("ID", "I D"),
    ];
    let mut out = text.to_string();
    for (from, to) in replacements {
        let pattern = format!(r"\b{}\b", regex::escape(from));
        if let Ok(re) = Regex::new(&format!("(?i){}", pattern)) {
            out = re.replace_all(&out, *to).into_owned();
        }
    }
    MULTI_WS_RE.replace_all(&out, " ").trim().to_string()
}

pub fn safe_line(msg: &str, discretion: u8) -> String {
    if discretion >= 70 && SENSITIVE_RE.is_match(msg) {
        return "I put the details on screen.".to_string();
    }
    let cleaned = normalize_speech(msg).replace("BARYCENTER", "Barycenter");
    cleaned.chars().take(450).collect()
}

// ---------- Streaming Clause/Sentence Chunker for Near-Instant TTS ----------

const FIRST_SENTENCE_MIN: usize = 12;
const FIRST_CLAUSE_MIN: usize = 28;
const FIRST_HARD_CAP: usize = 90;
const NEXT_SENTENCE_MIN: usize = 20;
const NEXT_HARD_CAP: usize = 160;
const DEFAULT_MAX_SPOKEN_CHARS: usize = 600;

fn is_abbreviation_before_dot(text: &str, dot_byte: usize) -> bool {
    let prefix = &text[..dot_byte];
    let token_start = prefix
        .rfind(|c: char| c.is_whitespace() || matches!(c, '(' | '"' | '\'' | '\u{201c}'))
        .map(|i| i + 1)
        .unwrap_or(0);
    let token = &prefix[token_start..];
    if token.is_empty() {
        return false;
    }
    // Decimal or version number like 3.14 or v2.1
    if token.chars().last().map(|c| c.is_ascii_digit()).unwrap_or(false) {
        return true;
    }
    // Single-letter initial like "J." or "U.S."
    if token.len() == 1 && token.chars().all(|c| c.is_ascii_alphabetic()) {
        return true;
    }
    let lower = token.to_ascii_lowercase();
    ABBREVIATIONS.contains(lower.as_str())
}

fn find_sentence_split(buf: &str, min_chars: usize) -> Option<usize> {
    let bytes = buf.as_bytes();
    for (idx, ch) in buf.char_indices() {
        let after = idx + ch.len_utf8();
        if ch == '\n' {
            if buf[..idx].trim().chars().count() >= min_chars {
                return Some(after);
            }
            continue;
        }
        if matches!(ch, '.' | '!' | '?') {
            // Require whitespace/newline after punctuation so we don't split mid-decimal ("3." before "14")
            // or mid-ellipsis ("." before "..").
            let next_byte = bytes.get(after).copied();
            let followed_by_ws = matches!(next_byte, Some(b' ' | b'\t' | b'\n' | b'\r'));
            if !followed_by_ws {
                continue;
            }
            if ch == '.' && is_abbreviation_before_dot(buf, idx) {
                continue;
            }
            if buf[..after].trim().chars().count() >= min_chars {
                return Some(after);
            }
        }
    }
    None
}

fn find_clause_split(buf: &str, min_chars: usize) -> Option<usize> {
    let bytes = buf.as_bytes();
    for (idx, ch) in buf.char_indices() {
        let after = idx + ch.len_utf8();
        if matches!(ch, ',' | ';' | ':') {
            if matches!(bytes.get(after).copied(), Some(b' ' | b'\t' | b'\n' | b'\r'))
                && buf[..after].trim().chars().count() >= min_chars
            {
                return Some(after);
            }
        } else if (ch == '—' || ch == '-')
            && idx > 0
            && bytes[idx - 1] == b' '
            && matches!(bytes.get(after).copied(), Some(b' '))
            && buf[..idx].trim().chars().count() >= min_chars
        {
            return Some(after);
        }
    }
    None
}

fn find_word_boundary_split(buf: &str, max_chars: usize) -> Option<usize> {
    let mut last_ws: Option<usize> = None;
    let mut count = 0usize;
    for (idx, ch) in buf.char_indices() {
        count += 1;
        if ch.is_whitespace() {
            last_ws = Some(idx + ch.len_utf8());
        }
        if count >= max_chars {
            return last_ws.or(Some(idx + ch.len_utf8()));
        }
    }
    None
}

pub struct SpeechChunker {
    buf: String,
    first_chunk_sent: bool,
    emitted_chars: usize,
    max_total_chars: usize,
    discretion: u8,
    sensitive_triggered: bool,
}

impl SpeechChunker {
    pub fn new(discretion: u8) -> Self {
        Self::with_cap(discretion, DEFAULT_MAX_SPOKEN_CHARS)
    }

    pub fn with_cap(discretion: u8, max_total_chars: usize) -> Self {
        Self {
            buf: String::new(),
            first_chunk_sent: false,
            emitted_chars: 0,
            max_total_chars,
            discretion,
            sensitive_triggered: false,
        }
    }

    fn clean_and_cap(&mut self, raw: &str) -> Option<String> {
        let cleaned = normalize_speech(raw).replace("BARYCENTER", "Barycenter");
        let trimmed = cleaned.trim();
        if trimmed.is_empty() {
            return None;
        }
        let remaining = self.max_total_chars.saturating_sub(self.emitted_chars);
        if remaining == 0 {
            return None;
        }
        let final_chunk = if trimmed.chars().count() > remaining {
            let mut cut: String = trimmed.chars().take(remaining).collect();
            if let Some(ws) = cut.rfind(' ') {
                if ws > remaining / 2 {
                    cut.truncate(ws);
                }
            }
            cut.trim_end_matches(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | ':')).to_string()
        } else {
            trimmed.to_string()
        };
        if final_chunk.is_empty() {
            return None;
        }
        self.emitted_chars += final_chunk.chars().count();
        self.first_chunk_sent = true;
        Some(final_chunk)
    }

    pub fn push_delta(&mut self, delta: &str) -> Vec<String> {
        let mut out = Vec::new();
        if self.sensitive_triggered || self.emitted_chars >= self.max_total_chars || delta.is_empty() {
            return out;
        }
        self.buf.push_str(delta);

        if self.discretion >= 70 && SENSITIVE_RE.is_match(&self.buf) {
            self.sensitive_triggered = true;
            self.buf.clear();
            if !self.first_chunk_sent {
                self.first_chunk_sent = true;
                out.push("I put the details on screen.".to_string());
            }
            return out;
        }

        // Wait if inside an unclosed fenced code block
        if self.buf.matches("```").count() % 2 == 1 && self.buf.len() < 800 {
            return out;
        }

        loop {
            if self.emitted_chars >= self.max_total_chars {
                self.buf.clear();
                break;
            }
            let buf_chars = self.buf.chars().count();
            let split_idx = if !self.first_chunk_sent {
                find_sentence_split(&self.buf, FIRST_SENTENCE_MIN)
                    .or_else(|| find_clause_split(&self.buf, FIRST_CLAUSE_MIN))
                    .or_else(|| {
                        if buf_chars >= FIRST_HARD_CAP {
                            find_word_boundary_split(&self.buf, FIRST_HARD_CAP)
                        } else {
                            None
                        }
                    })
            } else {
                find_sentence_split(&self.buf, NEXT_SENTENCE_MIN).or_else(|| {
                    if buf_chars >= NEXT_HARD_CAP {
                        find_clause_split(&self.buf, 60)
                            .filter(|&i| self.buf[..i].chars().count() <= NEXT_HARD_CAP)
                            .or_else(|| find_word_boundary_split(&self.buf, NEXT_HARD_CAP))
                    } else {
                        None
                    }
                })
            };

            let Some(idx) = split_idx else {
                break;
            };
            let raw = self.buf[..idx].to_string();
            let rest = self.buf[idx..].trim_start().to_string();
            self.buf = rest;
            if let Some(chunk) = self.clean_and_cap(&raw) {
                out.push(chunk);
            }
        }
        out
    }

    pub fn finish(&mut self) -> Option<String> {
        if self.sensitive_triggered || self.emitted_chars >= self.max_total_chars {
            self.buf.clear();
            return None;
        }
        let raw = std::mem::take(&mut self.buf);
        if raw.trim().is_empty() {
            return None;
        }
        if self.discretion >= 70 && SENSITIVE_RE.is_match(&raw) {
            self.sensitive_triggered = true;
            if !self.first_chunk_sent {
                self.first_chunk_sent = true;
                return Some("I put the details on screen.".to_string());
            }
            return None;
        }
        self.clean_and_cap(&raw)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_bold_and_italic_emphasis_words() {
        assert_eq!(
            normalize_speech("That is **actually** *really* fast."),
            "That is actually really fast."
        );
    }

    #[test]
    fn strips_single_and_multiword_stage_directions() {
        assert_eq!(normalize_speech("*sighs* Okay, let's check."), "Okay, let's check.");
        assert_eq!(normalize_speech("*tilts head slowly* Got it."), "Got it.");
        assert_eq!(normalize_speech("*deadpan* Sure thing."), "Sure thing.");
        assert_eq!(normalize_speech("(chuckles) Right away."), "Right away.");
    }

    #[test]
    fn strips_urls_and_sources() {
        assert_eq!(
            normalize_speech("Rain stops at 4 PM. Sources: https://weather.gov/fl"),
            "Rain stops at 4 PM."
        );
        assert_eq!(
            normalize_speech("See [GitHub](https://github.com/rust-lang/rust) for details."),
            "See GitHub for details."
        );
        assert_eq!(
            normalize_speech("Check https://example.com/test now."),
            "Check example.com now."
        );
    }

    #[test]
    fn de_shouts_all_caps_but_keeps_times_and_acronyms() {
        assert_eq!(normalize_speech("I AM READY NOW."), "I am ready now.");
        assert_eq!(normalize_speech("Meeting at 8 AM and 9:30 PM."), "Meeting at 8 AM and 9 30 PM.");
        assert_eq!(normalize_speech("Your CPU and GPU are fine."), "Your C P U and G P U are fine.");
        assert_eq!(normalize_speech("WE ARE ON A ROLL."), "We are on a roll.");
    }

    #[test]
    fn cleans_ellipses_and_markdown_punctuation() {
        assert_eq!(normalize_speech("...well, maybe... let's see."), "Well, maybe, let's see.");
        assert_eq!(normalize_speech("### Status: `online`"), "Status: online");
        assert_eq!(normalize_speech("- **First** item\n- Second item"), "First item Second item");
    }

    #[test]
    fn discretion_protects_sensitive_lines() {
        assert_eq!(safe_line("Your password is secret", 75), "I put the details on screen.");
        assert_eq!(safe_line("Barycenter is online.", 50), "Barycenter is online.");
    }

    #[test]
    fn chunker_flushes_first_chunk_eagerly_on_sentence_or_clause() {
        let mut c = SpeechChunker::new(65);
        // Eager sentence split once >= 12 chars
        let mut chunks = c.push_delta("All systems are green. ");
        assert_eq!(chunks, vec!["All systems are green."]);
        // Subsequent chunk waits for full sentence rather than tiny comma fragment
        chunks = c.push_delta("CPU is cool, ");
        assert!(chunks.is_empty());
        chunks = c.push_delta("and the workstation is humming along nicely. ");
        assert_eq!(chunks, vec!["C P U is cool, and the workstation is humming along nicely."]);
        assert!(c.finish().is_none());
    }

    #[test]
    fn chunker_splits_first_chunk_on_clause_when_long_enough() {
        let mut c = SpeechChunker::new(65);
        let chunks = c.push_delta("Your desktop is running super smooth, and all services are online.");
        assert_eq!(chunks, vec!["Your desktop is running super smooth"]);
        let tail = c.finish().unwrap();
        assert_eq!(tail, "And all services are online.");
    }

    #[test]
    fn chunker_avoids_splitting_abbreviations_and_decimals() {
        let mut c = SpeechChunker::new(65);
        let chunks = c.push_delta("Dr. Smith measured 3.14 seconds ");
        assert!(chunks.is_empty());
        let tail = c.finish().unwrap();
        assert_eq!(tail, "Dr. Smith measured 3.14 seconds");
    }

    #[test]
    fn chunker_strips_markdown_and_handles_short_replies() {
        let mut c = SpeechChunker::new(65);
        assert!(c.push_delta("**Done!**").is_empty());
        assert_eq!(c.finish().unwrap(), "Done!");
    }

    #[test]
    fn pronounces_acronyms_tech_names_units_and_symbols() {
        assert_eq!(
            normalize_speech("Call the API over HTTPS with OAuth."),
            "Call the A P I over H T T P S with oh auth."
        );
        assert_eq!(
            normalize_speech("OpenAI, ChatGPT, Ollama, macOS, iOS, and Wi-Fi are ready."),
            "Open A I, Chat G P T, Oh llama, mac O S, i O S, and why fy are ready."
        );
        assert_eq!(normalize_speech("Saved 34 MB in 45ms."), "Saved 34 megabytes in 45 milliseconds.");
        assert_eq!(normalize_speech("It is 72°F outside."), "It is 72 degrees Fahrenheit outside.");
        assert_eq!(normalize_speech("JSON YAML SQL GUI RAM WAV look fine."), "Jason yamel sequel gooey ram wave look fine.");
        assert_eq!(normalize_speech("Use read_file then src/main.rs."), "Use read file then src main.rs.");
        assert_eq!(normalize_speech("Open C:\\tools\\notes.txt now."), "Open notes.txt now.");
        assert_eq!(normalize_speech("Ship v1.2.3 at 9:30."), "Ship version 1.2.3 at 9 30.");
        assert_eq!(normalize_speech("Input -> output ✅"), "Input to output");
        assert_eq!(normalize_speech("The rapid API check stays intact."), "The rapid A P I check stays intact.");
    }
}
