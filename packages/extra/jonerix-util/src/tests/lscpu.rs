//! lscpu against three described machines (tests/fixtures): a Raspberry
//! Pi 5, the same board as its own kernel describes it (four NUMA nodes
//! that each list every CPU, cache IDs, cpufreq/boost), and a two-socket
//! x86 server with hyper-threading and one CPU offline. The expected text
//! is what the reference implementation prints for the same trees, less
//! the columns and rows this implementation does not have (MHZ, "CPU(s)
//! scaling MHz").

mod common;
use common::{run, Run, Scratch};

const LSCPU: &str = env!("CARGO_BIN_EXE_lscpu");
const PI5: &str = include_str!("fixtures/lscpu-pi5.txt");
const X86: &str = include_str!("fixtures/lscpu-x86-2s.txt");
const PI5_NUMA: &str = include_str!("fixtures/lscpu-pi5-numa.txt");

/// Write the files a manifest lists below a scratch directory.
fn root(tag: &str, manifest: &str) -> Scratch {
    let s = Scratch::new(tag);
    for line in manifest.lines().filter(|l| !l.starts_with('#') && !l.is_empty()) {
        let (path, content) = line.split_once('=').expect("path=content");
        let file = s.0.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, content.replace("\\n", "\n").replace("\\t", "\t") + "\n").unwrap();
    }
    s
}

fn lscpu(root: &Scratch, args: &[&str]) -> Run {
    let dir = root.0.to_string_lossy().into_owned();
    let mut all = vec!["-s", dir.as_str()];
    all.extend_from_slice(args);
    run(LSCPU, &all)
}

fn ok(root: &Scratch, args: &[&str]) -> String {
    let r = lscpu(root, args);
    assert_eq!(r.code, Some(0), "lscpu {:?}\n{}", args, r.describe());
    assert!(r.err.is_empty(), "lscpu {:?}\n{}", args, r.describe());
    r.out
}

/// The summary as (field, value) pairs.
fn fields(text: &str) -> Vec<(String, String)> {
    text.lines().map(|l| l.split_once(':').map(|(k, v)| (k.to_string(), v.trim().to_string())).expect(l)).collect()
}

fn value<'a>(rows: &'a [(String, String)], key: &str) -> Option<&'a str> {
    rows.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

const PARSE_HEADER: &str = "# The following is the parsable format, which can be fed to other\n# programs. Each different item in every column has an unique ID\n# starting usually from zero.\n";

#[test]
fn pi5_summary_names_the_arm_core() {
    let r = root("lscpu-pi5", PI5);
    let rows = fields(&ok(&r, &[]));
    let expect = [
        ("Byte Order", "Little Endian"),
        ("CPU(s)", "4"),
        ("On-line CPU(s) list", "0-3"),
        ("Vendor ID", "ARM"),
        ("Model name", "Cortex-A76"),
        ("Model", "1"),
        ("Thread(s) per core", "1"),
        ("Core(s) per socket", "4"),
        ("Socket(s)", "1"),
        ("Stepping", "r4p1"),
        ("CPU max MHz", "2400.0000"),
        ("CPU min MHz", "1500.0000"),
        ("BogoMIPS", "108.00"),
        ("Flags", "fp asimd evtstrm aes pmull sha1 sha2 crc32 atomics fphp asimdhp cpuid asimdrdm lrcpc dcpop asimddp"),
        ("L1d cache", "256 KiB (4 instances)"),
        ("L1i cache", "256 KiB (4 instances)"),
        ("L2 cache", "2 MiB (4 instances)"),
        ("L3 cache", "2 MiB (1 instance)"),
        ("Vulnerability Meltdown", "Not affected"),
        ("Vulnerability Spectre v1", "Mitigation; __user pointer sanitization"),
    ];
    // Architecture is that of the machine running the test; the rest in order.
    assert_eq!(rows[0].0, "Architecture");
    let got: Vec<(&str, &str)> = rows[1..].iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    assert_eq!(got, expect);
    // A cache without a size has no summary line, and still has its column.
    for n in 0..4 {
        std::fs::remove_file(r.0.join(format!("sys/devices/system/cpu/cpu{}/cache/index3/size", n))).unwrap();
    }
    let fewer = fields(&ok(&r, &[]));
    assert_eq!(value(&fewer, "L3 cache"), None);
    assert_eq!(value(&fewer, "L2 cache"), Some("2 MiB (4 instances)"));
    assert!(ok(&r, &["-e"]).starts_with("CPU SOCKET CORE L1d:L1i:L2:L3 ONLINE"));
    // No x86-only rows.
    assert_eq!(value(&rows, "CPU op-mode(s)"), None);
    assert_eq!(value(&rows, "CPU family"), None);
    // Values line up in one column.
    let out = ok(&r, &[]);
    let col = out.lines().next().unwrap().find("aarch64").or_else(|| out.lines().next().unwrap().find("x86_64")).unwrap();
    assert!(out.lines().all(|l| l.as_bytes()[col - 1] == b' ' && l.as_bytes()[col] != b' '), "{}", out);
}

