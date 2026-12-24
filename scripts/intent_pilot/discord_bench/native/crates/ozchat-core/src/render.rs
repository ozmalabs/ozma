//! Deterministic renderer: inline Markdown/mentions, code highlighting, embeds,
//! attachments, reactions, replies, Unicode-aware wrapping/clipping, counts and metrics.
//! Port of ../channel/src/shared/render.mjs + rowheight.mjs, pure std Rust (wasm-safe).
use crate::hash::fnv1a_utf16;
use crate::message::{Attachment, CodeBlock, Embed, Kind, Message};
use crate::meta::Meta;
use crate::width::{char_width, clip_row};

pub const WRAP_WIDTH: u32 = 72;
pub const REPLY_SNIPPET_CELLS: u32 = 40;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    Plain,
    Bold,
    Strike,
    Italic,
    Code,
    Link,
    Url,
    Mention,
    Channel,
    CodeCmt,
    CodeStr,
    CodeNum,
    CodeKw,
    CodeIdent,
    CodeWs,
    CodePunct,
    CodeGutter,
    Reply,
    EmbedTitle,
    EmbedDesc,
    EmbedField,
    EmbedValue,
    EmbedFooter,
    Attachment,
    AttachmentPreview,
    Reaction,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Span {
    pub text: String,
    pub style: Style,
}

fn span(text: impl Into<String>, style: Style) -> Span {
    Span {
        text: text.into(),
        style,
    }
}

fn push_span(out: &mut Vec<Span>, text: &str, style: Style) {
    if text.is_empty() {
        return;
    }
    if let Some(last) = out.last_mut() {
        if last.style == style {
            last.text.push_str(text);
            return;
        }
    }
    out.push(span(text, style));
}

#[inline]
fn is_ws(ch: char) -> bool {
    ch == ' ' || ch == '\n' || ch == '\t'
}

fn find_subseq(chars: &[char], needle: &[char], from: usize) -> Option<usize> {
    if needle.is_empty() || from > chars.len() {
        return None;
    }
    let mut j = from;
    while j + needle.len() <= chars.len() {
        if chars[j..j + needle.len()] == *needle {
            return Some(j);
        }
        j += 1;
    }
    None
}

fn find_closing(chars: &[char], marker: &[char], from: usize) -> Option<usize> {
    let mlen = marker.len();
    let mut j = from;
    while j + mlen <= chars.len() {
        if chars[j..j + mlen] == *marker {
            let before = if j > 0 { chars[j - 1] } else { '\0' };
            let after = chars.get(j + mlen).copied();
            let mut ok = j > from && !is_ws(before);
            if ok && marker.len() == 1 && marker[0] == '*' && (after == Some('*') || before == '*')
            {
                ok = false;
            }
            if ok {
                return Some(j);
            }
            j += mlen;
        } else {
            j += 1;
        }
    }
    None
}

fn is_mention_id_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

fn is_channel_ref_char(c: char) -> bool {
    c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-'
}

/// Match `^<@!?([A-Za-z0-9_-]{1,8})>` at position i.
fn match_mention(chars: &[char], i: usize) -> Option<(usize, String)> {
    let mut k = i + 2;
    if chars.get(k) == Some(&'!') {
        k += 1;
    }
    let start = k;
    while k < chars.len() && is_mention_id_char(chars[k]) {
        k += 1;
        if k - start > 8 {
            return None;
        }
    }
    if k > start && chars.get(k) == Some(&'>') {
        let id: String = chars[start..k].iter().collect();
        Some((k + 1 - i, id))
    } else {
        None
    }
}

/// Match `^<#([a-z0-9_-]{1,32})>` at position i.
fn match_channel_ref(chars: &[char], i: usize) -> Option<(usize, String)> {
    let mut k = i + 2;
    let start = k;
    while k < chars.len() && is_channel_ref_char(chars[k]) {
        k += 1;
        if k - start > 32 {
            return None;
        }
    }
    if k > start && chars.get(k) == Some(&'>') {
        let id: String = chars[start..k].iter().collect();
        Some((k + 1 - i, id))
    } else {
        None
    }
}

