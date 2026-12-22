use clap::{Parser, Subcommand, ValueEnum};
use log::{LevelFilter, debug, error};
use std::collections::{BTreeMap, HashSet};
use std::io::{IsTerminal, Write};
use std::path::Path;
use std::process::ExitCode;
use terminal_size::{Width, terminal_size};

#[derive(Debug, Clone, PartialEq, Eq, Hash, Subcommand)]
enum Output {
    /// Show a single environment variable
    Show { name: String },
    /// List all environment variables and values
    All {
        /// Case-insensitive substring filter (e.g., --filter path)
        #[arg(long)]
        filter: Option<String>,

        /// Print variable names only without values
        #[arg(short = 'k', long)]
        keys_only: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, ValueEnum)]
enum OutputFormat {
    Text,
    Table,
    Json,
    Dotenv,
    Html,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, ValueEnum)]
enum EnvScope {
    /// Live process environment (includes terminal/session & OS-injected vars)
    Process,
    /// System-wide registry variables only (HKLM)
    System,
    /// Current user registry variables only (HKCU)
    User,
    /// Merged System + User registry variables showing effective values and origins
    Merged,
}

#[derive(Debug, Clone, Copy)]
struct FormatOptions {
    keys_only: bool,
    split_paths: bool,
    wrap_table: bool,
    check_paths: bool,
    dedupe_paths: bool,
    use_color: bool,
    show_source: bool,
}