#[test]
fn pi5_tables() {
    let r = root("lscpu-pi5-t", PI5);
    assert_eq!(
        ok(&r, &["-e"]),
        "CPU SOCKET CORE L1d:L1i:L2:L3 ONLINE    MAXMHZ    MINMHZ\n\
         \x20 0      0    0 0:0:0:0          yes 2400.0000 1500.0000\n\
         \x20 1      0    1 1:1:1:0          yes 2400.0000 1500.0000\n\
         \x20 2      0    2 2:2:2:0          yes 2400.0000 1500.0000\n\
         \x20 3      0    3 3:3:3:0          yes 2400.0000 1500.0000\n"
    );
    assert_eq!(
        ok(&r, &["-p"]),
        format!("{}# CPU,Core,Socket,Node,,L1d,L1i,L2,L3\n0,0,0,,,0,0,0,0\n1,1,0,,,1,1,1,0\n2,2,0,,,2,2,2,0\n3,3,0,,,3,3,3,0\n", PARSE_HEADER)
    );
    assert_eq!(
        ok(&r, &["-p=+online"]),
        format!("{}# CPU,Core,Socket,Node,L1d:L1i:L2:L3,Online\n0,0,0,,0:0:0:0,Y\n1,1,0,,1:1:1:0,Y\n2,2,0,,2:2:2:0,Y\n3,3,0,,3:3:3:0,Y\n", PARSE_HEADER)
    );
    // No CPU is offline: nothing to list, and that is not an error.
    assert_eq!(ok(&r, &["-e", "-c"]), "");
    assert_eq!(ok(&r, &["-p", "-c"]), format!("{}# CPU,Core,Socket,Node,,L1d,L1i,L2,L3\n", PARSE_HEADER));
    // Every value present: JSON numbers.
    let json = ok(&r, &["-e", "-J"]);
    assert!(json.starts_with("{\n   \"cpus\": [\n      {\n         \"cpu\": 0,\n         \"socket\": 0,\n         \"core\": 0,\n         \"l1d:l1i:l2:l3\": \"0:0:0:0\",\n         \"online\": true,\n         \"maxmhz\": 2400.0000,\n         \"minmhz\": 1500.0000\n      },\n"), "{}", json);
    assert!(json.ends_with("      }\n   ]\n}\n"), "{}", json);
    assert_eq!(ok(&r, &["-x"]).lines().find(|l| l.starts_with("On-line")).map(|l| l.split_whitespace().last().unwrap().to_string()), Some("f".to_string()));
}

