//! Two-column "key: value" formatter used by lscpu.

/// Format a list of (label, value) rows. Every value starts one space
/// after the longest label and its colon, as in the reference lscpu's
/// summary.
pub fn format_kv(rows: &[(String, String)]) -> String {
    let width = rows.iter().map(|(k, _)| k.len()).max().unwrap_or(0);
    let mut out = String::new();
    for (k, v) in rows {
        out.push_str(&format!("{:<width$} {}\n", format!("{}:", k), v, width = width + 1));
    }
    out
}

/// Print the rows of [`format_kv`].
pub fn print_kv(rows: &[(String, String)]) {
    print!("{}", format_kv(rows));
}
