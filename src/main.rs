use clap::{Parser, Subcommand, ValueEnum};
use log::{LevelFilter, debug, error};
use std::collections::HashSet;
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

#[derive(Debug, Clone, PartialEq, Eq, Hash, ValueEnum)]
enum OutputFormat {
    Text,
    Table,
    Json,
    Dotenv,
}

#[derive(Debug, Clone, Copy)]
struct FormatOptions {
    keys_only: bool,
    split_paths: bool,
    wrap_table: bool,
    check_paths: bool,
    dedupe_paths: bool,
    use_color: bool,
}

impl OutputFormat {
    fn into_formatter(&self, opts: FormatOptions) -> Box<dyn OutputFormatter> {
        match self {
            OutputFormat::Text => Box::new(TextFormatter { opts }),
            OutputFormat::Table => Box::new(TableFormatter { opts }),
            OutputFormat::Json => Box::new(JsonFormatter { opts }),
            OutputFormat::Dotenv => Box::new(DotenvFormatter { opts }),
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

    #[command(subcommand)]
    output: Output,
}

#[derive(Debug, Clone)]
struct PathEntry {
    value: String,
    exists: bool,
    is_duplicate: bool,
}

fn is_filesystem_path_var(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    upper != "PATHEXT" && (upper == "PATH" || upper.ends_with("PATH") || upper.ends_with("PATHS"))
}

fn normalize_path_key(p: &str) -> String {
    let trimmed = p.trim_end_matches(['\\', '/']);
    if cfg!(windows) {
        trimmed.to_ascii_lowercase()
    } else {
        trimmed.to_string()
    }
}

fn parse_entries(name: &str, value: &str, opts: FormatOptions) -> Vec<PathEntry> {
    let is_path_var = is_filesystem_path_var(name);
    let should_split = opts.split_paths || opts.check_paths || opts.dedupe_paths;

    let raw_parts: Vec<String> = if should_split {
        let parts: Vec<String> = std::env::split_paths(value)
            .map(|p| p.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
            .collect();

        if parts.len() > 1 || (is_path_var && (opts.check_paths || opts.dedupe_paths)) {
            parts
        } else {
            vec![value.to_string()]
        }
    } else {
        vec![value.to_string()]
    };

    let mut seen = HashSet::new();
    let mut entries = Vec::with_capacity(raw_parts.len());

    for part in raw_parts {
        let key = normalize_path_key(&part);
        let is_duplicate = is_path_var && !seen.insert(key);

        if opts.dedupe_paths && is_duplicate {
            continue;
        }

        let exists = if opts.check_paths && is_path_var {
            Path::new(&part).exists()
        } else {
            true
        };

        entries.push(PathEntry {
            value: part,
            exists,
            is_duplicate,
        });
    }

    entries
}

fn style_entry(entry: &PathEntry, opts: FormatOptions) -> String {
    if !opts.check_paths {
        return entry.value.clone();
    }

    let mut tags = Vec::new();
    if !entry.exists {
        tags.push("MISSING");
    }
    if entry.is_duplicate {
        tags.push("DUPLICATE");
    }

    if tags.is_empty() {
        return entry.value.clone();
    }

    let label = format!("{} [{}]", entry.value, tags.join(", "));
    if !opts.use_color {
        return label;
    }

    let color_code = if !entry.exists { "31" } else { "33" };
    format!("\x1b[{color_code}m{label}\x1b[0m")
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

trait OutputFormatter {
    fn format_all(&self, vars: &[(String, String)]) -> String;

    fn format_one(&self, name: &str, value: &str) -> String {
        self.format_all(&[(name.to_string(), value.to_string())])
    }
}

struct TextFormatter {
    opts: FormatOptions,
}

impl OutputFormatter for TextFormatter {
    fn format_all(&self, vars: &[(String, String)]) -> String {
        vars.iter()
            .map(|(k, v)| {
                if self.opts.keys_only {
                    return k.clone();
                }

                let entries = parse_entries(k, v, self.opts);
                if entries.len() > 1 {
                    let rendered: Vec<String> = entries
                        .iter()
                        .map(|e| format!("  {}", style_entry(e, self.opts)))
                        .collect();
                    format!("{k}=\n{}", rendered.join("\n"))
                } else if let Some(first) = entries.first() {
                    format!("{k}={}", style_entry(first, self.opts))
                } else {
                    format!("{k}=")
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
    fn format_all(&self, vars: &[(String, String)]) -> String {
        let term_width = terminal_size()
            .map(|(Width(w), _)| w as usize)
            .unwrap_or(80);

        let name_width = vars.iter().map(|(k, _)| k.len()).max().unwrap_or(4).max(4);

        if self.opts.keys_only {
            let line_width = name_width.max(term_width);
            let mut lines = Vec::with_capacity(vars.len() + 2);
            lines.push(format!("{:<width$}", "NAME", width = name_width));
            lines.push(format!("{:-<width$}", "", width = line_width));
            for (k, _) in vars {
                lines.push(format!("{:<width$}", k, width = name_width));
            }
            return lines.join("\n");
        }

        let value_width = term_width.saturating_sub(name_width + 3).max(5);

        let mut lines = Vec::with_capacity(vars.len() + 2);
        lines.push(format!("{:<width$} | VALUE", "NAME", width = name_width));
        lines.push(format!(
            "{:-<n_width$}-+-{:-<v_width$}",
            "",
            "",
            n_width = name_width,
            v_width = value_width
        ));

        for (k, v) in vars {
            let entries = parse_entries(k, v, self.opts);
            let mut row_lines = Vec::new();

            for entry in entries {
                let has_issue = self.opts.check_paths && (!entry.exists || entry.is_duplicate);
                if self.opts.wrap_table && !has_issue {
                    row_lines.extend(wrap_text(&entry.value, value_width));
                } else {
                    row_lines.push(style_entry(&entry, self.opts));
                }
            }

            if let Some((first, rest)) = row_lines.split_first() {
                lines.push(format!("{:<width$} | {}", k, first, width = name_width));
                for extra in rest {
                    lines.push(format!("{:<width$} | {}", "", extra, width = name_width));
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
    fn format_all(&self, vars: &[(String, String)]) -> String {
        if self.opts.keys_only {
            if vars.is_empty() {
                return String::from("[]");
            }
            let keys: Vec<String> = vars
                .iter()
                .map(|(k, _)| format!("  \"{}\"", escape_json(k)))
                .collect();
            return format!("[\n{}\n]", keys.join(",\n"));
        }

        if vars.is_empty() {
            return String::from("{}");
        }

        let entries: Vec<String> = vars
            .iter()
            .map(|(k, v)| {
                let parsed = parse_entries(k, v, self.opts);
                let is_path_var = is_filesystem_path_var(k);
                let ob = '{';
                let cb = '}';

                if self.opts.check_paths && is_path_var {
                    let items: Vec<String> = parsed
                        .iter()
                        .map(|e| {
                            format!(
                                "    {ob}\"path\": \"{}\", \"exists\": {}, \"duplicate\": {}{cb}",
                                escape_json(&e.value),
                                e.exists,
                                e.is_duplicate
                            )
                        })
                        .collect();
                    format!("  \"{}\": [\n{}\n  ]", escape_json(k), items.join(",\n"))
                } else if parsed.len() > 1 {
                    let items: Vec<String> = parsed
                        .iter()
                        .map(|e| format!("    \"{}\"", escape_json(&e.value)))
                        .collect();
                    format!("  \"{}\": [\n{}\n  ]", escape_json(k), items.join(",\n"))
                } else {
                    let val = parsed.first().map(|e| e.value.as_str()).unwrap_or("");
                    format!("  \"{}\": \"{}\"", escape_json(k), escape_json(val))
                }
            })
            .collect();

        format!("{{\n{}\n}}", entries.join(",\n"))
    }
}

struct DotenvFormatter {
    opts: FormatOptions,
}

impl OutputFormatter for DotenvFormatter {
    fn format_all(&self, vars: &[(String, String)]) -> String {
        let sep = if cfg!(windows) { ";" } else { ":" };

        vars.iter()
            .map(|(k, v)| {
                if self.opts.keys_only {
                    return format!("{k}=");
                }

                let final_val = if self.opts.dedupe_paths && is_filesystem_path_var(k) {
                    parse_entries(k, v, self.opts)
                        .into_iter()
                        .map(|e| e.value)
                        .collect::<Vec<_>>()
                        .join(sep)
                } else {
                    v.clone()
                };

                format!("{k}=\"{}\"", escape_dotenv(&final_val))
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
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

    let is_screen = std::io::stdout().is_terminal();
    let should_split =
        !args.no_wrap && (args.split_paths || is_screen || args.format == OutputFormat::Json);
    let should_wrap = !args.no_wrap && is_screen;

    match args.output {
        Output::Show { name } => {
            debug!("Showing value for: {}", name);
            let opts = FormatOptions {
                keys_only: false,
                split_paths: should_split,
                wrap_table: should_wrap,
                check_paths: args.check,
                dedupe_paths: args.dedupe,
                use_color: is_screen,
            };
            let formatter = args.format.into_formatter(opts);

            match std::env::var(&name) {
                Ok(value) => {
                    println!("{}", formatter.format_one(&name, &value));
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    error!("Error retrieving environment variable {}: {}", name, e);
                    ExitCode::FAILURE
                }
            }
        }
        Output::All { filter, keys_only } => {
            debug!(
                "Listing all names (filter: {:?}, keys_only: {})",
                filter, keys_only
            );
            let opts = FormatOptions {
                keys_only,
                split_paths: should_split,
                wrap_table: should_wrap,
                check_paths: args.check,
                dedupe_paths: args.dedupe,
                use_color: is_screen,
            };
            let formatter = args.format.into_formatter(opts);
            let filter_lower = filter.map(|f| f.to_lowercase());

            let mut vars: Vec<(String, String)> = std::env::vars()
                .filter(|(k, _)| !k.starts_with('='))
                .filter(|(k, _)| match &filter_lower {
                    Some(query) => k.to_lowercase().contains(query),
                    None => true,
                })
                .collect();

            vars.sort_by(|a, b| a.0.cmp(&b.0));

            println!("{}", formatter.format_all(&vars));
            ExitCode::SUCCESS
        }
    }
}
