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

#[cfg(unix)]
#[test]
fn saved_trace_after_a_failed_recording_suggests_a_read_only_summary() {
    use std::os::unix::process::ExitStatusExt;

    let status = std::process::ExitStatus::from_raw(54 << 8);
    let error = instruments_status(status, Path::new(".")).unwrap_err();
    assert!(error.contains(&status.to_string()));
    assert!(error.contains("profiler load '.' --summary"), "{error}");
}

#[test]
fn perf_preflight_defers_only_the_missing_event_modifier() {
    let prior = crate::import::stacks::perf(
        "app 7/7 1.0: cpu-clock:u: 10 run (app)
         app 7/7 1.0: cpu-clock: 10 run (app)
         app 7/7 1.0: cpu-clock:k: 10 run (app)
         app 7/7 1.0: cycles:u: 10 run (app)",
    )
    .unwrap();
    let candidates = |index| crate::evidence::baseline_candidates(&prior, index, perf_baseline);
    assert_eq!(candidates(None).unwrap(), [0, 1]);
    assert!(candidates(Some(2)).is_err());
    assert!(candidates(Some(3)).is_err());
    assert!(crate::evidence::baseline(&prior.tracks[0], &(0..1), &prior, Some(1), None).is_err());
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
fn perf_export_rejects_unusable_text_before_publishing() {
    use std::os::unix::ffi::OsStrExt;
    let dir = std::env::temp_dir().join(format!("profile-bad-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let raw = dir.join("perf.data");
    let path = dir.join("run.perf");
    fs::write(&raw, b"recoverable").unwrap();
    for (payload, message) in [
        (b"\xff".as_slice(), "UTF-8"),
        (b"# perf script\n", "no perf samples"),
        (b"worker 7/7 1.100: cpu-clock:u:\nnot a stack\n", "line 2"),
    ] {
        let mut script = Command::new("printf");
        script.arg("%s").arg(std::ffi::OsStr::from_bytes(payload));
        let error = perf(&mut Command::new("true"), &mut script, &raw, &path).unwrap_err();
        assert!(error.contains(message), "{error}");
        assert!(error.contains(&format!("Raw recording at {}", raw.display())));
        assert_eq!(fs::read(&raw).unwrap(), b"recoverable");
        assert!(!path.exists());
    }
    fs::remove_file(raw).unwrap();
    fs::remove_dir(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn perf_export_requires_success_and_never_replaces_a_profile() {
    let dir = std::env::temp_dir().join(format!("profile-ok-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let raw = dir.join("perf.data");
    let path = dir.join("run.perf");
    fs::write(&raw, b"samples").unwrap();
    let run = |script: &mut Command| perf(&mut Command::new("true"), script, &raw, &path);
    let mut failed = Command::new("false");
    assert!(run(&mut failed).unwrap_err().contains("perf script failed"));
    let mut empty = Command::new("true");
    assert!(run(&mut empty).unwrap_err().contains("no perf samples"));
    assert!(!path.exists());
    let sample = "worker 7/7 [000] 1.100: cpu-clock:u: 10 run (worker)\n";
    let mut script = Command::new("printf");
    script.args(["%s", sample]);
    let profile = run(&mut script).unwrap();
    assert_eq!(profile.tracks[0].total, 1);
    assert!(!raw.exists());
    fs::write(&raw, b"new samples").unwrap();
    let mut replacement = Command::new("printf");
    replacement.args(["%s", "new 9/9 2.0: cpu-clock:u: 10 next (new)\n"]);
    assert!(
        run(&mut replacement)
            .unwrap_err()
            .contains("Raw recording at")
    );
    assert_eq!(fs::read(&raw).unwrap(), b"new samples");
    assert_eq!(fs::read_to_string(&path).unwrap(), sample);
    let Recording::Stacks(saved) = Recording::open(&path).unwrap() else {
        panic!()
    };
    assert_eq!(saved.tracks[0].records, profile.tracks[0].records);
    fs::remove_file(&path).unwrap();

    // a failed workload can still leave a valid, recoverable profile.
    let error = perf(&mut Command::new("false"), &mut replacement, &raw, &path).unwrap_err();
    assert!(error.contains(&format!("Try profiler load {}", path.display())));
    assert!(Recording::open(&path).is_ok());
    assert!(!raw.exists());
    fs::remove_file(path).unwrap();
    fs::remove_dir(dir).unwrap();
}
