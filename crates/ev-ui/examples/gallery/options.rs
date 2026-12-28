use std::path::PathBuf;
use std::time::Duration;

pub struct Options {
    pub auto: bool,
    pub latency: bool,
    pub shots: Option<PathBuf>,
    pub lead: Option<Duration>,
    pub drawables: u8,
}

pub fn parse(mut args: impl Iterator<Item = String>) -> Result<Options, String> {
    let mut options = Options {
        auto: false,
        latency: false,
        shots: None,
        lead: None,
        drawables: 2,
    };
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--auto" => options.auto = true,
            "--screenshot" => {
                let path = args
                    .next()
                    .filter(|s| !s.starts_with("--") && !s.is_empty())
                    .ok_or("--screenshot requires a directory")?;
                options.shots = Some(path.into());
            }
            "--latency" if cfg!(target_os = "macos") => options.latency = true,
            "--lead-ms=none" if cfg!(target_os = "macos") => options.lead = None,
            "--drawables=2" if cfg!(target_os = "macos") => options.drawables = 2,
            "--drawables=3" if cfg!(target_os = "macos") => options.drawables = 3,
            _ if cfg!(target_os = "macos") && arg.starts_with("--lead-ms=") => {
                let ms = arg["--lead-ms=".len()..]
                    .parse()
                    .map_err(|_| "expected --lead-ms=none or an integer in milliseconds")?;
                options.lead = Some(Duration::from_millis(ms));
            }
            _ => {
                return Err(format!(
                    "unsupported gallery argument {arg}. Use --auto [--screenshot DIR] or on macOS --latency, --lead-ms=none|N, --drawables=2|3"
                ));
            }
        }
    }
    if options.auto && options.latency {
        return Err("choose either --auto or --latency".into());
    }
    if options.shots.is_some() && !options.auto {
        return Err("--screenshot requires --auto".into());
    }
    Ok(options)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screenshots_require_a_script_and_destination() {
        for args in [
            ["--auto", "--screenshot"],
            ["--screenshot", "out"],
            ["--screenshot", "--auto"],
            ["--auto", "--latency"],
            ["--auto", "--drawables=4"],
            ["--auto", "--lead-ms=bad"],
        ] {
            assert!(parse(args.into_iter().map(String::from)).is_err());
        }
        let args = ["--auto", "--screenshot", "out"];
        let options = parse(args.into_iter().map(String::from)).unwrap();
        assert_eq!(options.shots, Some(PathBuf::from("out")));
    }
}
