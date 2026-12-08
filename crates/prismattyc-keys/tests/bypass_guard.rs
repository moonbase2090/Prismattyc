//! Bypass guard: no key handler may match keys outside the keymap.
//!
//! The scan reads every crate's sources (comments, strings and test code
//! removed) and fails on key matching in any function that the allowlist does
//! not name. The allowlist gives a reason per entry: permanent entries are
//! translation or event conversion, not bindings; temporary entries are
//! handlers that later slices move onto the keymap. A stale entry fails too,
//! so the list only shrinks as handlers move.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

/// Text that means "this code matches a key".
const PATTERNS: &[&str] = &[
    "NamedKey::",
    "Key::Character",
    "Key::Named",
    "KeyCode::",
    "PhysicalKey",
    "logical_key",
    "physical_key",
    "key_without_modifiers",
    "frame::Key",
    "event.text",
    "DETACH_PREFIX",
    // Modifier checks: chords and pointer gestures alike.
    "shift_key()",
    "control_key()",
    "alt_key()",
    "super_key()",
];

/// One place where code matches a key.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Hit {
    file: String,
    function: String,
    line: usize,
    pattern: &'static str,
}

/// Remove comments, string and char literals, keeping line breaks so line
/// numbers stay right.
fn strip(source: &str) -> String {
    let bytes = source.as_bytes();
    let mut out = String::with_capacity(source.len());
    let mut i = 0;
    let keep_newlines = |text: &[u8], out: &mut String| {
        for &b in text {
            if b == b'\n' {
                out.push('\n');
            }
        }
    };
    while i < bytes.len() {
        let rest = &bytes[i..];
        if rest.starts_with(b"//") {
            let end = rest.iter().position(|&b| b == b'\n').unwrap_or(rest.len());
            i += end;
        } else if rest.starts_with(b"/*") {
            let mut depth = 0;
            let mut j = 0;
            while j < rest.len() {
                if rest[j..].starts_with(b"/*") {
                    depth += 1;
                    j += 2;
                } else if rest[j..].starts_with(b"*/") {
                    depth -= 1;
                    j += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    j += 1;
                }
            }
            keep_newlines(&rest[..j.min(rest.len())], &mut out);
            i += j;
        } else if rest.starts_with(b"r#\"")
            || rest.starts_with(b"r\"")
            || rest.starts_with(b"br\"")
            || rest.starts_with(b"br#\"")
        {
            let start = rest.iter().position(|&b| b == b'"').unwrap();
            let hashes = rest[..start].iter().filter(|&&b| b == b'#').count();
            let mut close = vec![b'"'];
            close.extend(std::iter::repeat_n(b'#', hashes));
            let body = &rest[start + 1..];
            let end = body
                .windows(close.len())
                .position(|w| w == close.as_slice())
                .map_or(body.len(), |p| p + close.len());
            keep_newlines(&rest[..start + 1 + end], &mut out);
            out.push_str("\"\"");
            i += start + 1 + end;
        } else if rest[0] == b'"' {
            let mut j = 1;
            while j < rest.len() && rest[j] != b'"' {
                j += if rest[j] == b'\\' { 2 } else { 1 };
            }
            keep_newlines(&rest[..j.min(rest.len())], &mut out);
            out.push_str("\"\"");
            i += j + 1;
        } else if rest[0] == b'\'' {
            // A char literal ('x', '\n', '\u{..}'); a lifetime has no closing quote.
            let close = if rest.get(1) == Some(&b'\\') {
                rest.iter().skip(2).position(|&b| b == b'\'').map(|p| p + 2)
            } else if rest.len() > 2 && rest[2] == b'\'' {
                Some(2)
            } else {
                let ch_len = std::str::from_utf8(&rest[1..rest.len().min(5)])
                    .ok()
                    .and_then(|s| s.chars().next())
                    .map_or(0, char::len_utf8);
                (rest.get(1 + ch_len) == Some(&b'\'')).then_some(1 + ch_len)
            };
            match close {
                Some(end) => {
                    out.push_str("' '");
                    i += end + 1;
                }
                None => {
                    out.push('\'');
                    i += 1;
                }
            }
        } else {
            let ch = source[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

/// True when position `i` starts a `use` declaration (optionally `pub`).
fn line_is_use(code: &str, i: usize) -> bool {
    let line_start = code[..i].rfind('\n').map_or(0, |p| p + 1);
    let prefix = code[line_start..i].trim();
    code[i..].starts_with("use ")
        && (prefix.is_empty() || prefix == "pub" || prefix.starts_with("pub("))
}

fn is_ident(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Find hits in one file, naming the innermost enclosing function. Code under
/// `#[cfg(test)]` or `#[cfg(all(test, ...))]` is skipped.
fn scan_source(file: &str, source: &str) -> Vec<Hit> {
    let code = strip(source);
    let bytes = code.as_bytes();
    let mut hits = Vec::new();
    // Stack of (function name, brace depth at which its body opened).
    let mut functions: Vec<(String, usize)> = Vec::new();
    let mut pending_fn: Option<String> = None;
    let mut test_skip: Option<usize> = None;
    let mut pending_test = false;
    let mut depth = 0usize;
    let mut line = 1usize;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\n' {
            line += 1;
            i += 1;
            continue;
        }
        if code[i..].starts_with("#[cfg(test)]") || code[i..].starts_with("#[cfg(all(test,") {
            pending_test = true;
            i += code[i..].find(']').map_or(1, |end| end + 1);
            continue;
        }
        if b == b'{' {
            depth += 1;
            if pending_test && test_skip.is_none() {
                test_skip = Some(depth);
            }
            pending_test = false;
            if let Some(name) = pending_fn.take() {
                functions.push((name, depth));
            }
            i += 1;
            continue;
        }
        if b == b'}' {
            if functions.last().is_some_and(|(_, d)| *d == depth) {
                functions.pop();
            }
            if test_skip == Some(depth) {
                test_skip = None;
            }
            depth = depth.saturating_sub(1);
            i += 1;
            continue;
        }
        if b == b';' {
            pending_test = false;
            pending_fn = None;
        }
        let word_start = i == 0 || !is_ident(bytes[i - 1]);
        if word_start && code[i..].starts_with("fn ") {
            let rest = &code[i + 3..];
            let name: String = rest
                .trim_start()
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect();
            if !name.is_empty() {
                pending_fn = Some(name);
            }
        }
        if b == b'u' && word_start && line_is_use(&code, i) {
            // `use` declarations name types; they match no keys.
            let end = code[i..].find(';').map_or(code.len(), |p| i + p);
            line += code[i..end].matches('\n').count();
            i = end;
            continue;
        }
        // A test-only item's signature is test code too.
        if test_skip.is_none() && !pending_test {
            for pattern in PATTERNS {
                if word_start && code[i..].starts_with(pattern) {
                    // A parameter type belongs to the function it declares.
                    let function = pending_fn
                        .clone()
                        .or_else(|| functions.last().map(|(name, _)| name.clone()))
                        .unwrap_or_else(|| "<item>".to_string());
                    hits.push(Hit {
                        file: file.to_string(),
                        function,
                        line,
                        pattern,
                    });
                }
            }
        }
        i += code[i..].chars().next().map_or(1, char::len_utf8);
    }
    hits
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("workspace root")
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

/// Every hit in the workspace, outside the keymap crate and test files.
fn scan_workspace() -> Vec<Hit> {
    let root = workspace_root();
    let mut files = Vec::new();
    for entry in fs::read_dir(root.join("crates"))
        .expect("crates dir")
        .flatten()
    {
        let src = entry.path().join("src");
        if entry.file_name() != "prismattyc-keys" && src.is_dir() {
            rust_files(&src, &mut files);
        }
    }
    files.sort();
    let mut hits = Vec::new();
    for path in files {
        let rel = path
            .strip_prefix(&root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        let name = path.file_name().unwrap().to_string_lossy();
        if name.ends_with("_tests.rs") || name == "tests.rs" {
            continue;
        }
        let source = fs::read_to_string(&path).unwrap();
        hits.extend(scan_source(&rel, &source));
    }
    hits
}

/// One allowlist line: file, function (`*` for the whole file), kind, reason.
#[derive(Debug)]
struct Allowed {
    file: String,
    function: String,
    kind: String,
    reason: String,
}

fn allowlist() -> Vec<Allowed> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("keys-allowlist.txt");
    let text = fs::read_to_string(path).expect("keys-allowlist.txt");
    text.lines()
        .filter(|line| !line.trim().is_empty() && !line.starts_with('#'))
        .map(|line| {
            let parts: Vec<&str> = line.split('\t').collect();
            assert_eq!(
                parts.len(),
                4,
                "allowlist line needs 4 tab-separated fields: {line}"
            );
            Allowed {
                file: parts[0].to_string(),
                function: parts[1].to_string(),
                kind: parts[2].to_string(),
                reason: parts[3].to_string(),
            }
        })
        .collect()
}

fn allows(entry: &Allowed, hit: &Hit) -> bool {
    entry.file == hit.file && (entry.function == "*" || entry.function == hit.function)
}

#[test]
fn no_key_handler_bypasses_the_keymap() {
    let hits = scan_workspace();
    let allowed = allowlist();
    for entry in &allowed {
        assert!(
            matches!(entry.kind.as_str(), "permanent" | "temporary"),
            "allowlist kind must be permanent or temporary: {entry:?}"
        );
        assert!(
            entry.reason.len() >= 12,
            "allowlist entry needs a reason: {entry:?}"
        );
    }
    let bypasses: Vec<String> = hits
        .iter()
        .filter(|hit| !allowed.iter().any(|entry| allows(entry, hit)))
        .map(|hit| {
            format!(
                "{}:{} in {} matches keys ({})",
                hit.file, hit.line, hit.function, hit.pattern
            )
        })
        .collect();
    assert!(
        bypasses.is_empty(),
        "key handling outside the keymap; route it through prismattyc-keys or add a reasoned allowlist entry:\n{}",
        bypasses.join("\n")
    );
    let stale: Vec<String> = allowed
        .iter()
        .filter(|entry| !hits.iter().any(|hit| allows(entry, hit)))
        .map(|entry| format!("{}\t{}", entry.file, entry.function))
        .collect();
    assert!(
        stale.is_empty(),
        "allowlist entries with no key handling left; remove them:\n{}",
        stale.join("\n")
    );
}

#[test]
fn the_scan_finds_each_pattern_and_ignores_comments_strings_and_tests() {
    let mut fixture = String::new();
    for (index, pattern) in PATTERNS.iter().enumerate() {
        fixture.push_str(&format!("fn handler_{index}() {{ let _ = {pattern}; }}\n"));
    }
    fixture.push_str("fn quiet() {\n    // NamedKey::Enter in a comment\n    let s = \"KeyCode::KeyA in a string\";\n    let c = '{';\n}\n");
    fixture.push_str("#[cfg(test)]\nmod tests {\n    fn t() { let _ = NamedKey::Enter; }\n}\n");
    fixture.push_str(
        "#[cfg(all(test, target_os = \"linux\"))]\nfn linux_only() { let _ = NamedKey::Enter; }\n",
    );
    fixture.push_str("#[cfg(test)]\nfn signature_only(key: PhysicalKey) {}\n");
    let hits = scan_source("fixture.rs", &fixture);
    let found: BTreeSet<&str> = hits.iter().map(|hit| hit.pattern).collect();
    assert_eq!(
        found,
        PATTERNS.iter().copied().collect(),
        "every pattern is caught"
    );
    for (index, pattern) in PATTERNS.iter().enumerate() {
        assert!(
            hits.iter()
                .any(|hit| hit.pattern == *pattern && hit.function == format!("handler_{index}")),
            "{pattern} is attributed to its function"
        );
    }
    assert!(
        hits.iter()
            .all(|hit| !["quiet", "t", "linux_only", "signature_only"]
                .contains(&hit.function.as_str())),
        "comments, strings and test code are skipped: {hits:?}"
    );
    // The allowlist logic: an entry for the function lets it through, and
    // an entry for another function does not.
    let hit = &hits[0];
    let entry = |function: &str| Allowed {
        file: "fixture.rs".into(),
        function: function.into(),
        kind: "temporary".into(),
        reason: "fixture entry for the self-test".into(),
    };
    assert!(allows(&entry("handler_0"), hit));
    assert!(allows(&entry("*"), hit));
    assert!(!allows(&entry("handler_1"), hit));
}

/// Print allowlist lines for the current hits (run with --ignored to seed or
/// review the list).
#[test]
#[ignore]
fn print_current_hits() {
    let mut seen = BTreeSet::new();
    for hit in scan_workspace() {
        if seen.insert((hit.file.clone(), hit.function.clone())) {
            println!("{}\t{}", hit.file, hit.function);
        }
    }
}
