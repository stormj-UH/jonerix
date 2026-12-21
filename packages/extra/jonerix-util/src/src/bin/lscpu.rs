//! lscpu — display information about the CPU architecture. Clean-room
//! implementation that reads /proc/cpuinfo plus /sys/devices/system/cpu
//! and formats a key/value listing compatible with the util-linux
//! reference output.
//!
//! Sources consulted:
//!   - procfs(5), sysfs(5), lscpu(1) man pages
//!   - kernel Documentation/cpu-and-memory-hotplug/cpu-hotplug.rst
//!   - Intel/AMD/ARM public architecture manuals for vendor-string meaning
//!   - Observed textual output of `lscpu` on reference machines
//! No util-linux source code was consulted.

use jxutil::opts::{spec, Arg, Scanner, Spec};
use jxutil::topo::{self, Cpu, Machine};
use std::process::ExitCode;

const VERSION: &str = concat!("lscpu from jonerix-util ", env!("CARGO_PKG_VERSION"));

/// A column of the per-CPU table (-e, -p).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Column {
    Cpu,
    Core,
    Socket,
    Node,
    Cache,
    Online,
    MaxMhz,
    MinMhz,
}

/// Columns the reference documents and this implementation does not have.
const OTHER_COLUMNS: &[&str] = &["BOGOMIPS", "CLUSTER", "BOOK", "DRAWER", "POLARIZATION", "ADDRESS", "CONFIGURED", "MHZ", "SCALMHZ%", "MODELNAME"];

impl Column {
    fn parse(name: &str) -> Result<Column, String> {
        Ok(match name.to_ascii_uppercase().as_str() {
            "CPU" => Column::Cpu,
            "CORE" => Column::Core,
            "SOCKET" => Column::Socket,
            "NODE" => Column::Node,
            "CACHE" => Column::Cache,
            "ONLINE" => Column::Online,
            "MAXMHZ" => Column::MaxMhz,
            "MINMHZ" => Column::MinMhz,
            other if OTHER_COLUMNS.contains(&other) => return Err(format!("column {} is not supported by this implementation", other)),
            _ => return Err(format!("unknown column: {}", name)),
        })
    }

    /// Heading in the readable table; the cache column is named after the
    /// caches it lists.
    fn heading(self, m: &Machine) -> String {
        match self {
            Column::Cpu => "CPU".to_string(),
            Column::Core => "CORE".to_string(),
            Column::Socket => "SOCKET".to_string(),
            Column::Node => "NODE".to_string(),
            Column::Cache => m.cache_names.join(":"),
            Column::Online => "ONLINE".to_string(),
            Column::MaxMhz => "MAXMHZ".to_string(),
            Column::MinMhz => "MINMHZ".to_string(),
        }
    }

    /// Heading in the parsable format: first letter in capitals.
    fn parse_heading(self, m: &Machine) -> String {
        match self {
            Column::Cpu => "CPU".to_string(),
            Column::Cache => m.cache_names.join(":"),
            other => {
                let h = other.heading(m).to_ascii_lowercase();
                h[..1].to_ascii_uppercase() + &h[1..]
            }
        }
    }

    /// The cell for one CPU; `missing` stands for what the kernel does
    /// not tell.
    fn cell(self, cpu: &Cpu, missing: &str) -> String {
        let num = |v: Option<u32>| v.map_or(missing.to_string(), |n| n.to_string());
        let freq = |v: Option<f64>| v.map_or(missing.to_string(), |f| format!("{:.4}", f));
        match self {
            Column::Cpu => cpu.id.to_string(),
            Column::Core => num(cpu.core),
            Column::Socket => num(cpu.socket),
            Column::Node => num(cpu.node),
            Column::Cache => {
                if cpu.caches.iter().all(Option::is_none) {
                    missing.to_string()
                } else {
                    cpu.caches.iter().map(|c| num(*c)).collect::<Vec<_>>().join(":")
                }
            }
            Column::Online => if cpu.online { "yes" } else { "no" }.to_string(),
            Column::MaxMhz => freq(cpu.max_mhz),
            Column::MinMhz => freq(cpu.min_mhz),
        }
    }
}