pub fn inline_spans(text: &str, meta: &Meta) -> Vec<Span> {
    let chars: Vec<char> = text.chars().collect();
    let n = chars.len();
    let mut out: Vec<Span> = Vec::new();
    let mut plain = String::new();
    macro_rules! flush {
        () => {
            if !plain.is_empty() {
                push_span(&mut out, &plain, Style::Plain);
                plain.clear();
            }
        };
    }
    let mut i = 0usize;
    while i < n {
        let ch = chars[i];
        if (ch == '*' || ch == '~') && chars.get(i + 1) == Some(&ch) {
            let marker = [ch, ch];
            let after = chars.get(i + 2).copied();
            if let Some(a) = after {
                if !is_ws(a) && !(ch == '*' && a == '*') {
                    if let Some(j) = find_closing(&chars, &marker, i + 2) {
                        flush!();
                        let content: String = chars[i + 2..j].iter().collect();
                        push_span(
                            &mut out,
                            &content,
                            if ch == '*' {
                                Style::Bold
                            } else {
                                Style::Strike
                            },
                        );
                        i = j + 2;
                        continue;
                    }
                }
            }
            plain.push(ch);
            i += 1;
            continue;
        }
        if ch == '*' {
            let after = chars.get(i + 1).copied();
            if let Some(a) = after {
                if !is_ws(a) && a != '*' {
                    if let Some(j) = find_closing(&chars, &['*'], i + 1) {
                        flush!();
                        let content: String = chars[i + 1..j].iter().collect();
                        push_span(&mut out, &content, Style::Italic);
                        i = j + 1;
                        continue;
                    }
                }
            }
            plain.push(ch);
            i += 1;
            continue;
        }
        if ch == '`' {
            let mut j = i + 1;
            while j < n && chars[j] != '`' && chars[j] != '\n' {
                j += 1;
            }
            if j < n && chars[j] == '`' && j > i + 1 {
                flush!();
                let content: String = chars[i + 1..j].iter().collect();
                push_span(&mut out, &content, Style::Code);
                i = j + 1;
                continue;
            }
            plain.push(ch);
            i += 1;
            continue;
        }
        if ch == '[' {
            let mid = find_subseq(&chars, &[']', '('], i + 1);
            let nl = chars[i + 1..]
                .iter()
                .position(|&c| c == '\n')
                .map(|p| p + i + 1);
            if let Some(mid) = mid {
                if (nl.is_none() || mid < nl.unwrap()) && mid > i + 1 {
                    let close = chars[mid + 2..]
                        .iter()
                        .position(|&c| c == ')')
                        .map(|p| p + mid + 2);
                    let nl2 = chars[mid + 2..]
                        .iter()
                        .position(|&c| c == '\n')
                        .map(|p| p + mid + 2);
                    if let Some(close) = close {
                        if (nl2.is_none() || close < nl2.unwrap()) && close > mid + 2 {
                            flush!();
                            let label: String = chars[i + 1..mid].iter().collect();
                            let url: String = chars[mid + 2..close].iter().collect();
                            push_span(&mut out, &label, Style::Link);
                            push_span(&mut out, " (", Style::Plain);
                            push_span(&mut out, &url, Style::Url);
                            push_span(&mut out, ")", Style::Plain);
                            i = close + 1;
                            continue;
                        }
                    }
                }
            }
            plain.push(ch);
            i += 1;
            continue;
        }
        if ch == '<' && chars.get(i + 1) == Some(&'@') {
            if let Some((plen, id)) = match_mention(&chars, i) {
                if let Some(u) = meta.user_map.get(&id) {
                    flush!();
                    push_span(&mut out, &format!("@{}", u.handle), Style::Mention);
                    i += plen;
                    continue;
                }
            }
            plain.push(ch);
            i += 1;
            continue;
        }
        if ch == '<' && chars.get(i + 1) == Some(&'#') {
            if let Some((plen, id)) = match_channel_ref(&chars, i) {
                if meta.channel_set.contains(&id) {
                    flush!();
                    push_span(&mut out, &format!("#{id}"), Style::Channel);
                    i += plen;
                    continue;
                }
            }
            plain.push(ch);
            i += 1;
            continue;
        }
        plain.push(ch);
        i += 1;
    }
    flush!();
    out
}

