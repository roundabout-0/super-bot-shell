use std::collections::HashSet;
use std::env;
use std::fs;
use std::path::Path;

const RUST_KEYWORDS: &[&str] = &[
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern",
    "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub",
    "ref", "return", "self", "Self", "static", "struct", "super", "trait", "true", "type",
    "unsafe", "use", "where", "while", "abstract", "become", "box", "do", "final", "macro",
    "override", "priv", "try", "typeof", "unsized", "virtual", "yield", "gen",
];

enum ModuleSelection {
    All,
    Include(HashSet<String>),
}

fn is_valid_module_ident(name: &str) -> bool {
    if RUST_KEYWORDS.contains(&name) {
        return false;
    }
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn parse_selection(manifest_dir: &Path) -> ModuleSelection {
    println!("cargo:rerun-if-env-changed=SUPER_BOT_MODULES");
    let config_path = manifest_dir.join(".modules.toml");
    println!("cargo:rerun-if-changed={}", config_path.display());

    // 1. Environment override takes precedence over .modules.toml
    if let Ok(raw) = env::var("SUPER_BOT_MODULES") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            if trimmed.eq_ignore_ascii_case("all") {
                return ModuleSelection::All;
            }
            if trimmed.eq_ignore_ascii_case("none") {
                return ModuleSelection::Include(HashSet::new());
            }
            let selected = trimmed
                .split(|c: char| c == ',' || c.is_whitespace())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect();
            return ModuleSelection::Include(selected);
        }
    }

    // 2. Fallback to .modules.toml managed by build.ps1 (fail closed on read/UTF-8 errors)
    let contents = match fs::read_to_string(&config_path) {
        Ok(c) => c,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return ModuleSelection::All,
        Err(err) => panic!("Failed to read {}: {err}", config_path.display()),
    };

    parse_modules_toml(&contents)
}

fn strip_inline_comment(line: &str) -> &str {
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;

    for (idx, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_double {
            match ch {
                '\\' => escaped = true,
                '"' => in_double = false,
                _ => {}
            }
        } else if in_single {
            if ch == '\'' {
                in_single = false;
            }
        } else {
            match ch {
                '"' => in_double = true,
                '\'' => in_single = true,
                '#' => return &line[..idx],
                _ => {}
            }
        }
    }

    line
}

fn parse_toml_string(raw: &str, context: &str) -> String {
    let s = raw.trim();
    if let Some(inner) = s.strip_prefix('"').and_then(|v| v.strip_suffix('"')) {
        if inner.contains('"') {
            panic!("Invalid .modules.toml {context}: unexpected quote inside string");
        }
        return inner.to_owned();
    }
    if let Some(inner) = s.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')) {
        if inner.contains('\'') {
            panic!("Invalid .modules.toml {context}: unexpected quote inside string");
        }
        return inner.to_owned();
    }
    panic!("Invalid .modules.toml {context}: expected quoted string, got '{s}'");
}

fn parse_modules_toml(contents: &str) -> ModuleSelection {
    let contents = contents.strip_prefix('\u{feff}').unwrap_or(contents);
    let mut mode = String::from("all");
    let mut modules = HashSet::new();
    let mut pending_modules: Option<String> = None;

    for raw_line in contents.lines() {
        let trimmed = strip_inline_comment(raw_line).trim();
        if trimmed.is_empty() {
            continue;
        }

        if let Some(ref mut buf) = pending_modules {
            buf.push(' ');
            buf.push_str(trimmed);
            if let Some(close) = buf.find(']') {
                let inner = buf[..close].trim();
                let trailing = buf[close + 1..].trim();
                if !trailing.is_empty() {
                    panic!("Invalid .modules.toml: unexpected trailing text '{trailing}' after modules array");
                }
                for item in inner.split(',') {
                    let item = item.trim();
                    if !item.is_empty() {
                        modules.insert(parse_toml_string(item, "modules entry"));
                    }
                }
                pending_modules = None;
            }
            continue;
        }

        let Some((raw_key, raw_val)) = trimmed.split_once('=') else {
            panic!("Invalid .modules.toml line (expected key = value): '{trimmed}'");
        };
        let key = raw_key.trim();
        let val = raw_val.trim();

        match key {
            "mode" => {
                mode = parse_toml_string(val, "mode").to_ascii_lowercase();
            }
            "modules" => {
                modules.clear();
                let Some(after_open) = val.strip_prefix('[') else {
                    panic!(
                        "Invalid .modules.toml modules value: expected array '[...]', got '{val}'"
                    );
                };
                if let Some(close) = after_open.find(']') {
                    let inner = after_open[..close].trim();
                    let trailing = after_open[close + 1..].trim();
                    if !trailing.is_empty() {
                        panic!("Invalid .modules.toml: unexpected trailing text '{trailing}' after modules array");
                    }
                    for item in inner.split(',') {
                        let item = item.trim();
                        if !item.is_empty() {
                            modules.insert(parse_toml_string(item, "modules entry"));
                        }
                    }
                } else {
                    pending_modules = Some(after_open.to_owned());
                }
            }
            other => {
                panic!("Unknown key '{other}' in .modules.toml (expected 'mode' or 'modules')");
            }
        }
    }

    if pending_modules.is_some() {
        panic!("Invalid .modules.toml: unclosed '[' in modules array");
    }

    match mode.as_str() {
        "all" => ModuleSelection::All,
        "include" => ModuleSelection::Include(modules),
        other => panic!("Invalid .modules.toml mode '{other}': expected 'all' or 'include'"),
    }
}