#[test]
fn pi5_as_its_kernel_describes_it() {
    let r = root("lscpu-pi5-numa", PI5_NUMA);
    // The whole summary as the reference prints it: values one space
    // after the longest label, "Frequency boost" from cpufreq/boost.
    let out = ok(&r, &[]);
    let (first, rest) = out.split_once('\n').unwrap();
    assert!(first.starts_with("Architecture:                            "), "{}", first);
    assert_eq!(rest, include_str!("fixtures/lscpu-pi5-numa.summary"));
    let hex = ok(&r, &["-x"]);
    assert_eq!(hex.split_once('\n').unwrap().1, include_str!("fixtures/lscpu-pi5-numa.hex"));
    // Every node lists every CPU: a CPU belongs to the first of them.
    // Caches with an ID file are numbered by it (L2 here), the others
    // by first appearance.
    assert_eq!(
        ok(&r, &["-e"]),
        "CPU NODE SOCKET CORE L1d:L1i:L2:L3 ONLINE    MAXMHZ    MINMHZ\n\
         \x20 0    0      0    0 0:0:0:0          yes 2400.0000 1500.0000\n\
         \x20 1    0      0    1 1:1:256:0        yes 2400.0000 1500.0000\n\
         \x20 2    0      0    2 2:2:512:0        yes 2400.0000 1500.0000\n\
         \x20 3    0      0    3 3:3:768:0        yes 2400.0000 1500.0000\n"
    );
    assert_eq!(
        ok(&r, &["-p"]),
        format!("{}# CPU,Core,Socket,Node,,L1d,L1i,L2,L3\n0,0,0,0,,0,0,0,0\n1,1,0,0,,1,1,256,0\n2,2,0,0,,2,2,512,0\n3,3,0,0,,3,3,768,0\n", PARSE_HEADER)
    );
    assert_eq!(
        ok(&r, &["-p=+online"]),
        format!("{}# CPU,Core,Socket,Node,L1d:L1i:L2:L3,Online\n0,0,0,0,0:0:0:0,Y\n1,1,0,0,1:1:256:0,Y\n2,2,0,0,2:2:512:0,Y\n3,3,0,0,3:3:768:0,Y\n", PARSE_HEADER)
    );
    assert_eq!(ok(&r, &["-e=cpu,node,cache"]), "CPU NODE L1d:L1i:L2:L3\n  0    0 0:0:0:0\n  1    0 1:1:256:0\n  2    0 2:2:512:0\n  3    0 3:3:768:0\n");
    // Boost on.
    std::fs::write(r.0.join("sys/devices/system/cpu/cpufreq/boost"), "1\n").unwrap();
    assert_eq!(value(&fields(&ok(&r, &[])), "Frequency boost"), Some("enabled"));
}

#[test]
fn x86_two_sockets_with_an_offline_cpu() {
    let r = root("lscpu-x86", X86);
    let rows = fields(&ok(&r, &[]));
    let expect = [
        ("CPU op-mode(s)", "32-bit, 64-bit"),
        ("Byte Order", "Little Endian"),
        ("CPU(s)", "8"),
        ("On-line CPU(s) list", "0-5,7"),
        ("Off-line CPU(s) list", "6"),
        ("Vendor ID", "GenuineIntel"),
        ("Model name", "Intel(R) Xeon(R) Gold 6130 CPU @ 2.10GHz"),
        ("CPU family", "6"),
        ("Model", "85"),
        ("Thread(s) per core", "2"),
        ("Core(s) per socket", "2"),
        ("Socket(s)", "2"),
        ("Stepping", "4"),
        ("CPU max MHz", "3700.0000"),
        ("CPU min MHz", "1000.0000"),
        ("BogoMIPS", "4200.00"),
        ("Flags", "fpu vme de pse tsc msr pae mce cx8 lm constant_tsc"),
        ("L1d cache", "128 KiB (4 instances)"),
        ("L1i cache", "128 KiB (4 instances)"),
        ("L2 cache", "4 MiB (4 instances)"),
        ("L3 cache", "44 MiB (2 instances)"),
        ("NUMA node(s)", "2"),
        ("NUMA node0 CPU(s)", "0,1,4,5"),
        ("NUMA node1 CPU(s)", "2,3,7"),
        ("Vulnerability Gather data sampling", "Not affected"),
        ("Vulnerability Spectre v2", "Mitigation; Retpolines"),
    ];
    let got: Vec<(&str, &str)> = rows[1..].iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    assert_eq!(got, expect);
    // Values start one space after the longest label and its colon.
    let text = ok(&r, &[]);
    assert!(text.contains("\nVulnerability Gather data sampling: Not affected\n"), "{}", text);
    assert!(text.contains("\nCPU(s):                             8\n"), "{}", text);

    let hex = fields(&ok(&r, &["-x"]));
    assert_eq!(value(&hex, "On-line CPU(s) mask"), Some("bf"));
    assert_eq!(value(&hex, "Off-line CPU(s) mask"), Some("40"));
    assert_eq!(value(&hex, "NUMA node1 CPU(s)"), Some("8c"));
    assert_eq!(value(&hex, "On-line CPU(s) list"), None);
}