const KW_JS: &[&str] = &[
    "const",
    "let",
    "var",
    "function",
    "return",
    "if",
    "else",
    "for",
    "while",
    "of",
    "in",
    "new",
    "class",
    "import",
    "from",
    "export",
    "default",
    "async",
    "await",
    "try",
    "catch",
    "throw",
    "typeof",
    "null",
    "undefined",
    "true",
    "false",
];
const KW_PY: &[&str] = &[
    "def", "return", "if", "elif", "else", "for", "while", "in", "import", "from", "as", "class",
    "with", "try", "except", "raise", "pass", "None", "True", "False", "lambda", "yield", "async",
    "await", "not", "and", "or",
];
const KW_RUST: &[&str] = &[
    "fn", "let", "mut", "pub", "struct", "enum", "impl", "trait", "for", "in", "if", "else",
    "match", "return", "use", "crate", "mod", "self", "Self", "Some", "None", "Ok", "Err", "async",
    "await", "where", "loop", "while",
];
const KW_SH: &[&str] = &[
    "if", "then", "else", "fi", "for", "do", "done", "case", "esac", "function", "echo", "export",
    "local", "return", "set",
];
const KW_JSON: &[&str] = &["true", "false", "null"];

fn is_keyword(lang: &str, word: &str) -> bool {
    let set: &[&str] = match lang {
        "js" => KW_JS,
        "py" => KW_PY,
        "rust" => KW_RUST,
        "sh" => KW_SH,
        "json" => KW_JSON,
        _ => &[],
    };
    set.contains(&word)
}

pub fn highlight_line(line: &str, lang: &str) -> Vec<Span> {
    let chars: Vec<char> = line.chars().collect();
    let n = chars.len();
    let mut out: Vec<Span> = Vec::new();
    let comment: Option<&str> = match lang {
        "py" | "sh" => Some("#"),
        "txt" => None,
        _ => Some("//"),
    };
    let comment_chars: Option<Vec<char>> = comment.map(|c| c.chars().collect());
    let mut i = 0usize;
    while i < n {
        let ch = chars[i];
        if let Some(cc) = &comment_chars {
            if i + cc.len() <= n && chars[i..i + cc.len()] == cc[..] {
                let rest: String = chars[i..].iter().collect();
                push_span(&mut out, &rest, Style::CodeCmt);
                break;
            }
        }
        if ch == '"' || ch == '\'' || ch == '`' {
            let mut j = i + 1;
            while j < n {
                if chars[j] == '\\' {
                    j += 2;
                    continue;
                }
                if chars[j] == ch {
                    j += 1;
                    break;
                }
                j += 1;
            }
            let end = j.min(n);
            let s: String = chars[i..end].iter().collect();
            push_span(&mut out, &s, Style::CodeStr);
            i = end;
            continue;
        }
        if ch.is_ascii_digit() {
            let mut j = i + 1;
            while j < n && chars[j].is_ascii_digit() {
                j += 1;
            }
            if chars.get(j) == Some(&'.') && j + 1 < n && chars[j + 1].is_ascii_digit() {
                j += 1;
                while j < n && chars[j].is_ascii_digit() {
                    j += 1;
                }
            }
            let s: String = chars[i..j].iter().collect();
            push_span(&mut out, &s, Style::CodeNum);
            i = j;
            continue;
        }
        if ch.is_ascii_alphabetic() || ch == '_' || ch == '$' {
            let mut j = i + 1;
            while j < n {
                let d = chars[j];
                if d.is_ascii_alphanumeric() || d == '_' || d == '$' {
                    j += 1;
                } else {
                    break;
                }
            }
            let word: String = chars[i..j].iter().collect();
            push_span(
                &mut out,
                &word,
                if is_keyword(lang, &word) {
                    Style::CodeKw
                } else {
                    Style::CodeIdent
                },
            );
            i = j;
            continue;
        }
        if ch == ' ' || ch == '\t' {
            let mut j = i + 1;
            while j < n && (chars[j] == ' ' || chars[j] == '\t') {
                j += 1;
            }
            let s: String = chars[i..j].iter().collect();
            push_span(&mut out, &s, Style::CodeWs);
            i = j;
            continue;
        }
        let s: String = std::iter::once(ch).collect();
        push_span(&mut out, &s, Style::CodePunct);
        i += 1;
    }
    out
}

