//! Smart content classification, secret detection/redaction, color parsing,
//! and optional local Ollama tagging via minimal std::net HTTP.

use crate::config::Config;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::path::Path;
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct Classification {
    pub tag: String,
    pub is_secret: bool,
    pub redacted_text: String,
}

pub fn classify(kind: &str, content: &str, preview: &str) -> Classification {
    if kind == "image" {
        return Classification {
            tag: "Image".to_string(),
            is_secret: false,
            redacted_text: String::new(),
        };
    }
    if kind == "files" {
        return Classification {
            tag: "File Path".to_string(),
            is_secret: false,
            redacted_text: content.to_string(),
        };
    }

    let text = if content.is_empty() { preview } else { content };
    let trimmed = text.trim();

    let (is_secret, reasons, redacted) = scan_secrets(text);

    let tag = if is_secret && reasons.iter().any(|r| *r != "email") {
        "Secret"
    } else if is_color_string(trimmed) {
        "Color"
    } else if is_json(trimmed) {
        "JSON"
    } else if is_url(trimmed) {
        "URL"
    } else if is_email(trimmed) && trimmed.lines().count() <= 2 && trimmed.len() <= 120 {
        "Email"
    } else if is_command(trimmed) {
        "Command"
    } else if is_code(trimmed) {
        "Code"
    } else if is_file_path(trimmed) {
        "File Path"
    } else {
        "Plain Text"
    };

    Classification {
        tag: tag.to_string(),
        is_secret,
        redacted_text: redacted,
    }
}

pub fn is_color_string(s: &str) -> bool {
    let s = s.trim();
    if let Some(hex) = s.strip_prefix('#') {
        return matches!(hex.len(), 3 | 4 | 6 | 8) && hex.chars().all(|c| c.is_ascii_hexdigit());
    }
    let lower = s.to_ascii_lowercase();
    if (lower.starts_with("rgb(") || lower.starts_with("rgba(") || lower.starts_with("hsl(") || lower.starts_with("hsla("))
        && lower.ends_with(')')
        && lower.len() <= 48
    {
        return true;
    }
    false
}

fn is_json(s: &str) -> bool {
    if s.len() < 2 {
        return false;
    }
    let looks = (s.starts_with('{') && s.ends_with('}')) || (s.starts_with('[') && s.ends_with(']'));
    if !looks || s.len() > 250_000 {
        return false;
    }
    serde_json::from_str::<serde_json::Value>(s).is_ok()
}

fn is_url(s: &str) -> bool {
    if s.lines().count() != 1 || s.contains(' ') {
        return false;
    }
    let l = s.to_ascii_lowercase();
    (l.starts_with("http://") || l.starts_with("https://") || l.starts_with("ftp://")) && s.len() > 10
}

fn is_email(s: &str) -> bool {
    let mut parts = s.split('@');
    let Some(local) = parts.next() else { return false };
    let Some(domain) = parts.next() else { return false };
    if parts.next().is_some() || local.is_empty() || domain.is_empty() {
        return false;
    }
    if local.contains(' ') || domain.contains(' ') {
        return false;
    }
    if let Some((_, tld)) = domain.rsplit_once('.') {
        tld.len() >= 2 && tld.chars().all(|c| c.is_ascii_alphabetic())
    } else {
        false
    }
}

fn is_command(s: &str) -> bool {
    if s.lines().count() > 4 {
        return false;
    }
    let first = s.trim_start_matches("$ ").trim_start_matches("> ").trim_start();
    let prefixes = [
        "git ", "cargo ", "npm ", "npx ", "pnpm ", "yarn ", "python ", "pip ", "docker ",
        "kubectl ", "curl ", "ssh ", "scp ", "cd ", "ls ", "dir ", "winget ", "choco ",
        "powershell ", "pwsh ", "ffmpeg ", "node ", "deno ", "bun ", "dotnet ", "go ",
    ];
    prefixes.iter().any(|p| first.starts_with(p))
}

fn is_code(s: &str) -> bool {
    let hints = [
        "fn ", "pub fn ", "struct ", "impl ", "def ", "class ", "import ", "from ",
        "function ", "const ", "let ", "var ", "#include", "SELECT ", "INSERT ",
        "UPDATE ", "DELETE ", "CREATE TABLE", "=>", "->", "public ", "private ",
        "async ", "await ", "return ", "export ", "interface ", "package ",
        "<div", "<html", "<script", "console.log", "println!",
    ];
    let mut score = 0;
    for h in hints {
        if s.contains(h) {
            score += 1;
        }
    }
    if score >= 2 {
        return true;
    }
    score == 1 && (s.contains('{') || s.contains(';') || s.lines().count() >= 2)
}

