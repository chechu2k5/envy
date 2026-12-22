# Envy

-----

A fast, Windows-aware Rust CLI for inspecting environment variables.

- Inspect Individual or All Variables: Look up a specific variable (envy show) or dump your entire environment (envy all) without cluttered, unreadable text walls.
- Windows Registry Scope Resolution: Inspect system/user values of the variable and the effective values.
- Smart PATH Splitting & Auditing: Automatically splits semicolon-delimited PATH-like variables into readable lines, flags missing/broken directories (--check), and strips duplicate entries (--dedupe).
- Flexible Output Formats:
  - Render output as plain text
  - formatted terminal table
  - json
  - .env (dotenv)
  - Html report (open directly in your browser with `--open`).
- Color-Coded Diagnostics: Built-in leveled terminal logging (`-v / --verbose`) highlights broken paths, duplicates, and resolution details at a glance.

-----

## Examples

### Show PATH split into clean lines and flag missing folders or duplicates

`envy show PATH --check`

### Show PATH with duplicate entries removed

`envy show PATH --dedupe`

### View all merged System + User registry variables as a table

`envy all --scope merged --format table`

### Export current process variables to a .env file

`envy all --format dotenv > .env`

### Generate a full HTML report and open it in your browser

`envy all --scope merged --check --open`

-----

## Command Reference

Commands

- `envy show <VAR>` — Show a single environment variable
- `envy all` — List all environment variables and values

Key Options

Flag|Description
-----|--------
`--scope <SCOPE>`|Target process (default), system (HKLM), user (HKCU), or merged
`-f, --format <FORMAT>`|Output as text (default), table, json, dotenv, or html
`-c, --check`|Check PATH-like entries for missing directories and duplicates
`-d, --dedupe`|Remove duplicate entries from PATH-like variables
`-s, --split-paths`|Force splitting PATH-like values (auto-enabled in terminals)
`--no-wrap`|Never split PATH-like values or wrap table columns
`-o, --open`|Generate an HTML report in temp storage and open in default browser
`-v, --verbose`|Enable color-coded debug logging

## License

MIT