/// Which CPUs a per-CPU table lists.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Which {
    All,
    Online,
    Offline,
}

#[derive(Clone, PartialEq, Eq, Debug)]
enum Format {
    Summary,
    /// -e with an optional column list.
    Extended(Option<String>),
    /// -p with an optional column list.
    Parse(Option<String>),
}

#[derive(Debug, PartialEq, Eq)]
struct Plan {
    format: Format,
    json: bool,
    hex: bool,
    which: Option<Which>,
    sysroot: String,
}

#[derive(Debug, PartialEq, Eq)]
enum Stop {
    Help,
    Version,
    Usage(String),
    Fail(String),
}

const O_ALL: u32 = 1;
const O_ONLINE: u32 = 2;
const O_OFFLINE: u32 = 3;
const O_JSON: u32 = 4;
const O_EXTENDED: u32 = 5;
const O_PARSE: u32 = 6;
const O_SYSROOT: u32 = 7;
const O_HEX: u32 = 8;
const O_HELP: u32 = 9;
const O_VERSION: u32 = 10;
/// Documented by lscpu(1) and not provided here.
const O_REFUSED: u32 = 20;

const SPECS: &[Spec] = &[
    spec(O_ALL, Some('a'), Some("all"), Arg::None),
    spec(O_ONLINE, Some('b'), Some("online"), Arg::None),
    spec(O_OFFLINE, Some('c'), Some("offline"), Arg::None),
    spec(O_JSON, Some('J'), Some("json"), Arg::None),
    spec(O_EXTENDED, Some('e'), Some("extended"), Arg::Optional),
    spec(O_PARSE, Some('p'), Some("parse"), Arg::Optional),
    spec(O_SYSROOT, Some('s'), Some("sysroot"), Arg::Required),
    spec(O_HEX, Some('x'), Some("hex"), Arg::None),
    spec(O_HELP, Some('h'), Some("help"), Arg::None),
    spec(O_VERSION, Some('V'), Some("version"), Arg::None),
    spec(O_REFUSED, Some('B'), Some("bytes"), Arg::None),
    spec(O_REFUSED, Some('C'), Some("caches"), Arg::Optional),
    spec(O_REFUSED, Some('r'), Some("raw"), Arg::None),
    spec(O_REFUSED, Some('y'), Some("physical"), Arg::None),
    spec(O_REFUSED, None, Some("hierarchic"), Arg::Optional),
    spec(O_REFUSED, None, Some("output-all"), Arg::None),
];

fn parse(args: &[String]) -> Result<Plan, Stop> {
    let mut plan = Plan { format: Format::Summary, json: false, hex: false, which: None, sysroot: String::new() };
    let mut sc = Scanner::new(args, SPECS);
    loop {
        let found = match sc.next() {
            Ok(Some(f)) => f,
            Ok(None) => break,
            Err(e) => return Err(Stop::Usage(e.to_string())),
        };
        // "-e=cpu,node": the list of a short option starts after the "=".
        let list = found.value.as_ref().map(|v| v.strip_prefix('=').unwrap_or(v).to_string());
        match found.id {
            O_HELP => return Err(Stop::Help),
            O_VERSION => return Err(Stop::Version),
            O_ALL => plan.which = Some(Which::All),
            O_ONLINE => plan.which = Some(Which::Online),
            O_OFFLINE => plan.which = Some(Which::Offline),
            O_JSON => plan.json = true,
            O_HEX => plan.hex = true,
            O_SYSROOT => plan.sysroot = found.value.unwrap_or_default(),
            O_EXTENDED | O_PARSE => {
                let new = if found.id == O_EXTENDED { Format::Extended(list) } else { Format::Parse(list) };
                let same_kind = matches!((&plan.format, &new), (Format::Extended(_), Format::Extended(_)) | (Format::Parse(_), Format::Parse(_)));
                if plan.format != Format::Summary && !same_kind {
                    return Err(Stop::Fail("options --extended and --parse cannot be used together".to_string()));
                }
                plan.format = new;
            }
            O_REFUSED => return Err(Stop::Fail(format!("option {} is not supported by this implementation", found.spelled))),
            _ => unreachable!("option id without a handler"),
        }
    }
    if !sc.rest().is_empty() {
        return Err(Stop::Usage("bad usage".to_string()));
    }
    if plan.which.is_some() && plan.format == Format::Summary {
        return Err(Stop::Fail("options --all, --online and --offline may only be used with options --extended or --parse.".to_string()));
    }
    Ok(plan)
}