#[derive(Clone, Debug)]
pub enum Block {
    Text(Vec<Span>),
    Code { lang: String, lines: Vec<Vec<Span>> },
}

#[derive(Clone, Debug)]
pub struct Body {
    pub blocks: Vec<Block>,
    pub token_count: u64,
    pub code_lines: u64,
    pub mentions: u64,
}

pub fn build_body(msg: &Message, meta: &Meta) -> Body {
    let mut blocks = Vec::new();
    let mut token_count = 0u64;
    let mut mentions = 0u64;
    let mut code_lines = 0u64;
    let text_nonempty = msg.text.as_ref().map(|t| !t.is_empty()).unwrap_or(false);
    if msg.kind == Kind::Code {
        if text_nonempty {
            let spans = inline_spans(msg.text.as_ref().unwrap(), meta);
            token_count += spans.len() as u64;
            for s in &spans {
                if s.style == Style::Mention {
                    mentions += 1;
                }
            }
            blocks.push(Block::Text(spans));
        }
        if let Some(CodeBlock { lang, source }) = &msg.code {
            let lines: Vec<Vec<Span>> = source
                .split('\n')
                .map(|ln| highlight_line(ln, lang))
                .collect();
            code_lines += lines.len() as u64;
            for ln in &lines {
                token_count += ln.len() as u64;
            }
            blocks.push(Block::Code {
                lang: lang.clone(),
                lines,
            });
        }
    } else if text_nonempty {
        let spans = inline_spans(msg.text.as_ref().unwrap(), meta);
        token_count += spans.len() as u64;
        for s in &spans {
            if s.style == Style::Mention {
                mentions += 1;
            }
        }
        blocks.push(Block::Text(spans));
    }
    Body {
        blocks,
        token_count,
        code_lines,
        mentions,
    }
}

pub fn wrap_spans(spans: &[Span], width: u32) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut line = String::new();
    let mut line_w = 0u32;
    for sp in spans {
        let chars: Vec<char> = sp.text.chars().collect();
        let n = chars.len();
        let mut i = 0usize;
        while i < n {
            let ch = chars[i];
            if ch == '\n' {
                lines.push(std::mem::take(&mut line));
                line_w = 0;
                i += 1;
                continue;
            }
            if ch == ' ' {
                let mut j = i + 1;
                while j < n && chars[j] == ' ' {
                    j += 1;
                }
                let count = (j - i) as u32;
                if line_w > 0 {
                    if line_w + count <= width {
                        for _ in 0..count {
                            line.push(' ');
                        }
                        line_w += count;
                    } else {
                        lines.push(std::mem::take(&mut line));
                        line_w = 0;
                    }
                }
                i = j;
            } else {
                let mut j = i + 1;
                while j < n && chars[j] != '\n' && chars[j] != ' ' {
                    j += 1;
                }
                let mut ww = 0u32;
                for &c in &chars[i..j] {
                    ww += char_width(c);
                }
                if line_w > 0 && line_w + ww > width {
                    lines.push(std::mem::take(&mut line));
                    line_w = 0;
                }
                for &c in &chars[i..j] {
                    let cw = char_width(c);
                    if line_w + cw > width {
                        lines.push(std::mem::take(&mut line));
                        line_w = 0;
                    }
                    line.push(c);
                    line_w += cw;
                }
                i = j;
            }
        }
    }
    if !line.is_empty() || lines.is_empty() {
        lines.push(line);
    }
    lines
}

pub fn format_time(ts: u64) -> String {
    let minutes = ts / 60_000;
    let hh = (minutes / 60) % 24;
    let mm = minutes % 60;
    format!("{hh:02}:{mm:02}")
}

pub fn format_bytes(n: u64) -> String {
    if n < 1024 {
        return format!("{n} B");
    }
    let units = ["KiB", "MiB", "GiB", "TiB"];
    let mut u = 0usize;
    let mut denom: u64 = 1024;
    while u < 3 && n >= denom.saturating_mul(1024) {
        denom *= 1024;
        u += 1;
    }
    // Exact JS toFixed(1) for the exact binary rational n / denom (ties away from zero).
    let q = (20u128 * n as u128 + denom as u128) / (2u128 * denom as u128);
    let q = q as u64;
    format!("{}.{} {}", q / 10, q % 10, units[u])
}