fn is_file_path(s: &str) -> bool {
    if s.lines().count() != 1 || s.len() > 260 {
        return false;
    }
    let bytes = s.as_bytes();
    let win_abs = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/');
    let unc = s.starts_with("\\\\");
    if win_abs || unc {
        return true;
    }
    if s.len() > 3 && (s.contains('\\') || s.contains('/')) && Path::new(s).exists() {
        return true;
    }
    false
}

pub fn scan_secrets(text: &str) -> (bool, Vec<&'static str>, String) {
    if text.is_empty() {
        return (false, Vec::new(), String::new());
    }
    let mut reasons = Vec::new();
    let mut redacted = text.to_string();

    // Known API key prefixes
    let prefixes = [
        ("sk_live_", 16, "API Key"),
        ("sk_test_", 16, "API Key"),
        ("sk-proj-", 16, "API Key"),
        ("sk-", 20, "API Key"),
        ("ghp_", 20, "GitHub Token"),
        ("gho_", 20, "GitHub Token"),
        ("github_pat_", 20, "GitHub Token"),
        ("AKIA", 16, "AWS Key"),
        ("xoxb-", 16, "Slack Token"),
        ("xoxp-", 16, "Slack Token"),
        ("AIza", 30, "Google API Key"),
    ];
    for (pref, min_tail, label) in prefixes {
        if let Some(new_text) = redact_prefixed_token(&redacted, pref, min_tail) {
            if !reasons.contains(&label) {
                reasons.push(label);
            }
            redacted = new_text;
        }
    }

    // Private key block
    if redacted.contains("-----BEGIN ") && redacted.contains("PRIVATE KEY-----") {
        reasons.push("Private Key");
        redacted = "[REDACTED PRIVATE KEY]".to_string();
    }

    // JWT token (eyJ... . eyJ... . sig)
    if let Some(new_text) = redact_jwt(&redacted) {
        if !reasons.contains(&"JWT") {
            reasons.push("JWT");
        }
        redacted = new_text;
    }

    // Key=value secret assignments
    if let Some(new_text) = redact_kv_secrets(&redacted) {
        if !reasons.contains(&"Password") {
            reasons.push("Password");
        }
        redacted = new_text;
    }

    // SSN pattern: DDD-DD-DDDD
    if let Some(new_text) = redact_ssn(&redacted) {
        if !reasons.contains(&"SSN") {
            reasons.push("SSN");
        }
        redacted = new_text;
    }

    // Credit card: 16 digits grouped by 4
    if let Some(new_text) = redact_card(&redacted) {
        if !reasons.contains(&"Card") {
            reasons.push("Card");
        }
        redacted = new_text;
    }

    // Email detection (flag without treating plain emails as secrets)
    if contains_email(text) && !reasons.contains(&"email") {
        reasons.push("email");
    }

    let is_secret = reasons.iter().any(|r| *r != "email");
    (is_secret, reasons, redacted)
}

fn redact_prefixed_token(input: &str, prefix: &str, min_tail: usize) -> Option<String> {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    let mut changed = false;
    while let Some(idx) = rest.find(prefix) {
        out.push_str(&rest[..idx]);
        let after = &rest[idx + prefix.len()..];
        let tail_len = after
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-')
            .count();
        if tail_len >= min_tail {
            out.push_str("[REDACTED]");
            rest = &after[tail_len..];
            changed = true;
        } else {
            out.push_str(prefix);
            rest = after;
        }
    }
    if changed {
        out.push_str(rest);
        Some(out)
    } else {
        None
    }
}

fn redact_jwt(input: &str) -> Option<String> {
    if !input.contains("eyJ") {
        return None;
    }
    let mut changed = false;
    let mut out = String::with_capacity(input.len());
    for word in input.split_inclusive(|c: char| c.is_whitespace() || c == '"' || c == '\'') {
        let trimmed = word.trim_end_matches(|c: char| c.is_whitespace() || c == '"' || c == '\'');
        let suffix = &word[trimmed.len()..];
        let dots = trimmed.matches('.').count();
        if trimmed.starts_with("eyJ") && dots == 2 && trimmed.len() >= 40 {
            out.push_str("[REDACTED_JWT]");
            out.push_str(suffix);
            changed = true;
        } else {
            out.push_str(word);
        }
    }
    if changed { Some(out) } else { None }
}

fn redact_kv_secrets(input: &str) -> Option<String> {
    let keys = ["password", "passwd", "pwd", "secret", "api_key", "api-key", "access_token", "auth_token"];
    let mut changed = false;
    let mut out = Vec::new();
    for line in input.lines() {
        let lower = line.to_ascii_lowercase();
        let mut line_out = line.to_string();
        for key in keys {
            if let Some(kpos) = lower.find(key) {
                let after_key = &line[kpos + key.len()..];
                let ws = after_key.len() - after_key.trim_start().len();
                let sep_part = &after_key[ws..];
                if let Some(val_part) = sep_part.strip_prefix('=').or_else(|| sep_part.strip_prefix(':')) {
                    let val_ws = val_part.len() - val_part.trim_start().len();
                    let val = val_part[val_ws..].trim();
                    if !val.is_empty() && !val.starts_with("[REDACTED]") {
                        let cut = kpos + key.len() + ws + 1 + val_ws;
                        line_out = format!("{}[REDACTED]", &line[..cut]);
                        changed = true;
                        break;
                    }
                }
            }
        }
        out.push(line_out);
    }
    if changed {
        Some(out.join("\n"))
    } else {
        None
    }
}