/// The columns to print: the given list, the defaults extended by a
/// "+list", or the defaults.
fn columns(list: &Option<String>, defaults: Vec<Column>) -> Result<Vec<Column>, String> {
    let Some(list) = list else {
        return Ok(defaults);
    };
    let (mut cols, names) = match list.strip_prefix('+') {
        Some(more) => (defaults, more),
        None => (Vec::new(), list.as_str()),
    };
    for name in names.split(',') {
        cols.push(Column::parse(name)?);
    }
    Ok(cols)
}

/// The default columns: those the machine has data for.
fn default_columns(m: &Machine, parse: bool) -> Vec<Column> {
    let any = |f: &dyn Fn(&Cpu) -> bool| m.cpus.iter().any(f);
    let mut cols = vec![Column::Cpu];
    if parse {
        // The fixed columns of the historical format.
        cols.extend([Column::Core, Column::Socket, Column::Node]);
    } else {
        let core = any(&|c| c.core.is_some());
        let socket = any(&|c| c.socket.is_some());
        let node = any(&|c| c.node.is_some());
        cols.extend([(node, Column::Node), (socket, Column::Socket), (core, Column::Core)].iter().filter(|x| x.0).map(|x| x.1));
    }
    if !m.cache_names.is_empty() {
        cols.push(Column::Cache);
    }
    if !parse {
        cols.push(Column::Online);
        if any(&|c| c.max_mhz.is_some()) {
            cols.push(Column::MaxMhz);
        }
        if any(&|c| c.min_mhz.is_some()) {
            cols.push(Column::MinMhz);
        }
    }
    cols
}

fn selected<'a>(m: &'a Machine, which: Which) -> Vec<&'a Cpu> {
    m.cpus.iter().filter(|c| which == Which::All || c.online == (which == Which::Online)).collect()
}

/// The readable per-CPU table: numbers to the right, lists to the left.
fn extended(m: &Machine, cols: &[Column], which: Which) -> String {
    let cpus = selected(m, which);
    if cpus.is_empty() {
        return String::new();
    }
    let heads: Vec<String> = cols.iter().map(|c| c.heading(m)).collect();
    let cells: Vec<Vec<String>> = cpus.iter().map(|cpu| cols.iter().map(|c| c.cell(cpu, "-")).collect()).collect();
    let width = |i: usize| cells.iter().map(|r| r[i].len()).chain([heads[i].len()]).max().unwrap_or(0);
    let mut out = String::new();
    for row in std::iter::once(&heads).chain(&cells) {
        let line: Vec<String> = row
            .iter()
            .enumerate()
            .map(|(i, v)| if cols[i] == Column::Cache { format!("{:<w$}", v, w = width(i)) } else { format!("{:>w$}", v, w = width(i)) })
            .collect();
        out.push_str(line.join(" ").trim_end());
        out.push('\n');
    }
    out
}

fn extended_json(m: &Machine, cols: &[Column], which: Which) -> String {
    let mut out = String::from("{\n   \"cpus\": [\n");
    let cpus = selected(m, which);
    // A column is a column of numbers only if every CPU has a value.
    let numeric: Vec<bool> = cols.iter().map(|col| *col != Column::Cache && cpus.iter().all(|cpu| col.cell(cpu, "-") != "-")).collect();
    for (n, cpu) in cpus.iter().enumerate() {
        out.push_str("      {\n");
        for (i, col) in cols.iter().enumerate() {
            let value = col.cell(cpu, "-");
            let text = match col {
                Column::Online => (if cpu.online { "true" } else { "false" }).to_string(),
                _ if numeric[i] => value,
                _ => format!("\"{}\"", json_escape(&value)),
            };
            let comma = if i + 1 < cols.len() { "," } else { "" };
            out.push_str(&format!("         \"{}\": {}{}\n", json_escape(&col.heading(m).to_ascii_lowercase()), text, comma));
        }
        out.push_str(if n + 1 < cpus.len() { "      },\n" } else { "      }\n" });
    }
    out.push_str("   ]\n}\n");
    out
}