pub fn header_row(msg: &Message, meta: &Meta) -> String {
    let handle = meta
        .user_map
        .get(&msg.author)
        .map(|u| u.handle.as_str())
        .unwrap_or("unknown");
    let bot = meta
        .user_map
        .get(&msg.author)
        .map(|u| u.bot)
        .unwrap_or(false);
    let mut s = format!("{} @{}", format_time(msg.ts), handle);
    if bot {
        s.push_str(" [BOT]");
    }
    if msg.edited {
        s.push_str(" [edited]");
    }
    if msg.pinned {
        s.push_str(" [pinned]");
    }
    s
}

#[derive(Clone, Debug)]
pub struct EmbedPart {
    pub rows: Vec<String>,
}

pub fn compute_embed_part(msg: &Message) -> Option<EmbedPart> {
    let e = msg.embed.as_ref()?;
    embed_part_rows(e).map(|rows| EmbedPart { rows })
}

fn embed_part_rows(e: &Embed) -> Option<Vec<String>> {
    let mut rows = Vec::new();
    rows.extend(wrap_spans(
        &[span(format!("╭─ embed: {}", e.title), Style::EmbedTitle)],
        WRAP_WIDTH,
    ));
    if let Some(d) = &e.description {
        if !d.is_empty() {
            rows.extend(wrap_spans(&[span(d.clone(), Style::EmbedDesc)], WRAP_WIDTH));
        }
    }
    if let Some(fields) = &e.fields {
        for f in fields {
            rows.extend(wrap_spans(
                &[
                    span(format!("│ {}: ", f.name), Style::EmbedField),
                    span(f.value.clone(), Style::EmbedValue),
                ],
                WRAP_WIDTH,
            ));
        }
    }
    let footer_line = match &e.footer {
        Some(f) if !f.is_empty() => format!("╰─ {f}"),
        _ => "╰─".to_string(),
    };
    rows.extend(wrap_spans(
        &[span(footer_line, Style::EmbedFooter)],
        WRAP_WIDTH,
    ));
    Some(rows)
}

#[derive(Clone, Debug)]
pub struct AttachmentPart {
    pub rows: Vec<String>,
    pub previews: usize,
}

fn attachment_lines(a: &Attachment) -> (String, String) {
    let l1 = format!("📎 {} ({}, {})", a.name, format_bytes(a.size), a.mime);
    let hash = format!("{:08x}", fnv1a_utf16(&a.name));
    let l2 = if a.mime.starts_with("image/") {
        format!("▦ preview {}x{} [{}]", a.width, a.height, hash)
    } else {
        let mut ext = String::new();
        if let Some(dot) = a.name.rfind('.') {
            if dot > 0 {
                for lc in a.name[dot + 1..].chars().flat_map(|c| c.to_lowercase()) {
                    if (lc.is_ascii_lowercase() || lc.is_ascii_digit()) && ext.len() < 8 {
                        ext.push(lc);
                    }
                }
            }
        }
        if ext.is_empty() {
            ext.push_str("file");
        }
        format!("▤ {} preview [{}]", ext, hash)
    };
    (l1, l2)
}

pub fn compute_attachment_part(msg: &Message) -> Option<AttachmentPart> {
    let list = msg.attachments.as_ref()?;
    if list.is_empty() {
        return None;
    }
    let mut rows = Vec::new();
    for a in list {
        let (l1, l2) = attachment_lines(a);
        rows.extend(wrap_spans(&[span(l1, Style::Attachment)], WRAP_WIDTH));
        rows.extend(wrap_spans(
            &[span(l2, Style::AttachmentPreview)],
            WRAP_WIDTH,
        ));
    }
    Some(AttachmentPart {
        rows,
        previews: list.len(),
    })
}

pub fn compute_reaction_part(msg: &Message) -> Vec<String> {
    let keys = match &msg.reactions {
        Some(k) if !k.is_empty() => k,
        _ => return Vec::new(),
    };
    let line = keys
        .iter()
        .map(|(k, c)| format!("[{k} {c}]"))
        .collect::<Vec<_>>()
        .join(" ");
    wrap_spans(&[span(line, Style::Reaction)], WRAP_WIDTH)
}