fn redact_ssn(input: &str) -> Option<String> {
    let b = input.as_bytes();
    if b.len() < 11 {
        return None;
    }
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    let mut changed = false;
    while i < b.len() {
        if i + 11 <= b.len()
            && b[i..i + 3].iter().all(|c| c.is_ascii_digit())
            && b[i + 3] == b'-'
            && b[i + 4..i + 6].iter().all(|c| c.is_ascii_digit())
            && b[i + 6] == b'-'
            && b[i + 7..i + 11].iter().all(|c| c.is_ascii_digit())
            && (i == 0 || !b[i - 1].is_ascii_digit())
            && (i + 11 == b.len() || !b[i + 11].is_ascii_digit())
        {
            out.push_str("[REDACTED]");
            i += 11;
            changed = true;
        } else {
            let ch = input[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    if changed { Some(out) } else { None }
}

fn redact_card(input: &str) -> Option<String> {
    let b = input.as_bytes();
    if b.len() < 19 {
        return None;
    }
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    let mut changed = false;
    while i < b.len() {
        if i + 19 <= b.len() {
            let sep = b[i + 4];
            if (sep == b'-' || sep == b' ')
                && b[i + 9] == sep
                && b[i + 14] == sep
                && b[i..i + 4].iter().all(|c| c.is_ascii_digit())
                && b[i + 5..i + 9].iter().all(|c| c.is_ascii_digit())
                && b[i + 10..i + 14].iter().all(|c| c.is_ascii_digit())
                && b[i + 15..i + 19].iter().all(|c| c.is_ascii_digit())
                && (i == 0 || !b[i - 1].is_ascii_digit())
                && (i + 19 == b.len() || !b[i + 19].is_ascii_digit())
            {
                out.push_str("[REDACTED]");
                i += 19;
                changed = true;
                continue;
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    if changed { Some(out) } else { None }
}

fn contains_email(text: &str) -> bool {
    for tok in text.split_whitespace() {
        let cleaned = tok.trim_matches(|c: char| matches!(c, '<' | '>' | '"' | '\'' | '(' | ')' | ',' | ';' | ':'));
        if is_email(cleaned) {
            return true;
        }
    }
    false
}

/// Optional local Ollama tagging using a tiny raw HTTP/1.1 request (no reqwest/hyper bloat).
pub fn ollama_tag(kind: &str, preview: &str, cfg: &Config) -> Option<String> {
    if !cfg.ollama_enabled {
        return None;
    }
    let url = cfg.ollama_url.trim().trim_end_matches('/');
    let stripped = url.strip_prefix("http://")?;
    let (host_port, base_path) = match stripped.find('/') {
        Some(idx) => (&stripped[..idx], &stripped[idx..]),
        None => (stripped, ""),
    };
    let host_port_full = if host_port.contains(':') {
        host_port.to_string()
    } else {
        format!("{host_port}:80")
    };
    let addr: SocketAddr = host_port_full.to_socket_addrs().ok()?.next()?;
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(900)).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(4)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));

    let snippet: String = preview.chars().take(300).collect();
    let prompt = format!(
        "Classify this clipboard item into exactly one tag from: Code, JSON, URL, Email, Color, Command, File Path, Secret, Image, Plain Text.\nType: {kind}\nPreview: {snippet}\nReply with ONLY the tag name."
    );
    let body = serde_json::json!({
        "model": cfg.ollama_model,
        "prompt": prompt,
        "stream": false
    })
    .to_string();

    let req = format!(
        "POST {base_path}/api/generate HTTP/1.1\r\nHost: {host_port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(req.as_bytes()).ok()?;

    let mut resp = String::new();
    let _ = stream.read_to_string(&mut resp);
    let (_, body_part) = resp.split_once("\r\n\r\n")?;
    let v: serde_json::Value = serde_json::from_str(body_part.trim()).ok()?;
    let raw = v.get("response")?.as_str()?.trim().to_ascii_lowercase();

    let valid = [
        "Code", "JSON", "URL", "Email", "Color", "Command", "File Path", "Secret", "Image", "Plain Text",
    ];
    for t in valid {
        if raw.contains(&t.to_ascii_lowercase()) {
            return Some(t.to_string());
        }
    }
    None
}