#[test]
fn x86_tables() {
    let r = root("lscpu-x86-t", X86);
    // Core numbers are per (socket, core) pair: core ID 0 exists in both sockets.
    let all = "CPU NODE SOCKET CORE L1d:L1i:L2:L3 ONLINE    MAXMHZ    MINMHZ\n\
               \x20 0    0      0    0 0:0:0:0          yes 3700.0000 1000.0000\n\
               \x20 1    0      0    1 1:1:1:0          yes 3700.0000 1000.0000\n\
               \x20 2    1      1    2 2:2:2:1          yes 3700.0000 1000.0000\n\
               \x20 3    1      1    3 3:3:3:1          yes 3700.0000 1000.0000\n\
               \x20 4    0      0    0 0:0:0:0          yes 3700.0000 1000.0000\n\
               \x20 5    0      0    1 1:1:1:0          yes 3700.0000 1000.0000\n\
               \x20 6    -      -    - -                 no         -         -\n\
               \x20 7    1      1    3 3:3:3:1          yes 3700.0000 1000.0000\n";
    assert_eq!(ok(&r, &["-e"]), all);
    assert_eq!(ok(&r, &["--extended"]), all);
    assert_eq!(ok(&r, &["-e", "-a"]), all);
    let online: String = all.lines().filter(|l| !l.starts_with("  6")).map(|l| format!("{}\n", l)).collect();
    assert_eq!(ok(&r, &["-e", "-b"]), online);
    assert_eq!(ok(&r, &["-e", "--online"]), online);
    assert_eq!(
        ok(&r, &["-e", "-c"]),
        "CPU NODE SOCKET CORE L1d:L1i:L2:L3 ONLINE MAXMHZ MINMHZ\n\
         \x20 6    -      -    - -                 no      -      -\n"
    );
    assert_eq!(
        ok(&r, &["-e=cpu,core,socket,node,cache,online,maxmhz,minmhz"]).lines().take(3).collect::<Vec<_>>(),
        [
            "CPU CORE SOCKET NODE L1d:L1i:L2:L3 ONLINE    MAXMHZ    MINMHZ",
            "  0    0      0    0 0:0:0:0          yes 3700.0000 1000.0000",
            "  1    1      0    0 1:1:1:0          yes 3700.0000 1000.0000",
        ]
    );
    assert_eq!(ok(&r, &["--extended=CPU,SOCKET"]).lines().nth(3), Some("  2      1"));
    assert_eq!(ok(&r, &["-e=+MAXMHZ"]).lines().next(), Some("CPU NODE SOCKET CORE L1d:L1i:L2:L3 ONLINE    MAXMHZ    MINMHZ    MAXMHZ"));

    let head = format!("{}# CPU,Core,Socket,Node,,L1d,L1i,L2,L3\n", PARSE_HEADER);
    let rows = "0,0,0,0,,0,0,0,0\n1,1,0,0,,1,1,1,0\n2,2,1,1,,2,2,2,1\n3,3,1,1,,3,3,3,1\n4,0,0,0,,0,0,0,0\n5,1,0,0,,1,1,1,0\n";
    assert_eq!(ok(&r, &["-p"]), format!("{}{}7,3,1,1,,3,3,3,1\n", head, rows));
    assert_eq!(ok(&r, &["--parse"]), ok(&r, &["-p"]));
    assert_eq!(ok(&r, &["-p", "-a"]), format!("{}{}6,,,,,\n7,3,1,1,,3,3,3,1\n", head, rows));
    assert_eq!(ok(&r, &["-p", "-c"]), format!("{}6,,,,,\n", head));
    // -J does not apply to the parsable format.
    assert_eq!(ok(&r, &["-J", "-p"]), ok(&r, &["-p"]));
    assert_eq!(
        ok(&r, &["-p=cpu,core,socket,node,cache,online,maxmhz,minmhz"]),
        format!(
            "{}# CPU,Core,Socket,Node,L1d:L1i:L2:L3,Online,Maxmhz,Minmhz\n\
             0,0,0,0,0:0:0:0,Y,3700.0000,1000.0000\n\
             1,1,0,0,1:1:1:0,Y,3700.0000,1000.0000\n\
             2,2,1,1,2:2:2:1,Y,3700.0000,1000.0000\n\
             3,3,1,1,3:3:3:1,Y,3700.0000,1000.0000\n\
             4,0,0,0,0:0:0:0,Y,3700.0000,1000.0000\n\
             5,1,0,0,1:1:1:0,Y,3700.0000,1000.0000\n\
             7,3,1,1,3:3:3:1,Y,3700.0000,1000.0000\n",
            PARSE_HEADER
        )
    );
    assert_eq!(ok(&r, &["-p=cpu,core"]).lines().last(), Some("7,3"));

    // A CPU without values turns its columns into strings.
    let json = ok(&r, &["-e", "-J"]);
    assert!(json.contains("      {\n         \"cpu\": 5,\n         \"node\": \"0\",\n         \"socket\": \"0\",\n         \"core\": \"1\",\n         \"l1d:l1i:l2:l3\": \"1:1:1:0\",\n         \"online\": true,\n         \"maxmhz\": \"3700.0000\",\n         \"minmhz\": \"1000.0000\"\n      },\n"), "{}", json);
    assert!(json.contains("         \"cpu\": 6,\n         \"node\": \"-\",\n         \"socket\": \"-\",\n         \"core\": \"-\",\n         \"l1d:l1i:l2:l3\": \"-\",\n         \"online\": false,\n         \"maxmhz\": \"-\",\n         \"minmhz\": \"-\"\n"), "{}", json);
}