pub fn text_of_body(body: &Body) -> String {
    let mut s = String::new();
    for b in &body.blocks {
        if let Block::Text(spans) = b {
            for sp in spans {
                s.push_str(&sp.text);
            }
        }
    }
    s
}

fn is_js_ws(c: char) -> bool {
    matches!(
        c,
        '\u{0009}'..='\u{000D}'
            | ' '
            | '\u{00A0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200A}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202F}'
            | '\u{205F}'
            | '\u{3000}'
            | '\u{FEFF}'
    )
}

/// Equivalent to `raw.replace(/\s+/g, ' ').trim()` in JS.
pub fn normalize_ws(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for c in raw.chars() {
        if is_js_ws(c) {
            if !out.is_empty() && !out.ends_with(' ') {
                out.push(' ');
            }
        } else {
            out.push(c);
        }
    }
    while out.ends_with(' ') {
        out.pop();
    }
    out
}

pub fn preview_text(msg: &Message, body: &Body) -> String {
    let text_nonempty = msg.text.as_ref().map(|t| !t.is_empty()).unwrap_or(false);
    let raw = match msg.kind {
        Kind::Code => {
            if text_nonempty {
                text_of_body(body)
            } else if let Some(c) = &msg.code {
                format!(
                    "code({}): {}",
                    c.lang,
                    c.source.split('\n').next().unwrap_or("")
                )
            } else {
                String::new()
            }
        }
        Kind::Embed => {
            if let Some(e) = &msg.embed {
                let mut s = e.title.clone();
                if let Some(d) = &e.description {
                    if !d.is_empty() {
                        s.push_str(" — ");
                        s.push_str(d);
                    }
                }
                s
            } else {
                String::new()
            }
        }
        Kind::Attachment => {
            if text_nonempty {
                text_of_body(body)
            } else if let Some(list) = &msg.attachments {
                list.first().map(|a| a.name.clone()).unwrap_or_default()
            } else {
                String::new()
            }
        }
        _ => text_of_body(body),
    };
    normalize_ws(&raw)
}

pub fn reply_line_for(handle: &str, preview_normalized: &str) -> String {
    let snippet = clip_row(preview_normalized, REPLY_SNIPPET_CELLS).text;
    format!("↳ @{handle}: \"{snippet}\"")
}

#[allow(clippy::too_many_arguments)]
pub fn body_from_parts(
    body: &Body,
    embed_part: Option<&EmbedPart>,
    attachment_part: Option<&AttachmentPart>,
    reaction_rows: &[String],
    reply_line: Option<&str>,
    msg: &Message,
    meta: &Meta,
) -> Vec<String> {
    let mut rows = Vec::new();
    if let Some(rl) = reply_line {
        rows.extend(wrap_spans(&[span(rl, Style::Reply)], WRAP_WIDTH));
    }
    rows.push(header_row(msg, meta));
    for b in &body.blocks {
        match b {
            Block::Text(spans) => rows.extend(wrap_spans(spans, WRAP_WIDTH)),
            Block::Code { lang, lines } => {
                rows.push(format!("┌─ code:{} ({} lines)", lang, lines.len()));
                for (i, line_spans) in lines.iter().enumerate() {
                    let mut combined = Vec::with_capacity(1 + line_spans.len());
                    combined.push(span(format!("▏{:>3} ", i + 1), Style::CodeGutter));
                    combined.extend(line_spans.iter().cloned());
                    rows.extend(wrap_spans(&combined, WRAP_WIDTH));
                }
                rows.push("└─ end code".to_string());
            }
        }
    }
    if let Some(e) = embed_part {
        rows.extend(e.rows.iter().cloned());
    }
    if let Some(a) = attachment_part {
        rows.extend(a.rows.iter().cloned());
    }
    rows.extend(reaction_rows.iter().cloned());
    rows
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub code_lines: u64,
    pub tokens: u64,
    pub embeds: u64,
    pub attachments: u64,
    pub reaction_types: u64,
    pub reaction_total: u64,
    pub replies: u64,
    pub mentions: u64,
}