/// The parsable format (lscpu(1), --parse). Without a column list it is
/// the historical layout, in which the caches follow an empty column and
/// are separated by commas; with a list, caches are one colon-separated
/// column.
fn parsable(m: &Machine, cols: &[Column], which: Which, compatible: bool) -> String {
    let mut out = String::from(
        "# The following is the parsable format, which can be fed to other\n\
         # programs. Each different item in every column has an unique ID\n\
         # starting usually from zero.\n",
    );
    let cache = |text: String| if compatible { format!(",{}", text.replace(':', ",")) } else { text };
    let heads: Vec<String> =
        cols.iter().map(|c| if *c == Column::Cache { cache(c.parse_heading(m)) } else { c.parse_heading(m) }).collect();
    out.push_str(&format!("# {}\n", heads.join(",")));
    for cpu in selected(m, which) {
        let row: Vec<String> = cols
            .iter()
            .map(|c| match c {
                Column::Cache => cache(c.cell(cpu, "")),
                Column::Online => if cpu.online { "Y" } else { "N" }.to_string(),
                _ => c.cell(cpu, ""),
            })
            .collect();
        out.push_str(&row.join(","));
        out.push('\n');
    }
    out
}

/// "gather_data_sampling" -> "Gather data sampling".
fn title(name: &str) -> String {
    let s = name.replace('_', " ");
    match s.chars().next() {
        Some(first) => first.to_ascii_uppercase().to_string() + &s[first.len_utf8()..],
        None => s,
    }
}