#[test]
fn summary_json_uses_the_reference_field_names() {
    let r = root("lscpu-json", X86);
    let json = ok(&r, &["-J"]);
    assert!(json.starts_with("{\n   \"lscpu\": [\n      {\"field\": \"Architecture:\", \"data\": \""), "{}", json);
    assert!(json.contains("{\"field\": \"CPU(s):\", \"data\": \"8\"},"), "{}", json);
    assert!(json.contains("{\"field\": \"Model name:\", \"data\": \"Intel(R) Xeon(R) Gold 6130 CPU @ 2.10GHz\"},"), "{}", json);
    assert!(json.contains("{\"field\": \"Vulnerability Spectre v2:\", \"data\": \"Mitigation; Retpolines\"}\n   ]\n}\n"), "{}", json);
    assert_eq!(ok(&r, &["--json"]), json);
    // One object per summary line.
    assert_eq!(json.matches("\"field\"").count(), ok(&r, &[]).lines().count());
}

#[test]
fn options_are_checked_not_ignored() {
    let r = root("lscpu-opts", PI5);
    let only = "lscpu: options --all, --online and --offline may only be used with options --extended or --parse.\n";
    for (args, err) in [
        (&["-a"][..], only.to_string()),
        (&["-b"], only.to_string()),
        (&["-c"], only.to_string()),
        (&["-e", "-p"], "lscpu: options --extended and --parse cannot be used together\n".to_string()),
        (&["-p=CPU,BOGUS"], "lscpu: unknown column: BOGUS\n".to_string()),
        (&["-e=cpu,mhz"], "lscpu: column MHZ is not supported by this implementation\n".to_string()),
        (&["-p=cpu,,core"], "lscpu: unknown column: \n".to_string()),
        (&["-C"], "lscpu: option -C is not supported by this implementation\n".to_string()),
        (&["-B"], "lscpu: option -B is not supported by this implementation\n".to_string()),
        (&["-e", "-r"], "lscpu: option -r is not supported by this implementation\n".to_string()),
        (&["-y"], "lscpu: option -y is not supported by this implementation\n".to_string()),
        (&["--hierarchic"], "lscpu: option --hierarchic is not supported by this implementation\n".to_string()),
        (&["-e", "--output-all"], "lscpu: option --output-all is not supported by this implementation\n".to_string()),
        (&["--bogus"], "lscpu: unrecognized option '--bogus'\nTry 'lscpu --help' for more information.\n".to_string()),
        (&["-Z"], "lscpu: invalid option -- 'Z'\nTry 'lscpu --help' for more information.\n".to_string()),
        (&["extra"], "lscpu: bad usage\nTry 'lscpu --help' for more information.\n".to_string()),
        (&["-e", "cpu"], "lscpu: bad usage\nTry 'lscpu --help' for more information.\n".to_string()),
    ] {
        let run = lscpu(&r, args);
        assert_eq!(run.code, Some(1), "{:?}: {}", args, run.describe());
        assert!(run.out.is_empty(), "{:?} printed: {}", args, run.out);
        assert_eq!(run.err, err, "{:?}", args);
    }
    let run = run(LSCPU, &["-s", "/nonexistent"]);
    assert_eq!(run.code, Some(1));
    assert!(run.err.starts_with("lscpu: failed to determine number of CPUs: /nonexistent/sys/devices/system/cpu"), "{}", run.err);
    let run = common::run(LSCPU, &["-s"]);
    assert_eq!(run.code, Some(1));
    assert!(run.err.contains("option requires an argument -- 's'"), "{}", run.err);
}