impl Counts {
    pub fn add(&mut self, c: &Counts) {
        self.code_lines += c.code_lines;
        self.tokens += c.tokens;
        self.embeds += c.embeds;
        self.attachments += c.attachments;
        self.reaction_types += c.reaction_types;
        self.reaction_total += c.reaction_total;
        self.replies += c.replies;
        self.mentions += c.mentions;
    }
}

pub fn counts_for(msg: &Message, body: &Body) -> Counts {
    let (reaction_types, reaction_total) = match &msg.reactions {
        Some(k) => (k.len() as u64, k.iter().map(|(_, c)| *c).sum::<u64>()),
        None => (0, 0),
    };
    Counts {
        code_lines: body.code_lines,
        tokens: body.token_count,
        embeds: if msg.embed.is_some() { 1 } else { 0 },
        attachments: msg
            .attachments
            .as_ref()
            .map(|a| a.len() as u64)
            .unwrap_or(0),
        reaction_types,
        reaction_total,
        replies: if msg.reply_to.is_some() { 1 } else { 0 },
        mentions: body.mentions,
    }
}

pub struct Analysed {
    pub body: Body,
    pub embed_part: Option<EmbedPart>,
    pub attachment_part: Option<AttachmentPart>,
    pub reaction_rows: Vec<String>,
    pub rows: Vec<String>,
    pub counts: Counts,
}

pub fn analyse_message(msg: &Message, meta: &Meta, reply_line: Option<&str>) -> Analysed {
    let body = build_body(msg, meta);
    let embed_part = compute_embed_part(msg);
    let attachment_part = compute_attachment_part(msg);
    let reaction_rows = compute_reaction_part(msg);
    let rows = body_from_parts(
        &body,
        embed_part.as_ref(),
        attachment_part.as_ref(),
        &reaction_rows,
        reply_line,
        msg,
        meta,
    );
    let counts = counts_for(msg, &body);
    Analysed {
        body,
        embed_part,
        attachment_part,
        reaction_rows,
        rows,
        counts,
    }
}

// ---------- lean row-height counter (mirrors shared/rowheight.mjs) ----------
struct LineCounter {
    width: u32,
    lines: u64,
    w: u32,
    has_chars: bool,
}

impl LineCounter {
    fn new(width: u32) -> Self {
        Self {
            width,
            lines: 0,
            w: 0,
            has_chars: false,
        }
    }
    fn flush(&mut self) {
        self.lines += 1;
        self.w = 0;
        self.has_chars = false;
    }
    fn feed_spans(&mut self, spans: &[Span]) {
        for sp in spans {
            self.feed_text(&sp.text);
        }
    }
    fn feed_text(&mut self, text: &str) {
        let chars: Vec<char> = text.chars().collect();
        let n = chars.len();
        let mut i = 0usize;
        while i < n {
            let ch = chars[i];
            if ch == '\n' {
                self.flush();
                i += 1;
                continue;
            }
            if ch == ' ' {
                if self.w > 0 {
                    if self.w < self.width {
                        self.w += 1;
                        self.has_chars = true;
                    } else {
                        self.flush();
                    }
                }
                i += 1;
                continue;
            }
            let mut j = i + 1;
            while j < n && chars[j] != '\n' && chars[j] != ' ' {
                j += 1;
            }
            let mut ww = 0u32;
            for &c in &chars[i..j] {
                ww += char_width(c);
            }
            if self.w > 0 && self.w + ww > self.width {
                self.flush();
            }
            for &c in &chars[i..j] {
                let cw = char_width(c);
                if self.w + cw > self.width {
                    self.flush();
                }
                self.w += cw;
                self.has_chars = true;
            }
            i = j;
        }
    }
    fn finish(mut self) -> u64 {
        if self.has_chars || self.lines == 0 {
            self.lines += 1;
        }
        self.lines
    }
}

fn wrapped_count(spans: &[Span]) -> u64 {
    let mut c = LineCounter::new(WRAP_WIDTH);
    c.feed_spans(spans);
    c.finish()
}

