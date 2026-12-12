use super::*;

#[test]
fn workloads_keep_their_own_options_and_argument_boundaries() {
    let argv = ["./a program", "--help", "--", "hello world", "", "a;b"].map(OsString::from);
    let path = Path::new("a trace.trace");
    let options = Path::new("options.json");
    let timed = time_profiler(&argv, path, options, Some(3));
    let perf = perf_record(&argv, Path::new("raw data"));
    for (tool, flags) in [
        (timed, &["--time-limit", "3s", "--launch", "--"][..]),
        (perf, &["-o", "raw data", "--"][..]),
    ] {
        let mut tail: Vec<_> = flags.iter().map(std::ffi::OsStr::new).collect();
        tail.extend(argv.iter().map(OsString::as_os_str));
        assert!(tool.get_args().collect::<Vec<_>>().ends_with(&tail));
    }
    let unlimited = time_profiler(&argv, path, options, None);
    assert!(!unlimited.get_args().any(|a| a == "--time-limit"));
}

#[test]
fn perf_fields_match_the_importer_instructions() {
    let script = perf_script(Path::new("perf.data"));
    let args = script
        .get_args()
        .map(|a| a.to_str().unwrap())
        .collect::<Vec<_>>()
        .join(" ");
    assert_eq!(
        format!("perf {args} > perf.txt"),
        crate::import::stacks::PERF_EXPORT
    );
}

#[test]
fn invalid_requests_fail_before_launching_a_command() {
    assert!(record(&[], None, None).is_err());
    assert!(record(&[OsString::new()], None, None).is_err());
    assert!(record(&["missing".into()], None, Some(0)).is_err());
    assert!(destination(Some(Path::new("perf.data")), "perf", "id").is_err());
    let existing = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    assert!(
        destination(Some(&existing), "toml", "id")
            .unwrap_err()
            .contains("already exists")
    );
}

#[test]
fn default_paths_live_in_the_working_directory() {
    for extension in ["trace", "perf"] {
        let path = destination(None, extension, "test-id").unwrap();
        assert_eq!(
            path,
            std::env::current_dir()
                .unwrap()
                .join(format!("profile-test-id.{extension}"))
        );
    }
}

#[cfg(unix)]
#[test]
fn perf_export_requires_success_and_never_replaces_a_profile() {
    let path = std::env::temp_dir().join(format!("profile-{}.perf", std::process::id()));
    let mut failed = Command::new("false");
    assert!(
        export_perf(&mut failed, &path)
            .unwrap_err()
            .contains("perf script failed")
    );
    let mut empty = Command::new("true");
    assert!(
        export_perf(&mut empty, &path)
            .unwrap_err()
            .contains("no perf samples")
    );
    assert!(!path.exists());
    let sample = "worker 7/7 [000] 1.100: cpu-clock:u: 10 run (worker)\n";
    let mut script = Command::new("printf");
    script.args(["%s", sample]);
    export_perf(&mut script, &path).unwrap();
    let mut replacement = Command::new("printf");
    replacement.arg("replacement");
    assert!(export_perf(&mut replacement, &path).is_err());
    let crate::import::Recording::Stacks(profile) = crate::import::Recording::open(&path).unwrap()
    else {
        panic!()
    };
    fs::remove_file(path).unwrap();
    assert_eq!(profile.tracks[0].records.len(), 1);
}