#[test]
fn help_version_and_the_running_machine() {
    let help = run(LSCPU, &["--help"]);
    assert_eq!(help.code, Some(0));
    for needle in ["-e, --extended[=<list>]", "-p, --parse[=<list>]", "-s, --sysroot <dir>", "-x, --hex", "-J, --json", "MAXMHZ", "Not implemented (refused)"] {
        assert!(help.out.contains(needle), "help lacks {:?}:\n{}", needle, help.out);
    }
    assert_eq!(run(LSCPU, &["-V"]).out.trim(), concat!("lscpu from jonerix-util ", env!("CARGO_PKG_VERSION")));
    // On the machine running the tests: whatever it is, the summary and
    // the tables describe the same number of CPUs.
    let live = run(LSCPU, &[]);
    assert_eq!(live.code, Some(0), "{}", live.describe());
    let rows = fields(&live.out);
    let count: usize = value(&rows, "CPU(s)").unwrap().parse().unwrap();
    assert!(count >= 1);
    let table = run(LSCPU, &["-e"]);
    assert_eq!(table.code, Some(0), "{}", table.describe());
    assert_eq!(table.out.lines().count(), count + 1, "{}", table.out);
    let parse = run(LSCPU, &["-p", "-a"]);
    assert_eq!(parse.out.lines().filter(|l| !l.starts_with('#')).count(), count, "{}", parse.out);
}