/// Row count identical to the full renderer but without materializing display rows.
pub fn row_count_lean(msg: &Message, meta: &Meta) -> u64 {
    let mut total = 0u64;
    if msg.reply_to.is_some() {
        total += 1;
    }
    total += 1; // header
    let text_nonempty = msg.text.as_ref().map(|t| !t.is_empty()).unwrap_or(false);
    if msg.kind == Kind::Code {
        if text_nonempty {
            total += wrapped_count(&inline_spans(msg.text.as_ref().unwrap(), meta));
        }
        if let Some(CodeBlock { lang, source }) = &msg.code {
            let lines: Vec<&str> = source.split('\n').collect();
            total += 2;
            for (i, ln) in lines.iter().enumerate() {
                let mut spans = vec![span(format!("▏{:>3} ", i + 1), Style::CodeGutter)];
                spans.extend(highlight_line(ln, lang));
                total += wrapped_count(&spans);
            }
        }
    } else if text_nonempty {
        total += wrapped_count(&inline_spans(msg.text.as_ref().unwrap(), meta));
    }
    if let Some(e) = &msg.embed {
        total += wrapped_count(&[span(format!("╭─ embed: {}", e.title), Style::EmbedTitle)]);
        if let Some(d) = &e.description {
            if !d.is_empty() {
                total += wrapped_count(&[span(d.clone(), Style::EmbedDesc)]);
            }
        }
        if let Some(fields) = &e.fields {
            for f in fields {
                total += wrapped_count(&[
                    span(format!("│ {}: ", f.name), Style::EmbedField),
                    span(f.value.clone(), Style::EmbedValue),
                ]);
            }
        }
        let footer_line = match &e.footer {
            Some(f) if !f.is_empty() => format!("╰─ {f}"),
            _ => "╰─".to_string(),
        };
        total += wrapped_count(&[span(footer_line, Style::EmbedFooter)]);
    }
    if let Some(list) = &msg.attachments {
        for a in list {
            let (l1, l2) = attachment_lines(a);
            total += wrapped_count(&[span(l1, Style::Attachment)]);
            total += wrapped_count(&[span(l2, Style::AttachmentPreview)]);
        }
    }
    if let Some(keys) = &msg.reactions {
        if !keys.is_empty() {
            let line = keys
                .iter()
                .map(|(k, c)| format!("[{k} {c}]"))
                .collect::<Vec<_>>()
                .join(" ");
            total += wrapped_count(&[span(line, Style::Reaction)]);
        }
    }
    total
}

pub struct MetricsInput<'a> {
    pub channel: &'a str,
    pub scroll_line: i64,
    pub rows: usize,
    pub cols: i64,
    pub total_rows: u32,
    pub channel_messages: usize,
    pub clipped_rows: u32,
    pub max_row_cells: u32,
    pub text: &'a str,
    pub digest: &'a str,
    pub counts: Counts,
}

/// Canonical compact metrics JSON with the same key order as makeMetrics()/JSON.stringify().
pub fn metrics_json(m: &MetricsInput) -> String {
    let text_chars = m.text.chars().count();
    let text_bytes = m.text.len();
    let first_line = m.scroll_line;
    let last_line = m.scroll_line + m.rows as i64 - 1;
    let c = &m.counts;
    format!(
        "{{\"channel\":\"{}\",\"scrollLine\":{},\"rows\":{},\"cols\":{},\"totalRows\":{},\"channelMessages\":{},\"firstLine\":{},\"lastLine\":{},\"clippedRows\":{},\"maxRowCells\":{},\"textChars\":{},\"textBytes\":{},\"digest\":\"{}\",\"counts\":{{\"codeLines\":{},\"tokens\":{},\"embeds\":{},\"attachments\":{},\"reactionTypes\":{},\"reactionTotal\":{},\"replies\":{},\"mentions\":{}}}}}",
        m.channel,
        m.scroll_line,
        m.rows,
        m.cols,
        m.total_rows,
        m.channel_messages,
        first_line,
        last_line,
        m.clipped_rows,
        m.max_row_cells,
        text_chars,
        text_bytes,
        m.digest,
        c.code_lines,
        c.tokens,
        c.embeds,
        c.attachments,
        c.reaction_types,
        c.reaction_total,
        c.replies,
        c.mentions
    )
}