/// The summary: one (field, value) pair per line.
fn summary(m: &Machine, hex: bool) -> Vec<(String, String)> {
    let mut rows: Vec<(String, String)> = Vec::new();
    let mut add = |k: &str, v: String| rows.push((k.to_string(), v));

    let flags = m.field("flags").or_else(|| m.field("Features"));
    add("Architecture", std::env::consts::ARCH.to_string());
    // On x86, whose flag line is named "flags", the "lm" (long mode) flag
    // marks a 64-bit capable CPU.
    if let Some(f) = m.field("flags") {
        add("CPU op-mode(s)", if f.split_whitespace().any(|x| x == "lm") { "32-bit, 64-bit" } else { "32-bit" }.to_string());
    }
    add("Byte Order", if cfg!(target_endian = "little") { "Little Endian" } else { "Big Endian" }.to_string());
    add("CPU(s)", m.cpus.len().to_string());
    let (online, offline) = (m.online(), m.offline());
    if hex {
        add("On-line CPU(s) mask", topo::cpumask(&online));
        if !offline.is_empty() {
            add("Off-line CPU(s) mask", topo::cpumask(&offline));
        }
    } else {
        add("On-line CPU(s) list", topo::cpulist(&online));
        if !offline.is_empty() {
            add("Off-line CPU(s) list", topo::cpulist(&offline));
        }
    }

    // x86 names the vendor and model in words; Arm gives the numbers of
    // the main ID register, which are looked up here.
    let implementer = m.field("CPU implementer").and_then(topo::number);
    if let Some(v) = m.field("vendor_id") {
        add("Vendor ID", v.to_string());
    } else if let Some(code) = m.field("CPU implementer") {
        add("Vendor ID", implementer.and_then(topo::arm_implementer).map_or(code.to_string(), str::to_string));
    }
    if let Some(v) = m.field("model name").or_else(|| m.field("Model name")) {
        add("Model name", v.to_string());
    } else if implementer == Some(0x41) {
        if let Some(name) = m.field("CPU part").and_then(topo::number).and_then(topo::arm_part) {
            add("Model name", name.to_string());
        }
    }
    if let Some(v) = m.field("cpu family") {
        add("CPU family", v.to_string());
    }
    if let Some(v) = m.field("model") {
        add("Model", v.to_string());
    } else if let Some(v) = m.field("CPU revision") {
        add("Model", v.to_string());
    }

    // Counted over the online CPUs, whose topology the kernel reports.
    let running: Vec<&Cpu> = m.cpus.iter().filter(|c| c.online).collect();
    // The fullest core and the fullest socket give the figures: a core
    // with one of its threads offline does not make the others smaller.
    let mut threads: Vec<(u32, usize)> = Vec::new();
    let mut cores: Vec<(u32, Vec<u32>)> = Vec::new();
    for cpu in &running {
        let Some(core) = cpu.core else { continue };
        match threads.iter_mut().find(|(c, _)| *c == core) {
            Some(entry) => entry.1 += 1,
            None => threads.push((core, 1)),
        }
        let socket = cpu.socket.unwrap_or(0);
        match cores.iter_mut().find(|(s, _)| *s == socket) {
            Some(entry) if !entry.1.contains(&core) => entry.1.push(core),
            Some(_) => {}
            None => cores.push((socket, vec![core])),
        }
    }
    add("Thread(s) per core", threads.iter().map(|t| t.1).max().unwrap_or(1).to_string());
    add("Core(s) per socket", cores.iter().map(|c| c.1.len()).max().unwrap_or(1).to_string());
    add("Socket(s)", cores.len().max(1).to_string());
    if let Some(v) = m.field("stepping") {
        add("Stepping", v.to_string());
    } else if let (Some(variant), Some(revision)) = (m.field("CPU variant"), m.field("CPU revision")) {
        // Arm cores are known by revision "rNpM": variant N, revision M.
        match (implementer, topo::number(variant), topo::number(revision)) {
            (Some(0x41), Some(n), Some(p)) => add("Stepping", format!("r{}p{}", n, p)),
            _ => add("Stepping", variant.to_string()),
        }
    }
    if let Some(on) = m.boost {
        add("Frequency boost", if on { "enabled" } else { "disabled" }.to_string());
    }

    let fold = |f: &dyn Fn(&Cpu) -> Option<f64>, pick: fn(f64, f64) -> f64| running.iter().filter_map(|c| f(c)).reduce(pick);
    if let Some(v) = fold(&|c| c.max_mhz, f64::max) {
        add("CPU max MHz", format!("{:.4}", v));
    }
    if let Some(v) = fold(&|c| c.min_mhz, f64::min) {
        add("CPU min MHz", format!("{:.4}", v));
    }
    if let Some(v) = m.field("bogomips").or_else(|| m.field("BogoMIPS")) {
        add("BogoMIPS", v.to_string());
    }
    if let Some(v) = flags {
        add("Flags", v.to_string());
    }
    // All caches of a kind together, and how many there are.
    for (i, name) in m.cache_names.iter().enumerate() {
        let count = m.cache_instances[i];
        // A cache whose size the kernel does not give has no line.
        if let Some(one) = topo::size_bytes(&m.cache_sizes[i]) {
            let value = format!("{} ({} instance{})", topo::human_size(one * count as u64), count, if count == 1 { "" } else { "s" });
            add(&format!("{} cache", name), value);
        }
    }
    if !m.nodes.is_empty() {
        add("NUMA node(s)", m.nodes.len().to_string());
        for (n, list) in &m.nodes {
            let ids = jxutil::sysfs::parse_cpulist(list);
            add(&format!("NUMA node{} CPU(s)", n), if hex { topo::cpumask(&ids) } else { topo::cpulist(&ids) });
        }
    }
    for (name, text) in &m.vulnerabilities {
        // The kernel writes "Mitigation: ..."; the colon would read as a
        // second field separator.
        add(&format!("Vulnerability {}", title(name)), text.replace(':', ";"));
    }
    rows
}