fn main() {
    let manifest_dir_str = env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR not set");
    let out_dir = env::var("OUT_DIR").expect("OUT_DIR not set");
    let manifest_dir = Path::new(&manifest_dir_str);

    let selection = parse_selection(manifest_dir);
    let modules_root = manifest_dir.join("src").join("modules");
    println!("cargo:rerun-if-changed={}", modules_root.display());

    let mut discovered: Vec<(String, String)> = Vec::new();
    let mut available_names: HashSet<String> = HashSet::new();

    if modules_root.is_dir() {
        let mut entries: Vec<_> = fs::read_dir(&modules_root)
            .expect("failed to read src/modules directory")
            .map(|res| res.expect("failed to read entry in src/modules"))
            .collect();

        entries.sort_by_key(|e| e.file_name());

        for entry in entries {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }

            let Some(name_os) = path.file_name() else {
                continue;
            };
            let name = name_os.to_string_lossy().into_owned();

            // Convention: 'commons' and directories prefixed with '_' or '.' are ignored
            // (matches build.ps1 and .gitignore).
            if name == "commons" || name.starts_with('_') || name.starts_with('.') {
                continue;
            }

            println!("cargo:rerun-if-changed={}", path.display());

            let mod_rs = path.join("mod.rs");
            if !mod_rs.is_file() {
                continue;
            }

            available_names.insert(name.clone());

            if let ModuleSelection::Include(ref allowed) = selection {
                if !allowed.contains(&name) {
                    continue;
                }
            }

            if !is_valid_module_ident(&name) {
                panic!(
                    "Invalid module folder name '{}': must be a valid non-keyword Rust identifier (e.g. voice_mod)",
                    name
                );
            }

            println!("cargo:rerun-if-changed={}", mod_rs.display());

            let mod_rs_str = mod_rs.to_str().unwrap_or_else(|| {
                panic!("Non-UTF-8 module path is unsupported: {}", mod_rs.display())
            });
            let normalized_path = if cfg!(windows) {
                mod_rs_str.replace('\\', "/").replace('"', "\\\"")
            } else {
                mod_rs_str.replace('\\', "\\\\").replace('"', "\\\"")
            };
            discovered.push((name, normalized_path));
        }
    }

    if let ModuleSelection::Include(ref allowed) = selection {
        let mut missing: Vec<&str> = allowed
            .iter()
            .filter(|name| !available_names.contains(name.as_str()))
            .map(String::as_str)
            .collect();
        missing.sort();
        for name in missing {
            println!("cargo:warning=Selected module '{name}' was not found in src/modules/");
        }
    }

    let mut code = String::new();
    code.push_str("// @generated by build.rs — DO NOT EDIT MANUALLY.\n\n");
    code.push_str("mod __discovered_modules {\n");
    for (name, path) in &discovered {
        code.push_str(&format!("    #[path = \"{path}\"]\n"));
        code.push_str(&format!("    pub mod {name};\n"));
    }
    code.push_str("}\n\n");

    code.push_str(
        "pub fn discovered_modules() -> Vec<(&'static str, Box<dyn crate::shell::module::ShellModule>)> {\n",
    );
    code.push_str("    vec![\n");
    for (name, _) in &discovered {
        code.push_str(&format!(
            "        (\"{name}\", __discovered_modules::{name}::create()),\n"
        ));
    }
    code.push_str("    ]\n");
    code.push_str("}\n");

    let dest = Path::new(&out_dir).join("generated_modules.rs");
    let unchanged = fs::read_to_string(&dest).ok().as_deref() == Some(code.as_str());
    if !unchanged {
        fs::write(&dest, code).expect("failed to write generated_modules.rs");
    }
}