impl OutputFormat {
    fn into_formatter(&self, opts: FormatOptions) -> Box<dyn OutputFormatter> {
        match self {
            OutputFormat::Text => Box::new(TextFormatter { opts }),
            OutputFormat::Table => Box::new(TableFormatter { opts }),
            OutputFormat::Json => Box::new(JsonFormatter { opts }),
            OutputFormat::Dotenv => Box::new(DotenvFormatter { opts }),
            OutputFormat::Html => Box::new(HtmlFormatter { opts }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Parser)]
struct CliArgs {
    /// Enable debug logging
    #[arg(short, long, global = true)]
    verbose: bool,

    /// Output format (text, table, json, dotenv)
    #[arg(short, long, global = true, default_value = "text")]
    format: OutputFormat,

    /// Variable scope (process, system, user, merged)
    #[arg(long, global = true, default_value = "process")]
    scope: EnvScope,

    /// Force splitting PATH-like values (auto-enabled when printing to a terminal)
    #[arg(short = 's', long, global = true)]
    split_paths: bool,

    /// Never split PATH-like values or wrap table columns
    #[arg(long, global = true, conflicts_with = "split_paths")]
    no_wrap: bool,

    /// Check PATH-like entries for missing directories and duplicates
    #[arg(short = 'c', long, global = true)]
    check: bool,

    /// Remove duplicate entries from PATH-like variables
    #[arg(short = 'd', long, global = true)]
    dedupe: bool,

    /// Generate HTML report in temp folder and open in default browser
    #[arg(short = 'o', long, global = true)]
    open: bool,

    #[command(subcommand)]
    output: Output,
}

#[derive(Debug, Clone)]
struct ScopedVar {
    name: String,
    value: String,
    source: &'static str,
    /// Tracks where individual PATH segments originated when scope == Merged
    sys_path_raw: Option<String>,
    usr_path_raw: Option<String>,
}

#[cfg(windows)]
fn read_registry_env(hkey: winreg::HKEY, subkey: &str) -> BTreeMap<String, String> {
    use winreg::RegKey;
    let mut map = BTreeMap::new();

    if let Ok(key) = RegKey::predef(hkey).open_subkey(subkey) {
        for (name, val) in key.enum_values().flatten() {
            if let Ok(s) = key.get_value::<String, _>(&name) {
                map.insert(name, s);
            } else {
                let raw = val.to_string();
                if !raw.is_empty() {
                    map.insert(name, raw);
                }
            }
        }
    }
    map
}

#[cfg(windows)]
fn collect_scoped_vars(scope: EnvScope) -> Vec<ScopedVar> {
    use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};

    const SYS_PATH: &str = r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment";
    const USR_PATH: &str = r"Environment";

    match scope {
        EnvScope::Process => std::env::vars()
            .filter(|(k, _)| !k.starts_with('='))
            .map(|(name, value)| ScopedVar {
                name,
                value,
                source: "Process",
                sys_path_raw: None,
                usr_path_raw: None,
            })
            .collect(),

        EnvScope::System => read_registry_env(HKEY_LOCAL_MACHINE, SYS_PATH)
            .into_iter()
            .map(|(name, value)| ScopedVar {
                name,
                value,
                source: "System",
                sys_path_raw: None,
                usr_path_raw: None,
            })
            .collect(),

        EnvScope::User => read_registry_env(HKEY_CURRENT_USER, USR_PATH)
            .into_iter()
            .map(|(name, value)| ScopedVar {
                name,
                value,
                source: "User",
                sys_path_raw: None,
                usr_path_raw: None,
            })
            .collect(),

        EnvScope::Merged => {
            let sys_vars = read_registry_env(HKEY_LOCAL_MACHINE, SYS_PATH);
            let usr_vars = read_registry_env(HKEY_CURRENT_USER, USR_PATH);
            let mut merged: BTreeMap<String, ScopedVar> = BTreeMap::new();

            for (name, value) in sys_vars {
                let key = name.to_ascii_uppercase();
                let sys_raw = if key == "PATH" {
                    Some(value.clone())
                } else {
                    None
                };
                merged.insert(
                    key,
                    ScopedVar {
                        name,
                        value,
                        source: "System",
                        sys_path_raw: sys_raw,
                        usr_path_raw: None,
                    },
                );
            }

            for (name, usr_val) in usr_vars {
                let key = name.to_ascii_uppercase();
                if key == "PATH" {
                    if let Some(existing) = merged.get_mut(&key) {
                        let sep = if existing.value.ends_with(';') {
                            ""
                        } else {
                            ";"
                        };
                        existing.value = format!("{}{}{}", existing.value, sep, usr_val);
                        existing.source = "System + User";
                        existing.usr_path_raw = Some(usr_val);
                        continue;
                    }
                }

                let source = if merged.contains_key(&key) {
                    "User (overrides System)"
                } else {
                    "User"
                };

                merged.insert(
                    key,
                    ScopedVar {
                        name,
                        value: usr_val,
                        source,
                        sys_path_raw: None,
                        usr_path_raw: None,
                    },
                );
            }

            merged.into_values().collect()
        }
    }
}

#[cfg(not(windows))]
fn collect_scoped_vars(_scope: EnvScope) -> Vec<ScopedVar> {
    std::env::vars()
        .filter(|(k, _)| !k.starts_with('='))
        .map(|(name, value)| ScopedVar {
            name,
            value,
            source: "Process",
            sys_path_raw: None,
            usr_path_raw: None,
        })
        .collect()
}

#[derive(Debug, Clone)]
struct PathEntry {
    value: String,
    exists: bool,
    is_duplicate: bool,
    origin: Option<&'static str>,
}

fn is_filesystem_path_var(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    upper != "PATHEXT" && (upper == "PATH" || upper.ends_with("PATH") || upper.ends_with("PATHS"))
}

fn normalize_path_key(p: &str) -> String {
    let expanded = expand_windows_vars(p);
    let trimmed = expanded.trim_end_matches(['\\', '/']);
    if cfg!(windows) {
        trimmed.to_ascii_lowercase()
    } else {
        trimmed.to_string()
    }
}

fn split_non_empty_paths(raw: &str) -> Vec<String> {
    std::env::split_paths(raw)
        .map(|p| p.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .collect()
}

fn expand_windows_vars(s: &str) -> String {
    if !cfg!(windows) || !s.contains('%') {
        return s.to_string();
    }

    let mut result = String::with_capacity(s.len());
    let mut rest = s;

    while let Some(start) = rest.find('%') {
        result.push_str(&rest[..start]);
        let after_start = &rest[start + 1..];

        if let Some(end) = after_start.find('%') {
            let var_name = &after_start[..end];
            if !var_name.is_empty() {
                if let Some((_, val)) =
                    std::env::vars().find(|(k, _)| k.eq_ignore_ascii_case(var_name))
                {
                    result.push_str(&val);
                    rest = &after_start[end + 1..];
                    continue;
                }
            }
            // If variable wasn't found, keep literal %VAR%
            result.push('%');
            result.push_str(var_name);
            result.push('%');
            rest = &after_start[end + 1..];
        } else {
            result.push_str(&rest[start..]);
            return result;
        }
    }

    result.push_str(rest);
    result
}

fn parse_entries(var: &ScopedVar, opts: FormatOptions) -> Vec<PathEntry> {
    let is_path_var = is_filesystem_path_var(&var.name);
    let should_split = opts.split_paths || opts.check_paths || opts.dedupe_paths;

    // Build tagged pairs of (path_string, Option<origin>)
    let tagged_parts: Vec<(String, Option<&'static str>)> =
        if should_split && var.sys_path_raw.is_some() && var.usr_path_raw.is_some() {
            let mut combined = Vec::new();
            if let Some(sys) = &var.sys_path_raw {
                for p in split_non_empty_paths(sys) {
                    combined.push((p, Some("System")));
                }
            }
            if let Some(usr) = &var.usr_path_raw {
                for p in split_non_empty_paths(usr) {
                    combined.push((p, Some("User")));
                }
            }
            combined
        } else if should_split {
            let parts = split_non_empty_paths(&var.value);
            if parts.len() > 1 || (is_path_var && (opts.check_paths || opts.dedupe_paths)) {
                parts.into_iter().map(|p| (p, None)).collect()
            } else {
                vec![(var.value.clone(), None)]
            }
        } else {
            vec![(var.value.clone(), None)]
        };

    let mut seen = HashSet::new();
    let mut entries = Vec::with_capacity(tagged_parts.len());

    for (part, origin) in tagged_parts {
        let key = normalize_path_key(&part);
        let is_duplicate = is_path_var && !seen.insert(key);

        if opts.dedupe_paths && is_duplicate {
            continue;
        }

        let exists = if opts.check_paths && is_path_var {
            let expanded = expand_windows_vars(&part);
            Path::new(&expanded).exists()
        } else {
            true
        };

        entries.push(PathEntry {
            value: part,
            exists,
            is_duplicate,
            origin,
        });
    }

    entries
}

fn style_entry(entry: &PathEntry, opts: FormatOptions) -> String {
    let mut tags = Vec::new();

    if opts.show_source {
        if let Some(origin) = entry.origin {
            tags.push(origin);
        }
    }
    if opts.check_paths {
        if !entry.exists {
            tags.push("MISSING");
        }
        if entry.is_duplicate {
            tags.push("DUPLICATE");
        }
    }

    if tags.is_empty() {
        return entry.value.clone();
    }

    let label = format!("{} [{}]", entry.value, tags.join(", "));
    if !opts.use_color {
        return label;
    }

    if opts.check_paths && !entry.exists {
        format!("\x1b[31m{label}\x1b[0m")
    } else if opts.check_paths && entry.is_duplicate {
        format!("\x1b[33m{label}\x1b[0m")
    } else if entry.origin.is_some() {
        // Subtle cyan for [System] / [User] origin tags
        format!("\x1b[36m{label}\x1b[0m")
    } else {
        label
    }
}

fn wrap_text(s: &str, max_width: usize) -> Vec<String> {
    if max_width == 0 || s.is_empty() {
        return vec![s.to_string()];
    }

    let mut chunks = Vec::new();
    let mut current = String::new();
    let mut count = 0;

    for ch in s.chars() {
        if count == max_width {
            chunks.push(current);
            current = String::new();
            count = 0;
        }
        current.push(ch);
        count += 1;
    }

    if !current.is_empty() {
        chunks.push(current);
    }

    chunks
}

fn escape_json(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '"' => out.push_str(r#"\""#),
            '\\' => out.push_str(r"\\"),
            '\n' => out.push_str(r"\n"),
            '\r' => out.push_str(r"\r"),
            '\t' => out.push_str(r"\t"),
            c if c.is_control() => out.push_str(&format!(r"\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

fn escape_dotenv(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '"' => out.push_str(r#"\""#),
            '\\' => out.push_str(r"\\"),
            '\n' => out.push_str(r"\n"),
            '\r' => out.push_str(r"\r"),
            c => out.push(c),
        }
    }
    out
}

fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

trait OutputFormatter {
    fn format_all(&self, vars: &[ScopedVar]) -> String;
}

struct TextFormatter {
    opts: FormatOptions,
}

impl OutputFormatter for TextFormatter {
    fn format_all(&self, vars: &[ScopedVar]) -> String {
        vars.iter()
            .map(|var| {
                let prefix = if self.opts.show_source {
                    format!("[{}] ", var.source)
                } else {
                    String::new()
                };

                if self.opts.keys_only {
                    return format!("{prefix}{}", var.name);
                }

                let entries = parse_entries(var, self.opts);
                if entries.len() > 1 {
                    let rendered: Vec<String> = entries
                        .iter()
                        .map(|e| format!("  {}", style_entry(e, self.opts)))
                        .collect();
                    format!("{prefix}{}=\n{}", var.name, rendered.join("\n"))
                } else if let Some(first) = entries.first() {
                    format!("{prefix}{}={}", var.name, style_entry(first, self.opts))
                } else {
                    format!("{prefix}{}=", var.name)
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

struct TableFormatter {
    opts: FormatOptions,
}

impl OutputFormatter for TableFormatter {
    fn format_all(&self, vars: &[ScopedVar]) -> String {
        let term_width = terminal_size()
            .map(|(Width(w), _)| w as usize)
            .unwrap_or(80);

        let name_width = vars.iter().map(|v| v.name.len()).max().unwrap_or(4).max(4);

        let src_width = if self.opts.show_source {
            vars.iter()
                .map(|v| v.source.len())
                .max()
                .unwrap_or(6)
                .max(6)
        } else {
            0
        };

        if self.opts.keys_only {
            let mut lines = Vec::with_capacity(vars.len() + 2);
            if self.opts.show_source {
                let sep_pad = term_width.saturating_sub(name_width + src_width + 3);
                lines.push(format!(
                    "{:<nw$} | {:<sw$}",
                    "NAME",
                    "SOURCE",
                    nw = name_width,
                    sw = src_width
                ));
                lines.push(format!(
                    "{:-<nw$}-+-{:-<sw$}{:-<pw$}",
                    "",
                    "",
                    "",
                    nw = name_width,
                    sw = src_width,
                    pw = sep_pad
                ));
                for v in vars {
                    lines.push(format!(
                        "{:<nw$} | {:<sw$}",
                        v.name,
                        v.source,
                        nw = name_width,
                        sw = src_width
                    ));
                }
            } else {
                let line_width = name_width.max(term_width);
                lines.push(format!("{:<nw$}", "NAME", nw = name_width));
                lines.push(format!("{:-<lw$}", "", lw = line_width));
                for v in vars {
                    lines.push(format!("{:<nw$}", v.name, nw = name_width));
                }
            }
            return lines.join("\n");
        }

        let overhead = if self.opts.show_source {
            name_width + src_width + 6
        } else {
            name_width + 3
        };
        let value_width = term_width.saturating_sub(overhead).max(5);

        let mut lines = Vec::with_capacity(vars.len() + 2);
        if self.opts.show_source {
            lines.push(format!(
                "{:<nw$} | {:<sw$} | VALUE",
                "NAME",
                "SOURCE",
                nw = name_width,
                sw = src_width
            ));
            lines.push(format!(
                "{:-<nw$}-+-{:-<sw$}-+-{:-<vw$}",
                "",
                "",
                "",
                nw = name_width,
                sw = src_width,
                vw = value_width
            ));
        } else {
            lines.push(format!("{:<nw$} | VALUE", "NAME", nw = name_width));
            lines.push(format!(
                "{:-<nw$}-+-{:-<vw$}",
                "",
                "",
                nw = name_width,
                vw = value_width
            ));
        }

        for var in vars {
            let entries = parse_entries(var, self.opts);
            let mut row_lines = Vec::new();

            for entry in entries {
                let has_tag = (self.opts.check_paths && (!entry.exists || entry.is_duplicate))
                    || (self.opts.show_source && entry.origin.is_some());
                if self.opts.wrap_table && !has_tag {
                    row_lines.extend(wrap_text(&entry.value, value_width));
                } else {
                    row_lines.push(style_entry(&entry, self.opts));
                }
            }

            if let Some((first, rest)) = row_lines.split_first() {
                if self.opts.show_source {
                    lines.push(format!(
                        "{:<nw$} | {:<sw$} | {}",
                        var.name,
                        var.source,
                        first,
                        nw = name_width,
                        sw = src_width
                    ));
                    for extra in rest {
                        lines.push(format!(
                            "{:<nw$} | {:<sw$} | {}",
                            "",
                            "",
                            extra,
                            nw = name_width,
                            sw = src_width
                        ));
                    }
                } else {
                    lines.push(format!("{:<nw$} | {}", var.name, first, nw = name_width));
                    for extra in rest {
                        lines.push(format!("{:<nw$} | {}", "", extra, nw = name_width));
                    }
                }
            }
        }

        lines.join("\n")
    }
}

struct JsonFormatter {
    opts: FormatOptions,
}

impl OutputFormatter for JsonFormatter {
    fn format_all(&self, vars: &[ScopedVar]) -> String {
        let ob = '{';
        let cb = '}';

        if self.opts.keys_only {
            if vars.is_empty() {
                return String::from("[]");
            }
            let keys: Vec<String> = vars
                .iter()
                .map(|v| {
                    if self.opts.show_source {
                        format!(
                            "  {ob}\"name\": \"{}\", \"source\": \"{}\"{cb}",
                            escape_json(&v.name),
                            escape_json(v.source)
                        )
                    } else {
                        format!("  \"{}\"", escape_json(&v.name))
                    }
                })
                .collect();
            return format!("[\n{}\n]", keys.join(",\n"));
        }

        if vars.is_empty() {
            return String::from("{}");
        }

        let entries: Vec<String> = vars
            .iter()
            .map(|var| {
                let parsed = parse_entries(var, self.opts);
                let is_path_var = is_filesystem_path_var(&var.name);

                let rendered_val = if self.opts.check_paths && is_path_var {
                    let items: Vec<String> = parsed
                        .iter()
                        .map(|e| {
                            if let Some(orig) = e.origin {
                                format!(
                                    "    {ob}\"path\": \"{}\", \"source\": \"{}\", \"exists\": {}, \"duplicate\": {}{cb}",
                                    escape_json(&e.value),
                                    orig,
                                    e.exists,
                                    e.is_duplicate
                                )
                            } else {
                                format!(
                                    "    {ob}\"path\": \"{}\", \"exists\": {}, \"duplicate\": {}{cb}",
                                    escape_json(&e.value),
                                    e.exists,
                                    e.is_duplicate
                                )
                            }
                        })
                        .collect();
                    format!("[\n{}\n  ]", items.join(",\n"))
                } else if parsed.len() > 1 {
                    let items: Vec<String> = parsed
                        .iter()
                        .map(|e| format!("    \"{}\"", escape_json(&e.value)))
                        .collect();
                    format!("[\n{}\n  ]", items.join(",\n"))
                } else {
                    let val = parsed.first().map(|e| e.value.as_str()).unwrap_or("");
                    format!("\"{}\"", escape_json(val))
                };

                if self.opts.show_source {
                    format!(
                        "  \"{}\": {ob}\n    \"source\": \"{}\",\n    \"value\": {}\n  {cb}",
                        escape_json(&var.name),
                        escape_json(var.source),
                        rendered_val
                    )
                } else {
                    format!("  \"{}\": {}", escape_json(&var.name), rendered_val)
                }
            })
            .collect();

        format!("{ob}\n{}\n{cb}", entries.join(",\n"))
    }
}

struct DotenvFormatter {
    opts: FormatOptions,
}

impl OutputFormatter for DotenvFormatter {
    fn format_all(&self, vars: &[ScopedVar]) -> String {
        let sep = if cfg!(windows) { ";" } else { ":" };

        vars.iter()
            .map(|var| {
                if self.opts.keys_only {
                    return format!("{}=", var.name);
                }

                let final_val = if self.opts.dedupe_paths && is_filesystem_path_var(&var.name) {
                    parse_entries(var, self.opts)
                        .into_iter()
                        .map(|e| e.value)
                        .collect::<Vec<_>>()
                        .join(sep)
                } else {
                    var.value.clone()
                };
                format!("{}=\"{}\"", var.name, escape_dotenv(&final_val))
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

struct HtmlFormatter {
    opts: FormatOptions,
}

impl OutputFormatter for HtmlFormatter {
    fn format_all(&self, vars: &[ScopedVar]) -> String {
        let mut missing_count = 0usize;
        let mut duplicate_count = 0usize;
        let mut rows_html = String::new();

        for var in vars {
            let entries = parse_entries(var, self.opts);
            let name_esc = escape_html(&var.name);
            let source_esc = escape_html(var.source);

            let badge_class = match var.source {
                "System" => "badge-sys",
                "User" => "badge-usr",
                "System + User" => "badge-merged",
                s if s.starts_with("User") => "badge-override",
                _ => "badge-proc",
            };

            let mut val_html = String::new();
            if self.opts.keys_only {
                val_html.push_str("<span class=\"muted\">(hidden)</span>");
            } else if entries.len() > 1
                || (self.opts.check_paths && is_filesystem_path_var(&var.name))
            {
                val_html.push_str("<ul class=\"path-list\">");
                for e in &entries {
                    if self.opts.check_paths && !e.exists {
                        missing_count += 1;
                    }
                    if self.opts.check_paths && e.is_duplicate {
                        duplicate_count += 1;
                    }

                    let mut item_cls = String::from("path-item");
                    let mut left_tag = String::new();
                    let mut right_tags = String::new();

                    if self.opts.show_source {
                        let effective_orig = e.origin.or(match var.source {
                            "System" => Some("System"),
                            "User" => Some("User"),
                            _ => None,
                        });
                        if let Some(orig) = effective_orig {
                            let cls = if orig == "System" {
                                "tag-sys"
                            } else {
                                "tag-usr"
                            };
                            left_tag =
                                format!("<span class=\"tag tag-origin {cls}\">{orig}</span>");
                        }
                    }
                    if self.opts.check_paths && !e.exists {
                        item_cls.push_str(" is-missing");
                        right_tags.push_str("<span class=\"tag tag-miss\">MISSING</span>");
                    }
                    if self.opts.check_paths && e.is_duplicate {
                        item_cls.push_str(" is-dup");
                        right_tags.push_str("<span class=\"tag tag-dup\">DUPLICATE</span>");
                    }

                    val_html.push_str(&format!(
                        "<li class=\"{item_cls}\">{left_tag}<code>{}</code>{right_tags}</li>",
                        escape_html(&e.value)
                    ));
                }
                val_html.push_str("</ul>");
            } else {
                let raw = entries.first().map(|e| e.value.as_str()).unwrap_or("");
                val_html.push_str(&format!(
                    "<code class=\"val-text\">{}</code>",
                    escape_html(raw)
                ));
            }

            let source_cell = if self.opts.show_source {
                format!("<td><span class=\"badge {badge_class}\">{source_esc}</span></td>")
            } else {
                String::new()
            };

            rows_html.push_str(&format!(
                "<tr data-name=\"{}\" data-val=\"{}\"><td class=\"var-name\"><code>{name_esc}</code></td>{source_cell}<td>{val_html}</td></tr>\n",
                escape_html(&var.name.to_ascii_lowercase()),
                escape_html(&var.value.to_ascii_lowercase()),
            ));
        }

        let source_header = if self.opts.show_source {
            "<th>Source</th>"
        } else {
            ""
        };

        let check_pills = if self.opts.check_paths {
            format!(
                "<span class=\"stat stat-miss\">Missing Paths: <b>{missing_count}</b></span>\
                 <span class=\"stat stat-dup\">Duplicates: <b>{duplicate_count}</b></span>"
            )
        } else {
            String::new()
        };

        format!(
            r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>envy — Environment Report</title>
<style>
  :root {{
    --bg: #0f172a; --card: #1e293b; --border: #334155;
    --text: #f8fafc; --muted: #94a3b8; --accent: #10b981;
  }}
  * {{ box-sizing: border-box; }}
  body {{ margin: 0; padding: 24px; font-family: system-ui, -apple-system, sans-serif; background: var(--bg); color: var(--text); }}
  .wrap {{ max-width: 1200px; margin: 0 auto; }}
  header {{ display: flex; flex-wrap: wrap; gap: 16px; justify-content: space-between; align-items: center; margin-bottom: 20px; }}
  h1 {{ margin: 0; font-size: 1.4rem; display: flex; align-items: center; gap: 10px; }}
  h1 span {{ color: var(--accent); }}
  .stats {{ display: flex; gap: 10px; flex-wrap: wrap; }}
  .stat {{ background: var(--card); border: 1px solid var(--border); padding: 6px 12px; border-radius: 8px; font-size: 0.85rem; }}
  .stat-miss {{ border-color: #ef4444; color: #fca5a5; }}
  .stat-dup {{ border-color: #f59e0b; color: #fde68a; }}
  .controls {{ display: flex; gap: 12px; margin-bottom: 16px; }}
  input[type="search"] {{
    flex: 1; padding: 10px 14px; border-radius: 8px; border: 1px solid var(--border);
    background: var(--card); color: var(--text); font-size: 0.95rem; outline: none;
  }}
  input[type="search"]:focus {{ border-color: var(--accent); }}
  button {{
    padding: 10px 14px; border-radius: 8px; border: 1px solid var(--border);
    background: var(--card); color: var(--text); cursor: pointer; font-size: 0.85rem;
  }}
  button:hover {{ border-color: var(--accent); }}
  table {{ width: 100%; border-collapse: collapse; background: var(--card); border-radius: 10px; overflow: hidden; }}
  th, td {{ padding: 10px 14px; text-align: left; border-bottom: 1px solid var(--border); vertical-align: top; }}
  th {{ background: #162032; color: var(--muted); font-size: 0.8rem; text-transform: uppercase; letter-spacing: 0.05em; }}
  tr:hover {{ background: rgba(255,255,255,0.03); }}
  .var-name {{ white-space: nowrap; font-weight: 600; color: #38bdf8; }}
  code {{ word-break: normal; overflow-wrap: anywhere; }}
  .path-list {{ margin: 0; padding: 0; list-style: none; display: flex; flex-direction: column; gap: 4px; }}
  .path-item {{ display: flex; align-items: center; gap: 8px; padding: 2px 6px; border-radius: 4px; }}
  .is-missing {{ background: rgba(239, 68, 68, 0.15); color: #fca5a5; }}
  .is-dup {{ background: rgba(245, 158, 11, 0.15); color: #fde68a; }}
  .badge, .tag {{ display: inline-block; padding: 2px 8px; border-radius: 999px; font-size: 0.72rem; font-weight: 600; white-space: nowrap; }}
  .badge-sys, .tag-sys {{ background: rgba(56, 189, 248, 0.15); color: #7dd3fc; }}
  .badge-usr, .tag-usr {{ background: rgba(16, 185, 129, 0.15); color: #6ee7b7; }}
  .badge-merged {{ background: rgba(168, 85, 247, 0.2); color: #d8b4fe; }}
  .badge-override {{ background: rgba(245, 158, 11, 0.2); color: #fcd34d; }}
  .badge-proc {{ background: rgba(148, 163, 184, 0.15); color: #cbd5e1; }}
  .tag-miss {{ background: #dc2626; color: #fff; }}
  .tag-dup {{ background: #d97706; color: #fff; }}
  .tag-origin {{ min-width: 54px; text-align: center; flex-shrink: 0; }}
</style>
</head>
<body>
<div class="wrap">
  <header>
    <h1><span>envy</span> Environment Audit Report</h1>
    <div class="stats">
      <span class="stat">Variables: <b>{}</b></span>
      {check_pills}
    </div>
  </header>
  <div class="controls">
    <input type="search" id="filter" placeholder="Filter by variable name or value..." oninput="filterRows()">
    <button onclick="toggleIssues()" id="issueBtn">Show Issues Only</button>
  </div>
  <table>
    <thead><tr><th>Name</th>{source_header}<th>Value</th></tr></thead>
    <tbody id="tbody">
{rows_html}
    </tbody>
  </table>
</div>
<script>
  let issuesOnly = false;
  function filterRows() {{
    const q = document.getElementById('filter').value.toLowerCase();
    for (const tr of document.querySelectorAll('#tbody tr')) {{
      const matchText = tr.dataset.name.includes(q) || tr.dataset.val.includes(q);
      const hasIssue = tr.querySelector('.is-missing, .is-dup') !== null;
      tr.style.display = (matchText && (!issuesOnly || hasIssue)) ? '' : 'none';
    }}
  }}
  function toggleIssues() {{
    issuesOnly = !issuesOnly;
    document.getElementById('issueBtn').style.borderColor = issuesOnly ? '#ef4444' : '';
    filterRows();
  }}
</script>
</body>
</html>"#,
            vars.len()
        )
    }
}

fn open_in_browser(html: &str) -> std::io::Result<std::path::PathBuf> {
    let report_path = std::env::temp_dir().join("envy-report.html");
    std::fs::write(&report_path, html)?;

    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("cmd")
            .args(["/C", "start", ""])
            .arg(&report_path)
            .spawn()?;
    }

    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(&report_path)
            .spawn()?;
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open")
            .arg(&report_path)
            .spawn()?;
    }

    Ok(report_path)
}

fn main() -> ExitCode {
    let args = CliArgs::parse();
    let mut builder = colog::default_builder();
    builder.filter_level(if args.verbose {
        LevelFilter::Debug
    } else {
        LevelFilter::Info
    });
    builder.format(|buf, record| {
        let style = colog::format::DefaultCologStyle;
        write!(buf, "{} ", buf.timestamp_seconds())?;
        colog::format::default_format(&style, buf, record)
    });
    builder.init();

    let effective_format = if args.open {
        OutputFormat::Html
    } else {
        args.format
    };

    let is_screen = std::io::stdout().is_terminal();
    let should_split = !args.no_wrap
        && (args.split_paths
            || is_screen
            || effective_format == OutputFormat::Json
            || effective_format == OutputFormat::Html);
    let should_wrap = !args.no_wrap && is_screen;
    let show_source = args.scope == EnvScope::Merged;

    let mut vars = collect_scoped_vars(args.scope);
    match args.output {
        Output::Show { name } => {
            debug!("Showing value for: {} (scope: {:?})", name, args.scope);
            let opts = FormatOptions {
                keys_only: false,
                split_paths: should_split,
                wrap_table: should_wrap,
                check_paths: args.check,
                dedupe_paths: args.dedupe,
                use_color: is_screen,
                show_source,
            };
            let formatter = effective_format.into_formatter(opts);
            let found: Vec<ScopedVar> = vars
                .into_iter()
                .filter(|v| {
                    if cfg!(windows) {
                        v.name.eq_ignore_ascii_case(&name)
                    } else {
                        v.name == name
                    }
                })
                .collect();
            if found.is_empty() {
                error!(
                    "Error retrieving environment variable {} in scope {:?}",
                    name, args.scope
                );
                ExitCode::FAILURE
            } else {
                let rendered = formatter.format_all(&found);
                if args.open {
                    match open_in_browser(&rendered) {
                        Ok(path) => {
                            log::info!("Opened HTML report: {}", path.display());
                            ExitCode::SUCCESS
                        }
                        Err(e) => {
                            error!("Failed to open HTML report: {}", e);
                            ExitCode::FAILURE
                        }
                    }
                } else {
                    println!("{}", rendered);
                    ExitCode::SUCCESS
                }
            }
        }
        Output::All { filter, keys_only } => {
            debug!(
                "Listing all vars (scope: {:?}, filter: {:?}, keys_only: {})",
                args.scope, filter, keys_only
            );
            let opts = FormatOptions {
                keys_only,
                split_paths: should_split,
                wrap_table: should_wrap,
                check_paths: args.check,
                dedupe_paths: args.dedupe,
                use_color: is_screen && !args.open,
                show_source,
            };
            let formatter = effective_format.into_formatter(opts);
            let filter_lower = filter.map(|f| f.to_lowercase());

            vars.retain(|v| match &filter_lower {
                Some(query) => v.name.to_lowercase().contains(query),
                None => true,
            });

            vars.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));

            let rendered = formatter.format_all(&vars);
            if args.open {
                match open_in_browser(&rendered) {
                    Ok(path) => {
                        log::info!("Opened HTML report: {}", path.display());
                        ExitCode::SUCCESS
                    }
                    Err(e) => {
                        error!("Failed to open HTML report: {}", e);
                        ExitCode::FAILURE
                    }
                }
            } else {
                println!("{}", rendered);
                ExitCode::SUCCESS
            }
        }
    }
}