fn summary_json(rows: &[(String, String)]) -> String {
    let mut out = String::from("{\n   \"lscpu\": [\n");
    for (i, (k, v)) in rows.iter().enumerate() {
        let comma = if i + 1 < rows.len() { "," } else { "" };
        // Field names carry their colon, as in the reference output.
        out.push_str(&format!("      {{\"field\": \"{}:\", \"data\": \"{}\"}}{}\n", json_escape(k), json_escape(v), comma));
    }
    out.push_str("   ]\n}\n");
    out
}

fn print_help() {
    println!("Usage:");
    println!(" lscpu [options]");
    println!();
    println!("Display information about the CPU architecture.");
    println!();
    println!("Options:");
    println!(" -a, --all               print both online and offline CPUs (default for -e)");
    println!(" -b, --online            print online CPUs only (default for -p)");
    println!(" -c, --offline           print offline CPUs only");
    println!(" -J, --json              use JSON for default or extended format");
    println!(" -e, --extended[=<list>] print out an extended readable format");
    println!(" -p, --parse[=<list>]    print out a parsable format");
    println!(" -s, --sysroot <dir>     use specified directory as system root");
    println!(" -x, --hex               print hexadecimal masks rather than lists of CPUs");
    println!();
    println!(" -h, --help              display this help");
    println!(" -V, --version           display version");
    println!();
    println!("Available output columns for -e or -p:");
    println!("       CPU  logical CPU number");
    println!("      CORE  logical core number");
    println!("    SOCKET  logical socket number");
    println!("      NODE  logical NUMA node number");
    println!("     CACHE  shows how caches are shared between CPUs");
    println!("    ONLINE  shows if Linux currently makes use of the CPU");
    println!("    MAXMHZ  shows the maximum MHz of the CPU");
    println!("    MINMHZ  shows the minimum MHz of the CPU");
    println!();
    println!("Not implemented (refused): -B/--bytes, -C/--caches, -r/--raw, -y/--physical,");
    println!("--hierarchic, --output-all, and the columns {}.", OTHER_COLUMNS.join(", "));
}

fn run(plan: &Plan) -> Result<String, String> {
    let m = Machine::read(&plan.sysroot).map_err(|e| jxutil::plain(&e))?;
    match &plan.format {
        Format::Summary => {
            let rows = summary(&m, plan.hex);
            if plan.json {
                Ok(summary_json(&rows))
            } else {
                Ok(jxutil::table::format_kv(&rows))
            }
        }
        Format::Extended(list) => {
            let cols = columns(list, default_columns(&m, false))?;
            let which = plan.which.unwrap_or(Which::All);
            Ok(if plan.json { extended_json(&m, &cols, which) } else { extended(&m, &cols, which) })
        }
        Format::Parse(list) => {
            let cols = columns(list, default_columns(&m, true))?;
            Ok(parsable(&m, &cols, plan.which.unwrap_or(Which::Online), list.is_none()))
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let plan = match parse(&args) {
        Ok(p) => p,
        Err(Stop::Help) => {
            print_help();
            return ExitCode::SUCCESS;
        }
        Err(Stop::Version) => {
            println!("{}", VERSION);
            return ExitCode::SUCCESS;
        }
        Err(Stop::Usage(m)) => return ExitCode::from(jxutil::opts::usage_error("lscpu", &m)),
        Err(Stop::Fail(m)) => {
            eprintln!("lscpu: {}", m);
            return ExitCode::FAILURE;
        }
    };
    match run(&plan) {
        Ok(text) => {
            print!("{}", text);
            ExitCode::SUCCESS
        }
        Err(m) => {
            eprintln!("lscpu: {}", m);
            ExitCode::FAILURE
        }
    }
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(words: &[&str]) -> Result<Plan, Stop> {
        let v: Vec<String> = words.iter().map(|s| s.to_string()).collect();
        parse(&v)
    }

    fn fail(words: &[&str]) -> String {
        match p(words) {
            Err(Stop::Fail(m)) | Err(Stop::Usage(m)) => m,
            other => panic!("{:?} -> {:?}", words, other),
        }
    }

    #[test]
    fn formats_and_lists() {
        assert_eq!(p(&[]).unwrap().format, Format::Summary);
        assert_eq!(p(&["-e"]).unwrap().format, Format::Extended(None));
        assert_eq!(p(&["--extended"]).unwrap().format, Format::Extended(None));
        assert_eq!(p(&["-e=cpu,core"]).unwrap().format, Format::Extended(Some("cpu,core".to_string())));
        assert_eq!(p(&["--extended=CPU,SOCKET"]).unwrap().format, Format::Extended(Some("CPU,SOCKET".to_string())));
        assert_eq!(p(&["-p"]).unwrap().format, Format::Parse(None));
        assert_eq!(p(&["-p=cpu,core"]).unwrap().format, Format::Parse(Some("cpu,core".to_string())));
        assert_eq!(p(&["--parse=+ONLINE"]).unwrap().format, Format::Parse(Some("+ONLINE".to_string())));
        let plan = p(&["-J", "-x", "-s", "/mnt"]).unwrap();
        assert!(plan.json && plan.hex);
        assert_eq!(plan.sysroot, "/mnt");
        assert_eq!(p(&["-e", "-c"]).unwrap().which, Some(Which::Offline));
        assert_eq!(p(&["-ae"]).unwrap().which, Some(Which::All));
        assert_eq!(p(&["-p", "-b"]).unwrap().which, Some(Which::Online));
        assert_eq!(p(&["--help"]), Err(Stop::Help));
        assert_eq!(p(&["-V"]), Err(Stop::Version));
    }

    #[test]
    fn refusals() {
        let only = "options --all, --online and --offline may only be used with options --extended or --parse.";
        assert_eq!(fail(&["-a"]), only);
        assert_eq!(fail(&["-b"]), only);
        assert_eq!(fail(&["-c"]), only);
        assert_eq!(fail(&["-e", "-p"]), "options --extended and --parse cannot be used together");
        // A list must be attached; a separate word is an operand.
        assert_eq!(fail(&["-e", "cpu"]), "bad usage");
        assert_eq!(fail(&["extra"]), "bad usage");
        assert_eq!(fail(&["--bogus"]), "unrecognized option '--bogus'");
        assert_eq!(fail(&["-Z"]), "invalid option -- 'Z'");
        assert_eq!(fail(&["-s"]), "option requires an argument -- 's'");
        for (words, name) in [
            (&["-C"][..], "-C"),
            (&["--caches=NAME"], "--caches"),
            (&["-B"], "-B"),
            (&["-e", "-r"], "-r"),
            (&["-y"], "-y"),
            (&["--hierarchic"], "--hierarchic"),
            (&["-e", "--output-all"], "--output-all"),
        ] {
            assert_eq!(fail(words), format!("option {} is not supported by this implementation", name), "{:?}", words);
        }
    }

    #[test]
    fn column_names() {
        assert_eq!(Column::parse("cpu"), Ok(Column::Cpu));
        assert_eq!(Column::parse("MaxMHz"), Ok(Column::MaxMhz));
        assert_eq!(Column::parse("BOGUS"), Err("unknown column: BOGUS".to_string()));
        assert_eq!(Column::parse("mhz"), Err("column MHZ is not supported by this implementation".to_string()));
        let d = vec![Column::Cpu, Column::Core];
        assert_eq!(columns(&None, d.clone()), Ok(d.clone()));
        assert_eq!(columns(&Some("node,cpu".to_string()), d.clone()), Ok(vec![Column::Node, Column::Cpu]));
        assert_eq!(columns(&Some("+online".to_string()), d.clone()), Ok(vec![Column::Cpu, Column::Core, Column::Online]));
        assert!(columns(&Some("cpu,,core".to_string()), d).is_err());
    }

    #[test]
    fn small_formatters() {
        assert_eq!(title("gather_data_sampling"), "Gather data sampling");
        assert_eq!(title("spectre_v2"), "Spectre v2");
        assert_eq!(json_escape("a\"b\\c\n"), "a\\\"b\\\\c\\n");
    }
}
